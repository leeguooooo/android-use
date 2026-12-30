use crate::instances::Inventory;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use rmcp::{
    handler::server::wrapper::Parameters,
    model::{CallToolResult, Content, Implementation, ServerCapabilities},
    schemars, tool, tool_handler, tool_router, ServerHandler,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

#[derive(Clone)]
pub struct DaemonClient {
    pub url: String,
    pub token: String,
    pub owner: String,
    client: reqwest::Client,
    used: Arc<AtomicBool>,
}
impl DaemonClient {
    pub fn new(url: String, token: String, owner: String) -> anyhow::Result<Self> {
        let parsed = reqwest::Url::parse(&url)?;
        if parsed.scheme() != "http"
            || parsed.path() != "/"
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || !matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
        {
            anyhow::bail!("Android v0.1 clients require a loopback HTTP daemon URL");
        }
        if token.is_empty() {
            anyhow::bail!("Android daemon token is required");
        }
        Ok(Self {
            used: Arc::new(AtomicBool::new(false)),
            url: parsed.as_str().trim_end_matches('/').into(),
            token,
            owner,
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                // A reconnect replaces the daemon; never reuse its old TCP stream.
                .pool_max_idle_per_host(0)
                .timeout(Duration::from_secs(120))
                .build()?,
        })
    }
    pub(crate) fn used(&self) -> bool {
        self.used.load(Ordering::Relaxed)
    }
    pub async fn request(&self, path: &str, body: Option<Value>) -> Value {
        self.request_with(path, body, None).await
    }
    pub async fn request_with(
        &self,
        path: &str,
        body: Option<Value>,
        header: Option<(&str, &str)>,
    ) -> Value {
        let mutation = body.is_some() && path != "/agent/release";
        if (mutation && path != "/agent/mode") || path.starts_with("/agent/elements") {
            self.used.store(true, Ordering::Relaxed);
        }
        let mut request = match body {
            Some(ref value) => self.client.post(format!("{}{path}", self.url)).json(value),
            None => self.client.get(format!("{}{path}", self.url)),
        };
        if let Some((name, value)) = header {
            request = request.header(name, value);
        }
        let result = request
            .bearer_auth(&self.token)
            .header("X-Phone-Owner", &self.owner)
            .send()
            .await;
        match result {
            // Every route this client calls exists in the current daemon, so a
            // 404 means an older daemon is still serving.
            Ok(response) if response.status() == reqwest::StatusCode::NOT_FOUND => {
                outdated_daemon(path)
            }
            Ok(response) => match response.json::<Value>().await {
                Ok(value) => value,
                Err(_) => {
                    if mutation {
                        phone_control::Failure::unknown(
                            "daemon_invalid_response",
                            "Daemon response was lost; do not replay the action",
                        )
                        .json()
                    } else {
                        phone_control::Failure::not_sent(
                            "daemon_invalid_response",
                            "Daemon did not return JSON",
                        )
                        .json()
                    }
                }
            },
            Err(error) => {
                if mutation && !error.is_connect() {
                    phone_control::Failure::unknown(
                        "daemon_unreachable",
                        "Daemon response was lost; do not replay the action",
                    )
                    .json()
                } else {
                    phone_control::Failure::not_sent(
                        "daemon_unreachable",
                        "Android daemon unavailable; start android-use serve",
                    )
                    .json()
                }
            }
        }
    }
    pub async fn screenshot(&self) -> Result<Vec<u8>, String> {
        self.used.store(true, Ordering::Relaxed);
        self.screenshot_at("/agent/screenshot").await
    }
    pub async fn observe_screenshot(&self) -> Result<Vec<u8>, String> {
        self.screenshot_at("/agent/observe/screenshot").await
    }
    async fn screenshot_at(&self, path: &str) -> Result<Vec<u8>, String> {
        let response = self
            .client
            .get(format!("{}{path}", self.url))
            .bearer_auth(&self.token)
            .header("X-Phone-Owner", &self.owner)
            .send()
            .await
            .map_err(|_| {
                "Screenshot request failed: Android daemon unavailable; start android-use serve"
            })?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            let body = response.json::<Value>().await.unwrap_or(Value::Null);
            return Err(screenshot_failure_message(status, &body));
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|_| "Screenshot response incomplete")?;
        if bytes.len() > 32 * 1024 * 1024 || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err("Invalid screenshot".into());
        }
        Ok(bytes.to_vec())
    }
}
/// Explain a failed screenshot without conflating a lost runner/device with
/// another caller holding the device lease.
pub fn screenshot_failure_message(status: u16, body: &Value) -> String {
    let code = body["error"].as_str().unwrap_or("");
    let detail = body["message"].as_str().unwrap_or("");
    match code {
        "device_busy" => format!("Screenshot refused: device owned by another caller (device_busy). {detail}"),
        "runner_unreachable" | "runner_unauthorized" | "rpc_transport_failed" | "no_device"
        | "device_disconnected" | "adb_failed" => format!(
            "Screenshot failed: device runner unreachable or device disconnected ({code}). {detail}. \
Next: run `android-use status` and `android-use doctor`; if the device is missing, reattach it and run `android-use connect`"
        ),
        "" => format!("Screenshot failed (HTTP {status}); run `android-use status` to diagnose"),
        _ => format!("Screenshot failed ({code}). {detail}. Run `android-use status` to diagnose"),
    }
}
#[cfg(test)]
mod screenshot_failure_tests {
    use super::*;
    #[test]
    fn busy_is_owner_conflict() {
        let m = screenshot_failure_message(
            409,
            &json!({"error":"device_busy","message":"Owner 'x' holds"}),
        );
        assert!(m.contains("another caller") && m.contains("device_busy"));
    }
    #[test]
    fn runner_unreachable_is_not_owner_conflict() {
        let m = screenshot_failure_message(
            400,
            &json!({"error":"runner_unreachable","message":"No request reached the UIAutomator service"}),
        );
        assert!(!m.contains("another caller"));
        assert!(m.contains("runner_unreachable") && m.contains("android-use connect"));
    }
    #[test]
    fn unknown_body_names_status() {
        let m = screenshot_failure_message(500, &Value::Null);
        assert!(m.contains("HTTP 500") && !m.contains("another caller"));
    }
}
/// The exact restart command, using this very binary.
pub fn restart_command() -> String {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "android-use".into());
    let exe = if exe.contains(' ') {
        format!("\"{exe}\"")
    } else {
        exe
    };
    format!("{exe} disconnect && {exe} connect")
}
pub fn outdated_daemon(path: &str) -> Value {
    let command = restart_command();
    let mut value = phone_control::Failure::not_sent(
        "daemon_outdated",
        &format!("daemon is older than this binary (it has no {path}); restart with: {command}"),
    )
    .json();
    value["next"] = json!(command);
    value
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModeParams {
    pub instance: Option<String>,
    /// human pauses automation. agent hands control back.
    pub mode: String,
    /// Only after the operator explicitly requested the mode change.
    pub confirm: bool,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InstanceParams {
    /// Exact key from phone_instances. Omission uses only the default daemon.
    pub instance: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScreenshotParams {
    /// Exact key from phone_instances. Omission uses only the default daemon.
    pub instance: Option<String>,
    /// Read without taking a lease. Requires observation support.
    pub observe: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ElementsParams {
    /// Read without taking a lease. Incompatible with since.
    pub observe: Option<bool>,
    /// Exact key from phone_instances. Omission uses only the default daemon.
    pub instance: Option<String>,
    pub since: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActionsParams {
    /// Exact key from phone_instances. Omission uses only the default daemon.
    pub instance: Option<String>,
    /// 1..32 actions. Types: tap (x,y OR element,snapshot OR label with optional kind),
    /// longpress (x,y,duration_ms), swipe (x1,y1,x2,y2,duration_ms),
    /// scroll (x,y,dx,dy), type (text,clear), back, home, launch_app (app), wait_for (expect: app/label/identifier/value, timeout_ms).
    pub steps: Vec<Value>,
    pub observe: Option<bool>,
    pub settle_ms: Option<u64>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TapParams {
    /// Exact key from phone_instances. Omission uses only the default daemon.
    pub instance: Option<String>,
    pub x: f64,
    pub y: f64,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TypeParams {
    /// Exact key from phone_instances. Omission uses only the default daemon.
    pub instance: Option<String>,
    pub text: String,
    pub clear: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FlowListParams {
    /// Only flows for this Android package.
    pub app: Option<String>,
    pub category: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FlowIdParams {
    /// Registry id (dice/open-match) or a .json file path.
    pub id: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FlowRunParams {
    /// Exact key from phone_instances. Omission uses only the default daemon.
    pub instance: Option<String>,
    /// Registry id (dice/open-match) or a .json file path.
    pub id: String,
    /// Input values by name.
    pub inputs: Option<std::collections::BTreeMap<String, String>>,
    /// First step to run, 1-based inclusive.
    pub from_step: Option<usize>,
    /// Last step to run, 1-based inclusive.
    pub to_step: Option<usize>,
    /// Validate and plan only; nothing is sent to the device.
    pub dry_run: Option<bool>,
    /// Required for risk side_effect flows, after the user approved them.
    pub confirm: Option<bool>,
    /// Multiply every wait_for budget (slow emulator).
    pub timeout_scale: Option<f64>,
    /// Record the screen with adb screenrecord during the run (max 180 s).
    pub record: Option<bool>,
    /// Capture adb logcat for the run.
    pub logcat: Option<bool>,
    /// Check USB state, screen awake and unlocked before step 1 (default true).
    pub preflight: Option<bool>,
    /// Also record this run's steps in the session's draft trail (default false).
    pub record_trail: Option<bool>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FlowDraftParams {
    /// Exact key from phone_instances. Omission uses only the default daemon.
    pub instance: Option<String>,
    /// Write the draft to this file.
    pub save_as: Option<String>,
    /// Forget the recorded steps and start a new recording instead.
    pub reset: Option<bool>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FlowReportParams {
    pub id: String,
    /// What went wrong; filing it needs confirm=true.
    pub note: Option<String>,
    pub confirm: Option<bool>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FlowPublishParams {
    /// Flow file to publish.
    pub source: String,
    /// Registry id, e.g. dice/open-match.
    pub id: String,
    pub confirm: Option<bool>,
    pub allow_unverified: Option<bool>,
}

fn flow_registry() -> Result<(std::path::PathBuf, Option<std::path::PathBuf>), Value> {
    let registry = crate::flow::registry_dir()
        .map_err(|e| json!({"ok":false,"error":"registry_unavailable","message":e.to_string()}))?;
    Ok((registry, crate::flow::runs_root().ok()))
}

fn compact(value: &Value) -> String {
    let mut summary = value.clone();
    let rows = summary.as_object_mut().and_then(|o| o.remove("elements"));
    let observation = summary
        .as_object_mut()
        .and_then(|o| o.remove("observation"));
    let mut output = summary.to_string();
    if let Some(rows) = rows.and_then(|v| v.as_array().cloned()) {
        for row in rows {
            output.push_str(&format!(
                "\n[{}] {} {}",
                row["index"],
                row["kind"].as_str().unwrap_or(""),
                serde_json::to_string(&row["label"]).unwrap()
            ));
            for key in ["identifier", "value"] {
                if let Some(v) = row.get(key) {
                    output.push_str(&format!(" {key}={v}"));
                }
            }
            if row["focused"] == true {
                output.push_str(" focused");
            }
            if row["enabled"] == false {
                output.push_str(" disabled");
            }
            if row["visible"] == false {
                output.push_str(" hidden");
            }
        }
    }
    if let Some(observation) = observation {
        output.push_str("\nobservation: ");
        output.push_str(&compact(&observation));
    }
    output
}

fn result(value: Value) -> CallToolResult {
    let failed = value.get("ok") == Some(&json!(false));
    let mut result = if failed {
        CallToolResult::error(vec![Content::text(compact(&value))])
    } else {
        CallToolResult::success(vec![Content::text(compact(&value))])
    };
    result.structured_content = Some(value);
    result
}
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct PackageParams {
    /// Exact key from phone_instances. Omission uses only the default daemon.
    pub instance: Option<String>,
    /// Android package name, e.g. com.example.app.
    pub package: String,
}
#[derive(Clone)]
pub struct AndroidHandler {
    inventory: Inventory,
}

macro_rules! select_instance {
    ($handler:expr, $params:expr) => {
        match $handler.inventory.select($params.instance.as_deref()) {
            Ok(client) => client,
            Err(code) => {
                return result(
                    phone_control::Failure::not_sent(
                        code,
                        "Check phone_instances and pass a configured instance",
                    )
                    .json(),
                )
            }
        }
    };
}

#[tool_router]
impl AndroidHandler {
    pub fn new(client: DaemonClient) -> Self {
        Self {
            inventory: Inventory::single(client),
        }
    }
    pub fn from_inventory(inventory: Inventory) -> Self {
        Self { inventory }
    }
    #[tool(
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        ),
        description = "List configured local and SSH-forwarded Android daemons without taking leases. Pass instance on each device call. Restart MCP after changing the inventory."
    )]
    async fn phone_instances(&self) -> CallToolResult {
        result(self.inventory.list().await)
    }
    #[tool(
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        ),
        description = "Read selected Android device status. drivable=false means control is unavailable."
    )]
    async fn phone_status(&self, Parameters(params): Parameters<InstanceParams>) -> CallToolResult {
        let client = select_instance!(self, params);
        result(client.request("/agent/status", None).await)
    }
    #[tool(
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        ),
        description = "List supported Android controls and input limitations. Focused editable fields support Unicode insertion at the cursor. Password replacement is redacted."
    )]
    async fn phone_capabilities(
        &self,
        Parameters(params): Parameters<InstanceParams>,
    ) -> CallToolResult {
        let client = select_instance!(self, params);
        result(client.request("/agent/capabilities", None).await)
    }
    #[tool(
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        ),
        description = "Read Android UI as text. Use each row's index with this read's snapshot for a tap. since returns only changed/added rows plus removed baseline indexes. Missing baseline returns a full tree."
    )]
    async fn phone_elements(
        &self,
        Parameters(params): Parameters<ElementsParams>,
    ) -> CallToolResult {
        let client = select_instance!(self, params);
        if params.observe == Some(true) {
            if params.since.is_some() {
                return result(
                    phone_control::Failure::not_sent(
                        "invalid_parameters",
                        "Observation requires a full read without since",
                    )
                    .json(),
                );
            }
            return result(client.request("/agent/observe/elements", None).await);
        }
        let path = match params.since {
            Some(id) => format!(
                "/agent/elements?since={}",
                id.chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                    .collect::<String>()
            ),
            None => "/agent/elements".into(),
        };
        result(client.request(&path, None).await)
    }
    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        ),
        description = "Execute 1..32 Android actions in order. All syntax is validated first; stop on first failure. Coordinates are normalized 0..1; positive scroll dy reveals content below. type inserts at the focused selection; clear:true replaces the field. wait_for confirms an app or element without mutation. launch_app needs a package name. Read results: outcome=unknown forbids replay; completed counts acknowledged actions. Applied actions stay applied if observation fails."
    )]
    async fn phone_actions(&self, Parameters(params): Parameters<ActionsParams>) -> CallToolResult {
        let client = select_instance!(self, params);
        result(client.request("/agent/actions",Some(json!({"steps":params.steps,"observe":params.observe.unwrap_or(true),"settle_ms":params.settle_ms.unwrap_or(1500)}))).await)
    }
    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        ),
        description = "Run known Android steps in one call, using wait_for after screen changes. Alias of phone_actions; never replay a partial or unknown result."
    )]
    async fn phone_run_steps(
        &self,
        Parameters(params): Parameters<ActionsParams>,
    ) -> CallToolResult {
        self.phone_actions(Parameters(params)).await
    }
    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        ),
        description = "Tap normalized Android screen coordinates, then observe. Prefer snapshot-bound element taps through phone_actions."
    )]
    async fn phone_tap(&self, Parameters(params): Parameters<TapParams>) -> CallToolResult {
        let client = select_instance!(self, params);
        result(
            client
                .request(
                    "/agent/input",
                    Some(json!({"type":"tap","x":params.x,"y":params.y})),
                )
                .await,
        )
    }
    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        ),
        description = "Type Unicode into exactly one focused native Android text field. Default inserts at the current selection; clear:true replaces the whole field. Password replacement uses clear:true and never returns the secret. WebView fields need editable accessibility support. Never replay after an unknown outcome."
    )]
    async fn phone_type(&self, Parameters(params): Parameters<TypeParams>) -> CallToolResult {
        let client = select_instance!(self, params);
        result(client.request("/agent/input",Some(json!({"type":"type","text":params.text,"clear":params.clear.unwrap_or(false)}))).await)
    }
    #[tool(
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        ),
        description = "Capture Android screenshot on demand. Protected surfaces may be blank; screenshot does not bypass device restrictions."
    )]
    async fn phone_screenshot(
        &self,
        Parameters(params): Parameters<ScreenshotParams>,
    ) -> CallToolResult {
        let client = select_instance!(self, params);
        let captured = if params.observe == Some(true) {
            client.observe_screenshot().await
        } else {
            client.screenshot().await
        };
        match captured {
            Ok(bytes) => {
                CallToolResult::success(vec![Content::image(STANDARD.encode(bytes), "image/png")])
            }
            Err(error) => CallToolResult::error(vec![Content::text(error)]),
        }
    }
    #[tool(
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        ),
        description = "List saved Android flows (id, name, app, risk, verified, inputs, last run). Look here before driving an app step by step."
    )]
    async fn phone_flow_list(&self, Parameters(p): Parameters<FlowListParams>) -> CallToolResult {
        match flow_registry() {
            Ok((registry, runs)) => result(crate::flow::list(
                &registry,
                runs.as_deref(),
                p.app.as_deref(),
                p.category.as_deref(),
            )),
            Err(e) => result(e),
        }
    }
    #[tool(
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        ),
        description = "Show one flow: its steps, validation result and last run."
    )]
    async fn phone_flow_info(&self, Parameters(p): Parameters<FlowIdParams>) -> CallToolResult {
        match flow_registry() {
            Ok((registry, runs)) => result(crate::flow::info(&registry, runs.as_deref(), &p.id)),
            Err(e) => result(e),
        }
    }
    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        ),
        description = "Run a saved flow step by step. Each step is one batch; never retried. dry_run validates without the device. from_step/to_step run a slice (1-based). On failure the result names the step, error, retry_safe, visible labels and paths of failure-elements.json / failure.png; never rerun from the top when applied_actions>0. Every run writes events.jsonl (epoch ms per step start/end) in its run dir. side_effect flows need confirm=true."
    )]
    async fn phone_flow_run(&self, Parameters(p): Parameters<FlowRunParams>) -> CallToolResult {
        let client = select_instance!(self, p);
        let (registry, _) = match flow_registry() {
            Ok(v) => v,
            Err(e) => return result(e),
        };
        let (id, doc) = match crate::flow::resolve(&registry, &p.id)
            .and_then(|(id, path)| Ok((id, crate::flow::load(&path)?)))
        {
            Ok(v) => v,
            Err(message) => {
                return result(json!({"ok":false,"error":"flow_not_found","message":message}))
            }
        };
        let remote = p.instance.as_deref().is_some_and(|name| name.contains('/'));
        if remote && (p.record == Some(true) || p.logcat == Some(true) || p.preflight == Some(true))
        {
            return result(
                phone_control::Failure::not_sent(
                    "remote_adb_unavailable",
                    "Host ADB checks and recording require a local instance",
                )
                .json(),
            );
        }
        let options = crate::flow::RunOptions {
            inputs: p.inputs.unwrap_or_default(),
            from: p.from_step,
            to: p.to_step,
            dry_run: p.dry_run.unwrap_or(false),
            confirm: p.confirm.unwrap_or(false),
            timeout_scale: p.timeout_scale.unwrap_or(1.0),
            capture: crate::flow::CaptureOptions {
                record: p.record.unwrap_or(false),
                logcat: p.logcat.unwrap_or(false),
            },
            preflight: p.preflight.unwrap_or(!remote),
            record_trail: p.record_trail.unwrap_or(false),
            ..Default::default()
        };
        let mut value = crate::flow::run(client, &id, &doc, options).await;
        // The per-step timings stay in result.json; keep the model's view short.
        if let Some(object) = value.as_object_mut() {
            if object
                .get("timings")
                .and_then(Value::as_array)
                .is_some_and(|t| t.len() > 40)
            {
                object.insert("timings".into(), json!("see result.json in dir"));
            }
        }
        result(value)
    }
    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = false
        ),
        description = "Turn the steps this session applied into a flow v1 draft (typed text becomes text1.. inputs and is not recorded; index taps become label taps). save_as writes it. reset=true starts a fresh recording. Fix its todo list, run it once, then publish."
    )]
    async fn phone_flow_draft(&self, Parameters(p): Parameters<FlowDraftParams>) -> CallToolResult {
        let client = select_instance!(self, p);
        if p.reset == Some(true) {
            return result(client.request("/agent/flow/reset", Some(json!({}))).await);
        }
        let draft = client.request("/agent/flow/draft", None).await;
        result(crate::flow::finish_draft(
            draft,
            p.save_as.as_deref().map(std::path::Path::new),
        ))
    }
    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = true
        ),
        description = "Sync the local flow registry (git pull when it is a checkout, or clone ANDROID_USE_FLOWS_REPO) and re-index."
    )]
    async fn phone_flow_update(&self) -> CallToolResult {
        match flow_registry() {
            Ok((registry, _)) => result(crate::flow::update(&registry).await),
            Err(e) => result(e),
        }
    }
    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        ),
        description = "Summarize a flow's last run (failed step, error, artifacts). With note and confirm=true, file a report in the registry's reports/ directory. Ask the user first."
    )]
    async fn phone_flow_report(
        &self,
        Parameters(p): Parameters<FlowReportParams>,
    ) -> CallToolResult {
        match flow_registry() {
            Ok((registry, runs)) => result(crate::flow::report(
                &registry,
                runs.as_deref(),
                &p.id,
                p.note.as_deref(),
                p.confirm.unwrap_or(false),
            )),
            Err(e) => result(e),
        }
    }
    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = false
        ),
        description = "Save a validated flow file into the local registry under id. Needs confirm=true after the user agreed; unverified flows (no verified_on) need allow_unverified=true."
    )]
    async fn phone_flow_publish(
        &self,
        Parameters(p): Parameters<FlowPublishParams>,
    ) -> CallToolResult {
        match flow_registry() {
            Ok((registry, _)) => result(crate::flow::publish(
                &registry,
                std::path::Path::new(&p.source),
                &p.id,
                p.confirm.unwrap_or(false),
                p.allow_unverified.unwrap_or(false),
            )),
            Err(e) => result(e),
        }
    }
    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = true
        ),
        description = "Open the Android recent apps screen (app switcher). Works on the ADB backend (KEYCODE_APP_SWITCH) and the accessibility backend (GLOBAL_ACTION_RECENTS). Never replay an unknown outcome."
    )]
    async fn phone_recents(
        &self,
        Parameters(params): Parameters<InstanceParams>,
    ) -> CallToolResult {
        let client = select_instance!(self, params);
        result(
            client
                .request("/agent/device", Some(json!({"command":"recents"})))
                .await,
        )
    }
    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        ),
        description = "Force-stop an Android app by package name (am force-stop). Requires the ADB backend; the accessibility backend returns adb_required without sending anything."
    )]
    async fn phone_force_stop(&self, Parameters(p): Parameters<PackageParams>) -> CallToolResult {
        let client = select_instance!(self, p);
        result(
            client
                .request(
                    "/agent/device",
                    Some(json!({"command":"force_stop","package":p.package})),
                )
                .await,
        )
    }
    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        ),
        description = "Force-stop an Android app, then start its launcher activity again, to test kill-and-recover. Requires the ADB backend; the accessibility backend returns adb_required without sending anything."
    )]
    async fn phone_restart_app(&self, Parameters(p): Parameters<PackageParams>) -> CallToolResult {
        let client = select_instance!(self, p);
        result(
            client
                .request(
                    "/agent/device",
                    Some(json!({"command":"restart_app","package":p.package})),
                )
                .await,
        )
    }
    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        ),
        description = "Only on explicit user request, set mode human to block automation after the current batch or agent to hand back from the same owner. Requires confirm:true. A human hold lasts until handback or daemon shutdown. Never resume automatically."
    )]
    async fn phone_mode(&self, Parameters(params): Parameters<ModeParams>) -> CallToolResult {
        let client = select_instance!(self, params);
        result(
            client
                .request(
                    "/agent/mode",
                    Some(json!({"mode":params.mode,"confirm":params.confirm})),
                )
                .await,
        )
    }
    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        ),
        description = "Release this MCP session's Android device lease so another agent or CLI caller can control it."
    )]
    async fn phone_release(
        &self,
        Parameters(params): Parameters<InstanceParams>,
    ) -> CallToolResult {
        let client = select_instance!(self, params);
        result(client.request("/agent/release", Some(json!({}))).await)
    }
}
#[tool_handler]
impl ServerHandler for AndroidHandler {
    fn get_info(&self) -> rmcp::model::ServerInfo {
        rmcp::model::InitializeResult::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("android-use",env!("CARGO_PKG_VERSION")))
            .with_instructions("Use phone_instances to discover Android devices. Pass the exact instance on each device call for the same phone. Start with phone_capabilities and phone_elements. Check phone_flow_list for a saved flow before driving step by step. Prefer batching visible actions. Never replay unknown or partially completed actions. Release the lease when finished.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_tools_have_non_destructive_hints() {
        let tools = AndroidHandler::tool_router().list_all();
        for name in [
            "phone_status",
            "phone_capabilities",
            "phone_elements",
            "phone_screenshot",
            "phone_flow_list",
            "phone_flow_info",
        ] {
            let item = tools.iter().find(|tool| tool.name == name).unwrap();
            let hints = item.annotations.as_ref().unwrap();
            assert_eq!(hints.read_only_hint, Some(true));
            assert_eq!(hints.destructive_hint, Some(false));
        }
    }

    #[test]
    fn every_tool_declares_all_hints() {
        for tool in AndroidHandler::tool_router().list_all() {
            let hints = tool
                .annotations
                .as_ref()
                .unwrap_or_else(|| panic!("{} has no hints", tool.name));
            assert!(
                hints.read_only_hint.is_some()
                    && hints.destructive_hint.is_some()
                    && hints.open_world_hint.is_some(),
                "{}",
                tool.name
            );
        }
    }

    #[test]
    fn compact_preserves_indexes_delta_and_focus_without_repeating_geometry() {
        let value = json!({"ok":true,"snapshot":"s","delta":{"removed":[2]},"elements":[{"index":7,"kind":"TextField","label":"日本語 🦊\nline","identifier":"field","value":"hello","focused":true,"visible":true,"rect":[1,2,3,4]}]});
        let text = compact(&value);
        assert!(text.contains("[7] TextField"));
        assert!(text.contains("🦊\\nline"));
        assert!(text.contains("focused"));
        assert!(text.contains("removed"));
        assert!(!text.contains("rect"));
        assert!(text.len() < value.to_string().len());
    }
}
