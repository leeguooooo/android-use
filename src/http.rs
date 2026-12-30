use axum::{
    extract::{DefaultBodyLimit, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use phone_control::{Action, Batch, Controller, DeviceBackend, Failure};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

pub struct Session<B> {
    pub control: Controller<B>,
    owner: Option<(String, Instant)>,
    // Human control outlives ordinary leases, but belongs to this daemon session.
    human: Option<String>,
    trail: crate::trail::Trail,
    /// Whose steps the trail holds; a draft is only shown to them.
    trail_owner: Option<String>,
}
impl<B: DeviceBackend> Session<B> {
    pub fn new(backend: B) -> Self {
        Self {
            control: Controller::new(backend),
            owner: None,
            human: None,
            trail: Default::default(),
            trail_owner: None,
        }
    }
    fn reject_handoff(&self, allowed: Option<&str>) -> Result<(), Failure> {
        if let Some(held) = self.human.as_deref().filter(|held| Some(*held) != allowed) {
            let mut error = Failure::not_sent("human_handoff",
                &format!("Human control is active under '{held}'. Observe only until the operator hands back the device."));
            error.retry_safe = false;
            return Err(error);
        }
        Ok(())
    }
    fn acquire(&mut self, owner: &str) -> Result<(), Failure> {
        self.reject_handoff(None)?;
        if let Some((held, until)) = &self.owner {
            if held != owner && *until > Instant::now() {
                return Err(busy(held, *until));
            }
        }
        if self.owner.as_ref().is_none_or(|(held, _)| held != owner) {
            self.control.clear_history();
        }
        if self.trail_owner.as_deref() != Some(owner) {
            self.trail.reset();
            self.trail_owner = Some(owner.into());
        }
        self.owner = Some((owner.into(), Instant::now() + Duration::from_secs(30)));
        Ok(())
    }
}
pub struct ApiState<B> {
    pub session: Arc<Mutex<Session<B>>>,
    token: Arc<String>,
    backend: &'static str,
    bridge: Option<crate::accessibility::Bridge>,
}
impl<B> Clone for ApiState<B> {
    fn clone(&self) -> Self {
        Self {
            session: self.session.clone(),
            token: self.token.clone(),
            backend: self.backend,
            bridge: self.bridge.clone(),
        }
    }
}
impl<B> ApiState<B> {
    pub fn new(session: Arc<Mutex<Session<B>>>, token: String) -> Self {
        Self {
            session,
            token: Arc::new(token),
            backend: "adb",
            bridge: None,
        }
    }
    pub fn with_phone_bridge(mut self, bridge: Option<crate::accessibility::Bridge>) -> Self {
        self.bridge = bridge;
        self
    }
    pub fn with_backend(mut self, backend: &'static str) -> Self {
        self.backend = backend;
        self
    }
    fn caller(&self, headers: &HeaderMap) -> Result<String, Failure> {
        let token = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "));
        if !token.is_some_and(|token| iu_core::auth::verify_password(token, &self.token)) {
            return Err(Failure::not_sent(
                "unauthorized",
                "A valid Android daemon bearer token is required",
            ));
        }
        let owner = headers
            .get("x-phone-owner")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("cli");
        if owner.is_empty()
            || owner.len() > 128
            || !owner
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return Err(Failure::not_sent(
                "invalid_owner",
                "Use a nonempty owner containing letters, digits, - _ or .",
            ));
        }
        Ok(owner.into())
    }
}
/// device_busy that names the lease holder and how to free the device.
fn busy(held: &str, until: Instant) -> Failure {
    let seconds = until.saturating_duration_since(Instant::now()).as_secs() + 1;
    let mut failure = Failure::not_sent(
        "device_busy",
        &format!("Owner '{held}' holds the device lease for up to {seconds}s more (it renews on every call). Wait for it to finish, ask that session to release it (`android-use --owner {held} release`, or phone_release in its MCP session), or act as that owner with --owner {held}"),
    );
    failure.retry_safe = true;
    failure
}
fn failure(error: Failure) -> axum::response::Response {
    let status = match error.error.as_str() {
        "unauthorized" => StatusCode::UNAUTHORIZED,
        "device_busy" | "human_handoff" | "stale_snapshot" => StatusCode::CONFLICT,
        _ => StatusCode::BAD_REQUEST,
    };
    (status, Json(error.json())).into_response()
}
pub fn capabilities() -> Value {
    json!({"ok":true,"platform":"android","version":env!("CARGO_PKG_VERSION"),
        "actions":["tap","longpress","swipe","scroll","type","back","home","launch_app","wait_for"],
        "device_commands":{"recents":"adb or accessibility","force_stop":"adb only","restart_app":"adb only"},
        "action_schema":crate::tools::action_schema(),
        "adb_only_commands":["recents","force-stop","restart","logcat","pull","package","apps","clipboard get"],
        "elements":true,"non_bmp_tree_text":"preserved","screenshot":true,"batch":true,"delta":true,"snapshot_bound_tap":true,
        "input":{"coordinates":"normalized_0_to_1","text":"native_focused_field","append":true,"requires_clear_true":false,"insertion":"current_selection","max_characters":20000,"password_fields":"replace_only_redacted","webview_fields":"editable_accessibility_fields"},
        "human_handoff":true,"observe_elements":true,"observe_screenshot":true,
        "max_batch_steps":32,"lease_seconds":30,"automatic_action_retry":false,
        "remote_video":false,"on_phone_daemon":false})
}
pub fn router<B: DeviceBackend + 'static>(state: ApiState<B>) -> Router {
    Router::new()
        .route("/agent/status", get(status::<B>))
        .route("/agent/capabilities", get(caps::<B>))
        .route("/agent/elements", get(elements::<B>))
        .route("/agent/screenshot", get(screenshot::<B>))
        .route("/agent/observe/elements", get(watch_elements::<B>))
        .route("/agent/observe/screenshot", get(watch_screenshot::<B>))
        .route("/agent/mode", post(mode::<B>))
        .route("/agent/actions", post(actions::<B>))
        .route("/agent/input", post(input::<B>))
        .route("/agent/lease", post(lease::<B>))
        .route("/agent/device", post(device::<B>))
        .route("/agent/release", post(release::<B>))
        .route("/agent/disconnect", post(disconnect::<B>))
        .route("/agent/flow/draft", get(flow_draft::<B>))
        .route("/agent/flow/reset", post(flow_reset::<B>))
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
        .with_state(state)
}
async fn status<B: DeviceBackend>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
) -> axum::response::Response {
    if let Err(e) = state.caller(&headers) {
        return failure(e);
    }
    let mut session = state.session.lock().await;
    let mut value = session.control.status().await;
    let active = session
        .owner
        .as_ref()
        .filter(|(_, until)| *until > Instant::now());
    let human = session.human.is_some();
    value["backend"] = json!(state.backend);
    value["available"] = json!(true);
    value["owner"] = json!(session
        .human
        .as_ref()
        .or_else(|| active.map(|(owner, _)| owner)));
    value["human_handoff"] = json!(human);
    value["released"] = json!(human || value["error"] == "control_stopping");
    if human {
        value["drivable"] = json!(false);
    }
    Json(value).into_response()
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModeRequest {
    mode: String,
    #[serde(default)]
    confirm: bool,
}

// Serialize with complete batches: once acknowledged, no earlier command is still executing.
async fn mode<B: DeviceBackend>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
    Json(request): Json<ModeRequest>,
) -> axum::response::Response {
    let owner = match state.caller(&headers) {
        Ok(o) => o,
        Err(e) => return failure(e),
    };
    if !request.confirm || !matches!(request.mode.as_str(), "human" | "agent") {
        return failure(Failure::not_sent(
            "invalid_mode",
            "Expected mode human or agent and explicit confirm:true",
        ));
    }
    let mut session = state.session.lock().await;
    if session
        .control
        .stopping
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return failure(Failure::not_sent(
            "control_stopping",
            "This daemon is stopping",
        ));
    }
    if let Err(e) = session.reject_handoff(Some(&owner)) {
        return failure(e);
    }
    let human = request.mode == "human";
    if human != session.human.is_some() {
        session.human = human.then_some(owner);
        session.owner = None;
        session.control.clear_history();
        session.trail.rotate();
    }
    Json(json!({"ok":true,"mode":request.mode,"human_handoff":human,"released":human}))
        .into_response()
}

async fn caps<B: DeviceBackend>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
) -> axum::response::Response {
    if let Err(e) = state.caller(&headers) {
        return failure(e);
    }
    let mut value = capabilities();
    value["backend"] = json!(state.backend);
    value["on_phone_daemon"] = json!(state.backend == "accessibility");
    if state.backend == "accessibility" {
        value["screenshot"] = json!(state.bridge.as_ref().is_some_and(|b| b.api() >= 30));
        value["screenshot_min_api"] = json!(30);
    }
    Json(value).into_response()
}
#[derive(Deserialize)]
struct ElementsQuery {
    since: Option<String>,
    #[serde(default)]
    observe: bool,
}
/// One full read for a watcher. Leaves the lease, snapshot history and progress alone.
/// Same fields as Controller::elements without `since`.
async fn observe<B: DeviceBackend>(backend: &mut B) -> Result<Value, Failure> {
    let screen = backend.read().await?;
    let snapshot = screen.snapshot()?;
    let rows: Vec<Value> = screen
        .elements
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let mut row = serde_json::to_value(row).expect("element serialization");
            row["index"] = json!(index);
            row
        })
        .collect();
    Ok(
        json!({"ok":true,"observed":true,"snapshot":snapshot,"device":screen.device,"app":screen.app,
        "screen":{"width":screen.width,"height":screen.height,"coordinate_space":"device","input_coordinates":"normalized"},"elements":rows}),
    )
}
async fn elements<B: DeviceBackend>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
    Query(query): Query<ElementsQuery>,
) -> axum::response::Response {
    let owner = match state.caller(&headers) {
        Ok(o) => o,
        Err(e) => return failure(e),
    };
    let mut session = state.session.lock().await;
    if query.observe {
        // A watcher must not take the phone from, or be refused by, the session using it.
        return match observe(&mut session.control.backend).await {
            Ok(mut v) => {
                crate::tools::annotate_sparse_tree(&mut v);
                Json(v).into_response()
            }
            Err(e) => failure(e),
        };
    }
    if let Err(e) = session.acquire(&owner) {
        return failure(e);
    }
    match session.control.elements(query.since.as_deref()).await {
        Ok(mut v) => {
            session.trail.note_screen(&v);
            crate::tools::annotate_sparse_tree(&mut v);
            Json(v).into_response()
        }
        Err(e) => failure(e),
    }
}
// Dedicated observer routes return 404 on older daemons instead of taking a lease
// when an old query parser silently ignores an unknown observe flag.
async fn watch_elements<B: DeviceBackend>(
    state: State<ApiState<B>>,
    headers: HeaderMap,
) -> axum::response::Response {
    elements(
        state,
        headers,
        Query(ElementsQuery {
            since: None,
            observe: true,
        }),
    )
    .await
}

async fn watch_screenshot<B: DeviceBackend>(
    state: State<ApiState<B>>,
    headers: HeaderMap,
) -> axum::response::Response {
    screenshot(
        state,
        headers,
        Query(ElementsQuery {
            since: None,
            observe: true,
        }),
    )
    .await
}

async fn screenshot<B: DeviceBackend>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
    Query(query): Query<ElementsQuery>,
) -> axum::response::Response {
    let owner = match state.caller(&headers) {
        Ok(o) => o,
        Err(e) => return failure(e),
    };
    let mut session = state.session.lock().await;
    if !query.observe {
        if let Err(e) = session.acquire(&owner) {
            return failure(e);
        }
    }
    match session.control.backend.screenshot().await {
        Ok(bytes) => (
            [("content-type", "image/png"), ("cache-control", "no-store")],
            bytes,
        )
            .into_response(),
        Err(e) => failure(e),
    }
}
async fn actions<B: DeviceBackend>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> axum::response::Response {
    let owner = match state.caller(&headers) {
        Ok(o) => o,
        Err(e) => return failure(e),
    };
    let steps = body["steps"].as_array().cloned().unwrap_or_default();
    // Saved-flow runs tag their batches; they are not part of a new recording.
    let from_flow = headers.contains_key("x-flow-run");
    let batch = match serde_json::from_value::<Batch>(body.clone()) {
        Ok(b) => b,
        Err(error) => {
            let problem = crate::tools::batch_problem(&body, &error.to_string());
            return failure(Failure::not_sent(
                "invalid_batch",
                &crate::tools::action_message(&problem),
            ));
        }
    };
    let mut session = state.session.lock().await;
    if let Err(e) = session.acquire(&owner) {
        return failure(e);
    }
    let result = session.control.execute(batch).await;
    if !from_flow {
        session.trail.note_batch(&steps, &result);
    }
    Json(result).into_response()
}
async fn input<B: DeviceBackend>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> axum::response::Response {
    if let Some(problem) = crate::tools::action_problem(&body) {
        return failure(Failure::not_sent(
            "invalid_action",
            &crate::tools::action_message(&problem),
        ));
    }
    let step: Action = serde_json::from_value(body).expect("checked by action_problem");
    actions(State(state), headers, Json(json!({"steps":[step]}))).await
}
/// App-level device commands outside the action batch: `recents`,
/// `force_stop` and `restart_app`. They take the lease like any action.
/// The accessibility companion can open recents; stopping another app needs
/// ADB, so those return `adb_required` before anything is sent.
async fn device<B: DeviceBackend>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> axum::response::Response {
    let owner = match state.caller(&headers) {
        Ok(o) => o,
        Err(e) => return failure(e),
    };
    let command = match crate::tools::device_command(&body) {
        Ok(command) => command,
        Err(message) => return failure(Failure::not_sent("invalid_command", &message)),
    };
    let mut session = state.session.lock().await;
    if let Err(e) = session.acquire(&owner) {
        return failure(e);
    }
    if let Some(bridge) = &state.bridge {
        if !matches!(command, crate::tools::AdbCommand::Recents) {
            return failure(Failure::not_sent(
                "adb_required",
                crate::tools::FORCE_STOP_NEEDS_ADB,
            ));
        }
        return match bridge.call("recents", json!([]), true).await {
            Ok(reply) if reply["result"] == json!(true) => {
                Json(json!({"ok":true,"backend":"accessibility"})).into_response()
            }
            Ok(reply) if reply.pointer("/error/message") == Some(&json!("unsupported_method")) => {
                failure(Failure::not_sent(
                    "companion_outdated",
                    "The phone app does not support recents yet; update the android-use phone app",
                ))
            }
            Ok(_) => failure(Failure::unknown(
                "action_not_acknowledged",
                "Recents was sent but not confirmed; read the screen before continuing",
            )),
            Err(e) => failure(e),
        };
    }
    let status = session.control.status().await;
    let Some(serial) = status["device"].as_str().map(str::to_string) else {
        return failure(Failure::not_sent(
            "device_unavailable",
            "The daemon has no device serial",
        ));
    };
    let foreground = status["app"].as_str().map(str::to_string);
    let value = crate::tools::run_adb(&serial, command, foreground).await;
    session.control.clear_history();
    let status = if value["ok"] == true {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, Json(value)).into_response()
}
/// Hold the device for host-side ADB changes, which bypass the action path.
async fn lease<B: DeviceBackend>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
) -> axum::response::Response {
    let owner = match state.caller(&headers) {
        Ok(o) => o,
        Err(e) => return failure(e),
    };
    let mut session = state.session.lock().await;
    if let Err(e) = session.acquire(&owner) {
        return failure(e);
    }
    Json(json!({"ok":true,"owner":owner})).into_response()
}
async fn release<B: DeviceBackend>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
) -> axum::response::Response {
    let owner = match state.caller(&headers) {
        Ok(o) => o,
        Err(e) => return failure(e),
    };
    let mut session = state.session.lock().await;
    if let Err(e) = session.reject_handoff(None) {
        return failure(e);
    }
    if session
        .owner
        .as_ref()
        .is_some_and(|(held, _)| held != &owner)
    {
        let (held, until) = session.owner.clone().expect("checked above");
        return failure(busy(&held, until));
    }
    session.owner = None;
    session.control.clear_history();
    session.trail.rotate();
    Json(json!({"ok":true,"released":true})).into_response()
}
/// The owner's recorded steps as a flow v1 draft (read-only).
async fn flow_draft<B: DeviceBackend>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
) -> axum::response::Response {
    let owner = match state.caller(&headers) {
        Ok(o) => o,
        Err(e) => return failure(e),
    };
    let session = state.session.lock().await;
    if session
        .owner
        .as_ref()
        .is_some_and(|(held, until)| held != &owner && *until > Instant::now())
    {
        let (held, until) = session.owner.clone().expect("checked above");
        return failure(busy(&held, until));
    }
    if session.trail_owner.as_deref() != Some(owner.as_str()) {
        return Json(crate::trail::Trail::default().draft()).into_response();
    }
    Json(session.trail.draft()).into_response()
}
/// Start a fresh recording for this owner.
async fn flow_reset<B: DeviceBackend>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
) -> axum::response::Response {
    let owner = match state.caller(&headers) {
        Ok(o) => o,
        Err(e) => return failure(e),
    };
    let mut session = state.session.lock().await;
    if let Err(e) = session.acquire(&owner) {
        return failure(e);
    }
    session.trail.reset();
    Json(json!({"ok":true,"reset":true})).into_response()
}

async fn disconnect<B: DeviceBackend>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
) -> axum::response::Response {
    let owner = match state.caller(&headers) {
        Ok(owner) => owner,
        Err(e) => return failure(e),
    };
    let mut session = state.session.lock().await;
    if let Err(e) = session.acquire(&owner) {
        return failure(e);
    }
    session
        .control
        .stopping
        .store(true, std::sync::atomic::Ordering::Release);
    Json(json!({"ok":true,"disconnected":true})).into_response()
}
