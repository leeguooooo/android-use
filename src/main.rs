use android_use::instances::{self, Connection, Inventory};
use android_use::{
    accessibility,
    backend::{self, AndroidBackend},
    flow,
    http::{self, ApiState, Session},
    mcp::{AndroidHandler, DaemonClient},
};
use clap::{Parser, Subcommand};
use rmcp::{transport::stdio, ServiceExt};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs::OpenOptions, path::PathBuf, sync::Arc};
use tokio::sync::Mutex;

#[derive(Parser)]
#[command(
    name = "android-use",
    version,
    about = "Android control for agents, sharing the iphone-use control core"
)]
struct Cli {
    #[arg(long, global = true)]
    url: Option<String>,
    #[arg(long, global = true, default_value = "cli")]
    owner: String,
    #[command(subcommand)]
    command: Commands,
}
#[derive(Subcommand)]
enum Commands {
    /// Create a private TLS pairing for the computer's LAN IP. Displays secret pairing text.
    Pair {
        /// Rotate an existing pairing after the daemon stops. Pair the phone again.
        #[arg(long)]
        replace: bool,
        /// Display only the public APK download QR. Does not create or read a pairing.
        #[arg(long, conflicts_with_all = ["host", "replace", "phone_port"])]
        download_qr: bool,
        #[arg(long, required_unless_present = "download_qr")]
        host: Option<String>,
        #[arg(long, default_value_t = 44323)]
        phone_port: u16,
    },
    /// Install a locally built or downloaded signed companion APK and pair over one-time ADB.
    InstallApp {
        #[arg(long)]
        serial: Option<String>,
        #[arg(long)]
        apk: PathBuf,
    },
    /// Download and verify the pinned UIAutomator runner (no Python required).
    Setup,
    /// Serve one explicitly selected, authorized Android over loopback HTTP.
    Serve {
        /// Save independently from the default daemon. Use a different port per daemon.
        #[arg(long)]
        instance: Option<String>,
        #[arg(long, required_unless_present = "accessibility")]
        serial: Option<String>,
        #[arg(long)]
        accessibility: bool,
        #[arg(long, default_value = "0.0.0.0:44323")]
        listen: std::net::SocketAddr,
        #[arg(long, default_value_t = 44322)]
        port: u16,
        #[arg(long)]
        runner_jar: Option<PathBuf>,
    },
    /// Start a background daemon for the sole attached phone or an explicit serial.
    Connect {
        /// Save independently from the default daemon. Use a different port per daemon.
        #[arg(long)]
        instance: Option<String>,
        #[arg(long)]
        serial: Option<String>,
        #[arg(long)]
        accessibility: bool,
        #[arg(long, default_value = "0.0.0.0:44323")]
        listen: std::net::SocketAddr,
        #[arg(long, default_value_t = 44322)]
        port: u16,
    },
    /// Inspect ADB authorization and attached devices without touching the screen.
    Doctor,
    /// Install the latest independently published GitHub Release, or only check.
    Upgrade {
        #[arg(long)]
        check: bool,
    },
    /// Stop this daemon and release its runner and ADB forward.
    Disconnect {
        #[arg(long, conflicts_with = "url")]
        instance: Option<String>,
    },
    Status {
        #[arg(long, conflicts_with = "url")]
        instance: Option<String>,
    },
    /// List configured daemon instances without acquiring control.
    Instances,
    Capabilities,
    Elements {
        #[arg(long)]
        since: Option<String>,
        /// Read without taking the device lease, for watching while another session works.
        /// The reply has observed:true; an older daemon omits it and takes the lease.
        #[arg(long, conflicts_with = "since")]
        observe: bool,
    },
    /// Execute one action JSON or a batch JSON containing steps.
    #[command(after_help = android_use::tools::ACT_HELP)]
    Act {
        json: String,
    },
    Screenshot {
        output: PathBuf,
        /// Shrink to at most this many pixels wide, keeping the aspect ratio.
        #[arg(long)]
        max_width: Option<u32>,
        /// Keep only this normalized region: x,y,w,h, for example 0,0.5,1,0.5.
        #[arg(long)]
        crop: Option<String>,
    },
    Release,
    /// MCP stdio server; stdout is reserved for protocol messages.
    Mcp,
    /// Device tools over USB debugging: recents, force-stop, restart, logcat, pull, package, apps.
    Adb {
        #[arg(long)]
        serial: Option<String>,
        #[command(subcommand)]
        command: android_use::tools::AdbCommand,
    },
    /// Saved flows: draft, validate, run, list, info, update, report, publish.
    Flow {
        #[command(subcommand)]
        command: FlowCommand,
    },
}
#[derive(Subcommand)]
enum FlowCommand {
    /// List flows in the registry (~/.android-use/flows or ANDROID_USE_FLOWS_DIR).
    List {
        #[arg(long)]
        app: Option<String>,
        #[arg(long)]
        category: Option<String>,
    },
    /// Show one flow, its validation result and its last run.
    Info { flow: String },
    /// Validate a flow and print its plan without touching the device.
    Validate {
        flow: String,
        #[arg(long = "input")]
        inputs: Vec<String>,
    },
    /// Run a flow by registry id or file. Events go to stderr as JSON lines.
    Run {
        flow: String,
        /// NAME=VALUE, repeatable.
        #[arg(long = "input")]
        inputs: Vec<String>,
        /// First step to run (1-based, inclusive).
        #[arg(long)]
        from: Option<usize>,
        /// Last step to run (1-based, inclusive).
        #[arg(long)]
        to: Option<usize>,
        /// Validate and plan only; nothing is sent to the device.
        #[arg(long)]
        dry_run: bool,
        /// Required for risk side_effect flows.
        #[arg(long)]
        confirm: bool,
        /// Multiply every wait_for budget, e.g. 2 for a slow emulator.
        #[arg(long, default_value_t = 1.0)]
        timeout_scale: f64,
        /// Run directory (default ~/.android-use/flow-runs/<flow>/<run-id>).
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Record the screen with adb screenrecord while running (max 180 s).
        #[arg(long)]
        record: bool,
        /// Capture adb logcat (-v epoch) for the run into the run directory.
        #[arg(long)]
        logcat: bool,
        /// Save a screenshot after every step.
        #[arg(long)]
        screenshot_each: bool,
        /// Do not echo events to stderr.
        #[arg(long)]
        quiet: bool,
        /// Skip the USB/awake/unlocked device check before step 1.
        #[arg(long)]
        no_preflight: bool,
        /// Also record this run's steps in this owner's draft trail.
        #[arg(long)]
        record_trail: bool,
    },
    /// Turn this owner's recorded steps into a flow draft.
    Draft {
        #[arg(long)]
        out: Option<PathBuf>,
        /// Forget the recorded steps and start a new recording.
        #[arg(long)]
        reset: bool,
    },
    /// Sync the registry (git pull, or clone ANDROID_USE_FLOWS_REPO) and re-index.
    Update,
    /// Summarize a flow's last run; with --note and --confirm, file a report.
    Report {
        flow: String,
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        confirm: bool,
    },
    /// Copy a validated flow file into the registry as ID (needs --confirm).
    Publish {
        source: PathBuf,
        #[arg(long = "as")]
        id: String,
        #[arg(long)]
        confirm: bool,
        #[arg(long)]
        allow_unverified: bool,
    },
}
fn device_lock(dir: &std::path::Path, serial: &str) -> anyhow::Result<std::fs::File> {
    std::fs::create_dir_all(dir.join("locks"))?;
    let lock_path = dir
        .join("locks")
        .join(format!("{:x}.lock", Sha256::digest(serial.as_bytes())));
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    fs2::FileExt::try_lock_exclusive(&lock)
        .map_err(|_| anyhow::anyhow!("Another android-use daemon owns this device"))?;
    Ok(lock)
}

fn config_path() -> anyhow::Result<PathBuf> {
    Ok(backend::data_dir()?.join("connection.json"))
}
fn save_connection(connection: &Connection, name: Option<&str>) -> anyhow::Result<()> {
    let path = match name {
        None => config_path()?,
        Some(name) => {
            let file = instances::local_path(&backend::data_dir()?, name)?;
            let dir = file.parent().unwrap();
            std::fs::create_dir_all(dir)?;
            anyhow::ensure!(
                std::fs::symlink_metadata(dir)?.is_dir(),
                "Invalid instances directory"
            );
            file
        }
    };
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write;
    let mut file = options.open(&temp)?;
    file.write_all(&serde_json::to_vec(connection)?)?;
    file.sync_all()?;
    std::fs::rename(&temp, path)?;
    Ok(())
}
fn connection(url: Option<String>) -> anyhow::Result<Connection> {
    let saved = std::fs::read(config_path()?)
        .ok()
        .and_then(|b| serde_json::from_slice::<Connection>(&b).ok());
    let token = std::env::var("ANDROID_USE_TOKEN").ok();
    match (url, token, saved) {
        (Some(url), Some(token), _) => Ok(Connection { url, token }),
        (Some(url), None, Some(saved)) if url == saved.url => Ok(saved),
        (None, token, Some(mut saved)) => {
            if let Some(token) = token {
                saved.token = token;
            }
            Ok(saved)
        }
        _ => anyhow::bail!("Start android-use serve, or specify --url and ANDROID_USE_TOKEN"),
    }
}
fn saved_connection(name: Option<&str>) -> anyhow::Result<Connection> {
    match name {
        Some(name) => instances::read(&instances::local_path(&backend::data_dir()?, name)?),
        None => connection(None),
    }
}
async fn attached() -> anyhow::Result<Vec<Value>> {
    let mut command = tokio::process::Command::new(
        std::env::var_os("ANDROID_USE_ADB").unwrap_or_else(|| "adb".into()),
    );
    if cfg!(target_os = "macos") && std::env::var_os("ADB_LIBUSB").is_none() {
        command.env("ADB_LIBUSB", "1");
    }
    let output = command
        .args(["devices", "-l"])
        .output()
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "ADB is missing; install Android platform-tools and rerun android-use doctor"
            )
        })?;
    if !output.status.success() {
        anyhow::bail!("ADB device discovery failed");
    }
    Ok(android_use::device::parse_devices(
        &String::from_utf8_lossy(&output.stdout),
    ))
}
async fn select_serial(serial: Option<String>) -> anyhow::Result<String> {
    let all = attached().await?;
    let devices: Vec<_> = all.iter().filter(|d| d["state"] == "device").collect();
    // Name the blocking state (unauthorized, offline, missing) instead of a generic refusal.
    let blocked = |row: Option<&Value>| match row {
        Some(row) => format!(
            "{} is {}: {}",
            row["serial"].as_str().unwrap_or(""),
            row["state"].as_str().unwrap_or(""),
            row["hint"].as_str().unwrap_or("")
        ),
        None => android_use::device::hint_for("missing").to_string(),
    };
    match serial {
        Some(serial) if devices.iter().any(|d| d["serial"] == serial) => Ok(serial),
        Some(serial) => anyhow::bail!(blocked(all.iter().find(|d| d["serial"] == serial))),
        None if devices.len() == 1 => Ok(devices[0]["serial"].as_str().unwrap().into()),
        None if devices.is_empty() => anyhow::bail!(blocked(all.first())),
        None => anyhow::bail!("Several authorized devices are attached; pick one with --serial (see android-use doctor)"),
    }
}
async fn install_app(serial: &str, apk: &std::path::Path) -> anyhow::Result<()> {
    async fn adb(serial: &str, args: &[&str]) -> anyhow::Result<String> {
        let mut command = tokio::process::Command::new("adb");
        if cfg!(target_os = "macos") && std::env::var_os("ADB_LIBUSB").is_none() {
            command.env("ADB_LIBUSB", "1");
        }
        command.args(["-s", serial]).args(args).kill_on_drop(true);
        let output =
            tokio::time::timeout(std::time::Duration::from_secs(45), command.output()).await??;
        anyhow::ensure!(output.status.success(), "ADB installation/setup failed");
        Ok(String::from_utf8_lossy(&output.stdout).trim().into())
    }
    let pair = accessibility::load_pairing()?;
    adb(
        serial,
        &[
            "install",
            "-r",
            apk.to_str()
                .ok_or_else(|| anyhow::anyhow!("Invalid APK path"))?,
        ],
    )
    .await?;
    let package = "com.androiduse.phone";
    adb(
        serial,
        &[
            "shell",
            "pm",
            "grant",
            package,
            "android.permission.WRITE_SECURE_SETTINGS",
        ],
    )
    .await?;
    adb(
        serial,
        &[
            "shell",
            "cmd",
            "deviceidle",
            "whitelist",
            "+com.androiduse.phone",
        ],
    )
    .await?;
    if adb(serial, &["shell", "getprop", "ro.build.version.sdk"])
        .await?
        .parse::<u32>()
        .unwrap_or(0)
        >= 33
    {
        adb(
            serial,
            &[
                "shell",
                "pm",
                "grant",
                package,
                "android.permission.POST_NOTIFICATIONS",
            ],
        )
        .await?;
    }
    let current = adb(
        serial,
        &[
            "shell",
            "settings",
            "get",
            "secure",
            "enabled_accessibility_services",
        ],
    )
    .await?;
    let service = "com.androiduse.phone/com.androiduse.phone.PocketService";
    let mut entries: Vec<&str> = current
        .split(':')
        .filter(|s| !s.is_empty() && *s != "null")
        .collect();
    if !entries
        .iter()
        .any(|s| *s == service || *s == "com.androiduse.phone/.PocketService")
    {
        entries.push(service);
    }
    let enabled = entries.join(":");
    // Shell-quote existing settings, which may contain components from other apps.
    let quoted = format!("'{}'", enabled.replace('\'', "'\\''"));
    adb(
        serial,
        &[
            "shell",
            "settings",
            "put",
            "secure",
            "enabled_accessibility_services",
            &quoted,
        ],
    )
    .await?;
    adb(
        serial,
        &[
            "shell",
            "settings",
            "put",
            "secure",
            "accessibility_enabled",
            "1",
        ],
    )
    .await?;
    use base64::Engine as _;
    let config = base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(&pair)?);
    adb(
        serial,
        &[
            "shell",
            "am",
            "start",
            "-n",
            "com.androiduse.phone/.BootstrapActivity",
            "--es",
            "pairing",
            &config,
        ],
    )
    .await?;
    let actual = adb(
        serial,
        &[
            "shell",
            "settings",
            "get",
            "secure",
            "enabled_accessibility_services",
        ],
    )
    .await?;
    anyhow::ensure!(
        actual
            .split(':')
            .any(|s| s == service || s == "com.androiduse.phone/.PocketService"),
        "Accessibility not enabled; stop ADB runner first"
    );
    Ok(())
}

fn device_token(directory: &std::path::Path, serial: &str) -> anyhow::Result<String> {
    use base64::Engine as _;
    use std::io::Write;
    let directory = directory.join("tokens");
    std::fs::create_dir_all(&directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
    }
    let path = directory.join(format!("{:x}.token", Sha256::digest(serial.as_bytes())));
    if path.exists() {
        let metadata = std::fs::metadata(&path)?;
        if !metadata.is_file() || metadata.len() > 128 {
            anyhow::bail!("Device authorization file is invalid");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                anyhow::bail!("Device authorization file must be private");
            }
        }
        let token = std::fs::read_to_string(path)?;
        if base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(&token)
            .ok()
            .is_none_or(|bytes| bytes.len() != 32)
        {
            anyhow::bail!("Device authorization file is invalid");
        }
        return Ok(token);
    }
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|_| anyhow::anyhow!("Random source unavailable"))?;
    let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random);
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(token.as_bytes())?;
    file.sync_all()?;
    Ok(token)
}

/// Flow commands that never touch the daemon (a dry run included).
fn flow_needs_daemon(command: &FlowCommand) -> bool {
    match command {
        FlowCommand::Run { dry_run, .. } => !dry_run,
        FlowCommand::Draft { .. } => true,
        _ => false,
    }
}
/// A device that refuses everything; dry runs never call it.
struct NoDevice;
impl flow::FlowDevice for NoDevice {
    async fn actions(&self, _: Value, _: bool) -> Value {
        json!({"ok":false,"error":"no_device","outcome":"not_sent","retry_safe":true})
    }
    async fn elements(&self) -> Value {
        json!({"ok":false,"error":"no_device"})
    }
    async fn status(&self) -> Value {
        json!({"ok":false,"error":"no_device"})
    }
    async fn screenshot(&self) -> Result<Vec<u8>, String> {
        Err("no device".into())
    }
    async fn diagnose(&self, _: &str) -> Value {
        json!({"ok":false,"problem":"no_device"})
    }
}
/// Warn when a failed capture leaves an older file at the destination, so it
/// is not mistaken for a fresh screenshot. The file is left untouched.
fn stale_output_warning(output: &std::path::Path) -> Option<String> {
    output.exists().then(|| {
        format!(
            "warning: screenshot failed; {} was NOT updated and still holds an older capture",
            output.display()
        )
    })
}
async fn plan(
    registry: &std::path::Path,
    target: &str,
    inputs: &[String],
    from: Option<usize>,
    to: Option<usize>,
) -> anyhow::Result<Value> {
    let options = flow::RunOptions {
        inputs: flow::parse_inputs(inputs).map_err(|e| anyhow::anyhow!(e))?,
        from,
        to,
        dry_run: true,
        ..Default::default()
    };
    Ok(
        match flow::resolve(registry, target).and_then(|(id, path)| Ok((id, flow::load(&path)?))) {
            Ok((id, doc)) => flow::run(&NoDevice, &id, &doc, options).await,
            Err(message) => json!({"ok":false,"error":"flow_not_found","message":message}),
        },
    )
}
fn print_result(value: Value) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string(&value)?);
    if value.get("ok") == Some(&json!(false)) {
        std::process::exit(1);
    }
    Ok(())
}
/// ADB-only commands (`android-use adb ...`); the accessibility companion cannot run them.
const ADB_ONLY_FEATURES: &[&str] = &[
    "recents",
    "force-stop",
    "restart",
    "logcat",
    "pull",
    "package",
    "apps",
];
/// Builds the doctor output from ADB discovery and the live daemon status.
fn doctor_report(devices: Vec<Value>, adb_error: Option<String>, daemon: Option<Value>) -> Value {
    let live = daemon
        .as_ref()
        .filter(|status| status["ok"] != false && status["error"].is_null());
    let mut report = json!({"ok":true,"devices":devices});
    if let Some(error) = &adb_error {
        report["adb_error"] = json!(error);
    }
    let adb_serving = |device: &Value| {
        devices
            .iter()
            .any(|row| &row["serial"] == device && row["state"] == "device")
    };
    if let Some(status) = live {
        let backend = status["backend"].clone();
        report["daemon"] = json!({
            "connected": true,
            "backend": backend,
            "device": status["device"],
            "drivable": status["drivable"],
        });
        if backend == "accessibility" && !adb_serving(&status["device"]) {
            report["adb_only_unavailable"] = json!(ADB_ONLY_FEATURES);
            report["hint"] = json!("Driving through the on-phone accessibility daemon; ADB-only features (android-use adb ...) need USB debugging and are unavailable in this mode");
            return report;
        }
    } else {
        report["daemon"] = json!({"connected": false});
    }
    report["hint"] = json!(
        if let Some(error) = adb_error.filter(|_| devices.is_empty()) {
            if live.is_some() {
                "Each device row says what to fix; act only on a device with state device and no problem".to_string()
            } else {
                error
            }
        } else if devices.is_empty() {
            android_use::device::hint_for("missing").to_string()
        } else {
            "Each device row says what to fix; act only on a device with state device and no problem".to_string()
        }
    );
    report
}
const LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/leeguooooo/android-use/releases/latest";
/// First non-empty of GH_TOKEN, GITHUB_TOKEN. Never printed or logged.
fn github_token(var: impl Fn(&str) -> Option<String>) -> Option<String> {
    ["GH_TOKEN", "GITHUB_TOKEN"]
        .into_iter()
        .filter_map(var)
        .map(|token| token.trim().to_string())
        .find(|token| !token.is_empty())
}
/// Fetch the latest release, authenticated when a token is set. A 401 or 403
/// (stale or under-scoped token) is retried once without the token.
async fn latest_release(
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
) -> anyhow::Result<Value> {
    if let Some(token) = token {
        let response = client.get(url).bearer_auth(token).send().await?;
        if !matches!(response.status().as_u16(), 401 | 403) {
            return Ok(response.error_for_status()?.json().await?);
        }
    }
    Ok(client
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Pair {
            download_qr: true, ..
        } => {
            use std::io::IsTerminal;
            println!("Public ARM64 companion download only");
            println!("{}", accessibility::APK_URL);
            let color = std::io::stdout().is_terminal()
                && std::env::var_os("NO_COLOR").is_none()
                && std::env::var("TERM").as_deref() != Ok("dumb");
            for line in include_str!("companion-download.txt").lines() {
                if color {
                    println!("\x1b[97;40m{line}\x1b[0m");
                } else {
                    println!("{line}");
                }
            }
        }
        Commands::Pair {
            download_qr: false,
            host,
            phone_port,
            replace,
        } => {
            let host = host.ok_or_else(|| anyhow::anyhow!("Specify --host or --download-qr"))?;
            let pair = accessibility::pair_device(&host, phone_port, replace)?;
            eprintln!(
                "Companion APK (public download only): {}",
                accessibility::APK_URL
            );
            eprintln!("For a public download code, run android-use pair --download-qr in a separate terminal. Keep pairing JSON private.");
            if let Some(warning) = accessibility::pairing_warning(&pair) {
                eprintln!("{warning}");
            }
            println!("{}", serde_json::to_string(&pair)?);
        }
        Commands::InstallApp { serial, apk } => {
            let serial = select_serial(serial).await?;
            install_app(&serial, &apk).await?;
            println!(
                "{}",
                json!({"ok":true,"hint":"Pairing installed. Verify accessibility connection before turning developer options off."})
            );
        }
        Commands::Upgrade { check } => {
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(20))
                .user_agent("android-use")
                .build()?;
            let token = github_token(|key| std::env::var(key).ok());
            let release = latest_release(&client, LATEST_RELEASE_URL, token.as_deref()).await?;
            let tag = release["tag_name"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Release tag missing"))?;
            if !tag.starts_with('v')
                || !tag[1..]
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            {
                anyhow::bail!("Invalid release tag");
            }
            let update = tag != concat!("v", env!("CARGO_PKG_VERSION"));
            if check || !update {
                print_result(
                    json!({"ok":true,"version":env!("CARGO_PKG_VERSION"),"latest":tag,"update_available":update}),
                )?;
                return Ok(());
            }
            let exe = std::env::current_exe()?;
            let destination = exe
                .parent()
                .ok_or_else(|| anyhow::anyhow!("Install directory unavailable"))?;
            #[cfg(unix)]
            {
                use tokio::io::AsyncWriteExt;
                let mut child = tokio::process::Command::new("sh")
                    .env("ANDROID_USE_TAG", tag)
                    .env("ANDROID_USE_INSTALL_DIR", destination)
                    .stdin(std::process::Stdio::piped())
                    .spawn()?;
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(include_bytes!("../install.sh"))
                    .await?;
                if !child.wait().await?.success() {
                    anyhow::bail!("Release installer failed; existing binary was preserved");
                }
            }
            #[cfg(windows)]
            {
                let directory = backend::data_dir()?;
                std::fs::create_dir_all(&directory)?;
                let script = directory.join(format!("upgrade-{}.ps1", std::process::id()));
                std::fs::write(&script, include_bytes!("../install.ps1"))?;
                let status = tokio::process::Command::new("powershell.exe")
                    .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                    .arg(&script)
                    .arg("-Tag")
                    .arg(tag)
                    .arg("-InstallDir")
                    .arg(destination)
                    .status()
                    .await;
                let _ = std::fs::remove_file(script);
                if !status?.success() {
                    anyhow::bail!("Release installer failed");
                }
            }
            println!(
                "{}",
                json!({"ok":true,"installed":tag,"hint":"Restart a foreground daemon to use the new version; family upgrades refresh the skill"})
            );
        }
        Commands::Doctor => {
            let (mut devices, adb_error) = match attached().await {
                Ok(devices) => (devices, None),
                Err(error) => (Vec::new(), Some(error.to_string())),
            };
            // Read-only: never wakes, taps or unlocks the phone.
            for row in devices.iter_mut().filter(|r| r["state"] == "device") {
                let serial = row["serial"].as_str().unwrap_or_default().to_string();
                let health = android_use::device::diagnose(&serial).await;
                for key in ["awake", "locked", "problem", "hint"] {
                    row[key] = health[key].clone();
                }
            }
            // Same daemon status `status` reports; absent when no daemon answers.
            let daemon = match connection(cli.url)
                .ok()
                .and_then(|saved| DaemonClient::new(saved.url, saved.token, cli.owner).ok())
            {
                Some(client) => tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    client.request("/agent/status", None),
                )
                .await
                .ok(),
                None => None,
            };
            let mut report = doctor_report(devices, adb_error, daemon);
            report["companion_apk"] = json!(accessibility::APK_URL);
            if let Ok(pair) = accessibility::load_pairing() {
                if let Some(warning) = accessibility::pairing_warning(&pair) {
                    report["pairing_warning"] = json!(warning);
                }
            }
            println!("{report}");
        }
        Commands::Connect {
            instance,
            serial,
            port,
            accessibility,
            listen,
        } => {
            if let Some(name) = &instance {
                instances::local_path(&backend::data_dir()?, name)?;
            }
            let serial = if accessibility {
                anyhow::ensure!(
                    serial.is_none(),
                    "Use the paired device id, not --serial, for accessibility"
                );
                accessibility::load_pairing()?.device_id
            } else {
                select_serial(serial).await?
            };
            if let Ok(saved) = saved_connection(instance.as_deref()) {
                let client = DaemonClient::new(saved.url.clone(), saved.token, cli.owner.clone())?;
                let status = tokio::time::timeout(
                    std::time::Duration::from_millis(750),
                    client.request("/agent/status", None),
                )
                .await
                .unwrap_or(json!({"drivable":false}));
                if status["human_handoff"] == true
                    || status["owner"]
                        .as_str()
                        .is_some_and(|owner| owner != cli.owner)
                {
                    anyhow::bail!("Another session holds this device");
                }
                if status["drivable"] == true {
                    if status["device"] != serial {
                        anyhow::bail!("Existing daemon serves another device");
                    }
                    print_result(status)?;
                    return Ok(());
                }
                // Its owner already authorized shutdown. Do not attempt to
                // reacquire that stopping session's lease; wait for its lock.
                if status["error"] != "control_stopping" {
                    let response = client.request("/agent/disconnect", Some(json!({}))).await;
                    if response["error"] == "device_busy" {
                        anyhow::bail!("Another session owns the existing daemon");
                    }
                }
            }
            let dir = backend::data_dir()?;
            std::fs::create_dir_all(&dir)?;
            // A just-disconnected daemon may still be removing its runner.
            // Wait for its lock, then leave the actual acquisition to serve.
            let lock_path = dir
                .join("locks")
                .join(format!("{:x}.lock", Sha256::digest(serial.as_bytes())));
            if lock_path.exists() {
                let lock = OpenOptions::new().read(true).write(true).open(lock_path)?;
                let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while fs2::FileExt::try_lock_exclusive(&lock).is_err() {
                    if std::time::Instant::now() >= until {
                        anyhow::bail!("Existing daemon has not released its device yet");
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
                fs2::FileExt::unlock(&lock)?;
            }
            let mut options = OpenOptions::new();
            options.create(true).append(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let log = options.open(dir.join("daemon.log"))?;
            let mut daemon = tokio::process::Command::new(std::env::current_exe()?);
            // The daemon must survive the invoking CLI's terminal/process group.
            #[cfg(unix)]
            unsafe {
                daemon.pre_exec(|| {
                    if libc::setsid() == -1 {
                        Err(std::io::Error::last_os_error())
                    } else {
                        Ok(())
                    }
                });
            }
            #[cfg(windows)]
            daemon.creation_flags(0x00000008 | 0x00000200);
            daemon.args(["serve", "--port", &port.to_string()]);
            if let Some(name) = &instance {
                daemon.args(["--instance", name]);
            }
            if accessibility {
                daemon.args(["--accessibility", "--listen", &listen.to_string()]);
            } else {
                daemon.args(["--serial", &serial]);
            }
            let mut child = daemon
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(log)
                .spawn()?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
            loop {
                if child.try_wait()?.is_some() {
                    anyhow::bail!(
                        "Daemon startup failed; inspect private ~/.android-use/daemon.log"
                    );
                }
                if let Ok(saved) = saved_connection(instance.as_deref()) {
                    if let Ok(client) = DaemonClient::new(saved.url, saved.token, cli.owner.clone())
                    {
                        let status = tokio::time::timeout(
                            std::time::Duration::from_millis(750),
                            client.request("/agent/status", None),
                        )
                        .await
                        .unwrap_or(json!({"drivable":false}));
                        if status["drivable"] == true && status["device"] == serial {
                            print_result(status)?;
                            break;
                        }
                    }
                }
                if std::time::Instant::now() >= deadline {
                    child.kill().await?;
                    anyhow::bail!("Daemon startup timed out");
                }
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        }
        Commands::Setup => {
            let path = backend::setup_runner().await?;
            println!(
                "{}",
                json!({"ok":true,"runner":path,"sha256":backend::RUNNER_SHA256,"requires":"adb and an Android with authorized USB debugging"})
            );
        }
        Commands::Serve {
            instance,
            serial,
            port,
            runner_jar,
            accessibility,
            listen,
        } => {
            let _pairing_guard = accessibility
                .then(accessibility::pairing_lock)
                .transpose()?;
            let pairing = if accessibility {
                Some(accessibility::load_pairing()?)
            } else {
                None
            };
            let serial = pairing
                .as_ref()
                .map(|p| p.device_id.clone())
                .or(serial)
                .ok_or_else(|| anyhow::anyhow!("--serial required"))?;
            if serial.is_empty() || serial.len() > 255 || serial.chars().any(char::is_control) {
                anyhow::bail!("Invalid Android serial");
            }
            let dir = backend::data_dir()?;
            std::fs::create_dir_all(dir.join("locks"))?;
            let _name_lock = if let Some(name) = &instance {
                instances::local_path(&dir, name)?;
                let lock = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(dir.join("locks").join(format!("instance-{name}.lock")))?;
                fs2::FileExt::try_lock_exclusive(&lock)
                    .map_err(|_| anyhow::anyhow!("Another daemon owns this instance name"))?;
                Some(lock)
            } else {
                None
            };
            let _device_lock = device_lock(&dir, &serial)?;
            let listener =
                tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
            let url = format!("http://{}", listener.local_addr()?);
            let token = device_token(&dir, &serial)?;
            let mut phone_server = None;
            let mut device = if let Some(pair) = pairing {
                if let Some(warning) = accessibility::pairing_warning(&pair) {
                    eprintln!("{warning}");
                }
                let (cert, key) = accessibility::tls_paths(&pair)?;
                let bridge = accessibility::Bridge::new(pair);
                let tls = axum_server::tls_rustls::RustlsConfig::from_pem_file(cert, key).await?;
                let listener = std::net::TcpListener::bind(listen)?;
                listener.set_nonblocking(true)?;
                let api = bridge.router();
                let handle = axum_server::Handle::new();
                let task_handle = handle.clone();
                let task = tokio::spawn(async move {
                    axum_server::from_tcp_rustls(listener, tls)
                        .handle(task_handle)
                        .serve(api.into_make_service())
                        .await
                });
                phone_server = Some((handle, task));
                AndroidBackend::from_accessibility(serial, bridge)
            } else {
                let jar = match runner_jar {
                    Some(path) => path,
                    None => backend::setup_runner().await?,
                };
                AndroidBackend::connect(serial, &jar).await
            }
            .map_err(|e| anyhow::anyhow!("{}: {}", e.error, e.message))?;
            if let Err(error) = save_connection(
                &Connection {
                    url: url.clone(),
                    token: token.clone(),
                },
                instance.as_deref(),
            ) {
                device.close().await;
                return Err(error);
            }
            let bridge = device.bridge();
            let session = Arc::new(Mutex::new(Session::new(device)));
            let stopping = session.lock().await.control.stopping.clone();
            eprintln!("android-use listening at {url}; connection credentials saved privately");
            let api = http::router(
                ApiState::new(session.clone(), token)
                    .with_phone_bridge(bridge)
                    .with_backend(if accessibility {
                        "accessibility"
                    } else {
                        "adb"
                    }),
            );
            let served = axum::serve(listener, api)
                .with_graceful_shutdown(async move {
                    tokio::select! {
                        _ = tokio::signal::ctrl_c() => {},
                        _ = async { while !stopping.load(std::sync::atomic::Ordering::Acquire) { tokio::time::sleep(std::time::Duration::from_millis(50)).await; } } => {},
                    }
                    stopping.store(true, std::sync::atomic::Ordering::Release);
                })
                .await;
            session.lock().await.control.backend.close().await;
            if let Some((handle, task)) = phone_server {
                handle.shutdown();
                let _ = task.await;
            }
            served?;
        }
        Commands::Adb { serial, command } => {
            let client = connection(cli.url)
                .ok()
                .and_then(|saved| DaemonClient::new(saved.url, saved.token, cli.owner).ok());
            let status = match &client {
                Some(client) => tokio::time::timeout(
                    std::time::Duration::from_secs(3),
                    client.request("/agent/status", None),
                )
                .await
                .unwrap_or(json!({})),
                None => json!({}),
            };
            let daemon_serial = status["device"].as_str().map(str::to_string);
            let usable = attached().await.unwrap_or_default();
            let serial = match (serial, daemon_serial) {
                (Some(serial), _) => select_serial(Some(serial)).await,
                (None, Some(device))
                    if usable
                        .iter()
                        .any(|row| row["serial"] == device && row["state"] == "device") =>
                {
                    Ok(device)
                }
                _ => select_serial(None).await,
            };
            let serial = match serial {
                Ok(serial) => serial,
                Err(error) => {
                    // Without ADB, recents still works through an accessibility daemon.
                    if let (android_use::tools::AdbCommand::Recents, Some(client), true) =
                        (&command, &client, status["backend"] == "accessibility")
                    {
                        return print_result(
                            client
                                .request("/agent/device", Some(json!({"command":"recents"})))
                                .await,
                        );
                    }
                    let message = match command {
                        android_use::tools::AdbCommand::ForceStop { .. }
                        | android_use::tools::AdbCommand::Restart { .. } => {
                            format!("{} ({error})", android_use::tools::FORCE_STOP_NEEDS_ADB)
                        }
                        _ => format!("This command needs USB debugging, which the accessibility companion does not provide: {error}"),
                    };
                    return print_result(
                        json!({"ok":false,"error":"adb_required","message":message}),
                    );
                }
            };
            // Never authorize a direct ADB write against one device with
            // another device's lease. Keep the serial lock across the write
            // when this CLI has no verified daemon for the selected device.
            let same_device = status["device"] == serial;
            let _direct_guard = if command.mutates() {
                if let Some(client) = client.as_ref().filter(|_| same_device) {
                    let lease = client.request("/agent/lease", Some(json!({}))).await;
                    if lease["ok"] != true {
                        return print_result(lease);
                    }
                    None
                } else {
                    match device_lock(&backend::data_dir()?, &serial) {
                        Ok(lock) => Some(lock),
                        Err(_) => return print_result(phone_control::Failure::not_sent(
                            "device_busy", "Could not lock the selected device. Use phone_instances and its matching daemon.",
                        ).json()),
                    }
                }
            } else {
                None
            };
            let foreground = status["app"]
                .as_str()
                .filter(|_| same_device)
                .map(str::to_string);
            print_result(android_use::tools::run_adb(&serial, command, foreground).await)?;
        }
        Commands::Flow { command } if !flow_needs_daemon(&command) => {
            let registry = flow::registry_dir()?;
            let runs = flow::runs_root().ok();
            let value = match command {
                FlowCommand::List { app, category } => flow::list(
                    &registry,
                    runs.as_deref(),
                    app.as_deref(),
                    category.as_deref(),
                ),
                FlowCommand::Info { flow: target } => {
                    flow::info(&registry, runs.as_deref(), &target)
                }
                FlowCommand::Validate {
                    flow: target,
                    inputs,
                } => plan(&registry, &target, &inputs, None, None).await?,
                FlowCommand::Run {
                    flow: target,
                    inputs,
                    from,
                    to,
                    ..
                } => plan(&registry, &target, &inputs, from, to).await?,
                FlowCommand::Update => flow::update(&registry).await,
                FlowCommand::Report {
                    flow: target,
                    note,
                    confirm,
                } => flow::report(
                    &registry,
                    runs.as_deref(),
                    &target,
                    note.as_deref(),
                    confirm,
                ),
                FlowCommand::Publish {
                    source,
                    id,
                    confirm,
                    allow_unverified,
                } => flow::publish(&registry, &source, &id, confirm, allow_unverified),
                FlowCommand::Draft { .. } => unreachable!(),
            };
            print_result(value)?;
        }
        Commands::Mcp | Commands::Instances => {
            let mut nonce = [0; 8];
            getrandom::fill(&mut nonce).map_err(|_| anyhow::anyhow!("Cannot create MCP owner"))?;
            let owner = format!(
                "mcp-{}-{:016x}",
                std::process::id(),
                u64::from_le_bytes(nonce)
            );
            let default = if cli.url.is_some() || config_path()?.try_exists()? {
                let c = connection(cli.url)?;
                Some(DaemonClient::new(c.url, c.token, owner.clone())?)
            } else {
                None
            };
            let inventory = Inventory::load(&backend::data_dir()?, default, &owner)?;
            if matches!(cli.command, Commands::Instances) {
                print_result(inventory.list().await)?;
            } else {
                let service = AndroidHandler::from_inventory(inventory.clone())
                    .serve(stdio())
                    .await?;
                let waited = service.waiting().await;
                inventory.release_used().await;
                waited?;
            }
        }
        command => {
            let connection = match &command {
                Commands::Disconnect {
                    instance: Some(name),
                }
                | Commands::Status {
                    instance: Some(name),
                } => saved_connection(Some(name))?,
                _ => connection(cli.url)?,
            };
            let client = DaemonClient::new(connection.url, connection.token, cli.owner)?;
            match command {
                Commands::Disconnect { .. } => {
                    print_result(client.request("/agent/disconnect", Some(json!({}))).await)?
                }
                Commands::Status { .. } => {
                    print_result(client.request("/agent/status", None).await)?
                }
                Commands::Capabilities => {
                    print_result(client.request("/agent/capabilities", None).await)?
                }
                Commands::Elements { since, observe } => {
                    let path = if observe {
                        "/agent/elements?observe=true".into()
                    } else if let Some(id) = since {
                        if !id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                        {
                            anyhow::bail!("Invalid snapshot token");
                        }
                        format!("/agent/elements?since={id}")
                    } else {
                        "/agent/elements".into()
                    };
                    print_result(client.request(&path, None).await)?;
                }
                Commands::Act { json: text } => {
                    let value: Value = serde_json::from_str(&text)?;
                    let path = if value.get("steps").is_some() {
                        "/agent/actions"
                    } else {
                        "/agent/input"
                    };
                    print_result(client.request(path, Some(value)).await)?;
                }
                Commands::Screenshot {
                    output,
                    max_width,
                    crop,
                } => {
                    let captured = match client.screenshot().await {
                        Ok(bytes) if max_width.is_some() || crop.is_some() => {
                            android_use::tools::resize_png(&bytes, max_width, crop.as_deref())
                        }
                        other => other,
                    };
                    let bytes = match captured {
                        Ok(bytes) => bytes,
                        Err(e) => {
                            if let Some(w) = stale_output_warning(&output) {
                                eprintln!("{w}");
                            }
                            return Err(anyhow::anyhow!(e));
                        }
                    };
                    tokio::fs::write(&output, bytes).await?;
                    println!("{}", json!({"ok":true,"path":output}));
                }
                Commands::Release => {
                    print_result(client.request("/agent/release", Some(json!({}))).await)?
                }
                Commands::Flow {
                    command: FlowCommand::Draft { out, reset },
                } => {
                    if reset {
                        print_result(client.request("/agent/flow/reset", Some(json!({}))).await)?;
                    } else {
                        let draft = client.request("/agent/flow/draft", None).await;
                        print_result(flow::finish_draft(draft, out.as_deref()))?;
                    }
                }
                Commands::Flow {
                    command:
                        FlowCommand::Run {
                            flow: target,
                            inputs,
                            from,
                            to,
                            dry_run,
                            confirm,
                            timeout_scale,
                            dir,
                            record,
                            logcat,
                            screenshot_each,
                            quiet,
                            no_preflight,
                            record_trail,
                        },
                } => {
                    let registry = flow::registry_dir()?;
                    let (id, path) =
                        flow::resolve(&registry, &target).map_err(|e| anyhow::anyhow!(e))?;
                    let doc = flow::load(&path).map_err(|e| anyhow::anyhow!(e))?;
                    let options = flow::RunOptions {
                        inputs: flow::parse_inputs(&inputs).map_err(|e| anyhow::anyhow!(e))?,
                        from,
                        to,
                        dry_run,
                        confirm,
                        timeout_scale,
                        run_dir: dir,
                        echo_events: !quiet,
                        capture: flow::CaptureOptions { record, logcat },
                        screenshot_each,
                        preflight: !no_preflight,
                        record_trail,
                    };
                    print_result(flow::run(&client, &id, &doc, options).await)?;
                }
                Commands::Flow { .. } => unreachable!(),
                Commands::Mcp
                | Commands::Instances
                | Commands::Pair { .. }
                | Commands::InstallApp { .. }
                | Commands::Setup
                | Commands::Serve { .. }
                | Commands::Doctor
                | Commands::Adb { .. }
                | Commands::Upgrade { .. }
                | Commands::Connect { .. } => unreachable!(),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_authorization_survives_reconnect_and_is_device_specific() {
        let directory = tempfile::tempdir().unwrap();
        let first = device_token(directory.path(), "fixture-a").unwrap();
        assert_eq!(first, device_token(directory.path(), "fixture-a").unwrap());
        assert_ne!(first, device_token(directory.path(), "fixture-b").unwrap());
    }
    #[test]
    fn corrupt_authorization_is_refused_without_silent_rotation() {
        let directory = tempfile::tempdir().unwrap();
        device_token(directory.path(), "fixture-a").unwrap();
        let path = directory
            .path()
            .join("tokens")
            .join(format!("{:x}.token", Sha256::digest(b"fixture-a")));
        std::fs::write(&path, "invalid").unwrap();
        assert!(device_token(directory.path(), "fixture-a").is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "invalid");
    }
    #[cfg(unix)]
    #[test]
    fn shared_authorization_permissions_are_refused() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        device_token(directory.path(), "fixture-a").unwrap();
        let path = directory
            .path()
            .join("tokens")
            .join(format!("{:x}.token", Sha256::digest(b"fixture-a")));
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(device_token(directory.path(), "fixture-a").is_err());
    }
    #[test]
    fn doctor_reports_accessibility_daemon_without_adb_hint() {
        let status = json!({"ok":true,"backend":"accessibility","device":"5d00","drivable":true});
        let report = doctor_report(Vec::new(), None, Some(status));
        assert_eq!(report["daemon"]["connected"], true);
        assert_eq!(report["daemon"]["backend"], "accessibility");
        assert_eq!(report["daemon"]["device"], "5d00");
        let unavailable = report["adb_only_unavailable"].as_array().unwrap();
        for feature in ["logcat", "pull", "force-stop"] {
            assert!(unavailable.contains(&json!(feature)));
        }
        assert!(!report["hint"]
            .as_str()
            .unwrap()
            .contains("USB debugging and authorize"));
        assert!(report["hint"].as_str().unwrap().contains("accessibility"));
    }
    #[test]
    fn doctor_without_daemon_keeps_missing_device_hint() {
        let report = doctor_report(Vec::new(), None, None);
        assert_eq!(report["daemon"]["connected"], false);
        assert!(report.get("adb_only_unavailable").is_none());
        assert_eq!(report["hint"], android_use::device::hint_for("missing"));
    }
    #[test]
    fn doctor_with_adb_attached_daemon_lists_no_unavailable_features() {
        let devices = vec![json!({"serial":"5d00","state":"device"})];
        let status = json!({"ok":true,"backend":"accessibility","device":"5d00","drivable":true});
        let report = doctor_report(devices, None, Some(status));
        assert_eq!(report["daemon"]["connected"], true);
        assert!(report.get("adb_only_unavailable").is_none());
    }
    #[test]
    fn github_token_prefers_first_non_empty() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |key: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert_eq!(github_token(env(&[])), None);
        assert_eq!(
            github_token(env(&[("GH_TOKEN", "a"), ("GITHUB_TOKEN", "b")])),
            Some("a".into())
        );
        assert_eq!(
            github_token(env(&[("GH_TOKEN", " "), ("GITHUB_TOKEN", "b")])),
            Some("b".into())
        );
    }
    /// Serves a release; answers 401 to the "stale" token. Records each request's Authorization.
    async fn release_server() -> (String, Arc<std::sync::Mutex<Vec<Option<String>>>>) {
        use axum::{http::HeaderMap, http::StatusCode, routing::get, Json, Router};
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        let app = Router::new().route(
            "/latest",
            get(move |headers: HeaderMap| {
                let log = log.clone();
                async move {
                    let auth = headers
                        .get("authorization")
                        .map(|v| v.to_str().unwrap().to_string());
                    log.lock().unwrap().push(auth.clone());
                    if auth.as_deref() == Some("Bearer stale") {
                        return Err(StatusCode::UNAUTHORIZED);
                    }
                    Ok(Json(json!({"tag_name":"v9.9.9"})))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}/latest"), seen)
    }
    #[tokio::test]
    async fn latest_release_sends_token_and_retries_anonymously_on_401() {
        let client = reqwest::Client::new();
        let (url, seen) = release_server().await;
        let release = latest_release(&client, &url, Some("good")).await.unwrap();
        assert_eq!(release["tag_name"], "v9.9.9");
        assert_eq!(*seen.lock().unwrap(), vec![Some("Bearer good".to_string())]);
        seen.lock().unwrap().clear();
        let release = latest_release(&client, &url, Some("stale")).await.unwrap();
        assert_eq!(release["tag_name"], "v9.9.9");
        assert_eq!(
            *seen.lock().unwrap(),
            vec![Some("Bearer stale".to_string()), None]
        );
        seen.lock().unwrap().clear();
        latest_release(&client, &url, None).await.unwrap();
        assert_eq!(*seen.lock().unwrap(), vec![None]);
    }
    #[test]
    fn doctor_treats_unreachable_daemon_as_disconnected() {
        let status = json!({"ok":false,"error":"daemon_unreachable"});
        let report = doctor_report(Vec::new(), None, Some(status));
        assert_eq!(report["daemon"]["connected"], false);
    }
}

#[cfg(test)]
mod stale_output_tests {
    use super::stale_output_warning;
    #[test]
    fn warns_only_when_destination_exists() {
        let dir = std::env::temp_dir().join(format!("au-stale-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shot.png");
        let _ = std::fs::remove_file(&path);
        assert!(stale_output_warning(&path).is_none());
        std::fs::write(&path, b"old").unwrap();
        let w = stale_output_warning(&path).unwrap();
        assert!(w.contains("NOT updated"));
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
