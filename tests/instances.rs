use android_use::instances::{local_path, Inventory};
use android_use::mcp::DaemonClient;
use axum::{
    http::HeaderMap,
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

type Calls = Arc<Mutex<Vec<String>>>;

async fn fixture(name: &'static str, calls: Calls) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let api = Router::new()
        .route("/agent/status", get(move || async move {
            Json(json!({"ok":true,"device":name,"drivable":true,"owner":null,"released":false,"human_handoff":false}))
        }))
        .route("/agent/input", post(move |headers: HeaderMap, Json(body): Json<Value>| async move {
            assert_eq!(headers["authorization"], format!("Bearer secret-{name}"));
            assert!(headers["x-phone-owner"].to_str().unwrap().starts_with("mcp-"));
            assert_eq!(body, json!({"type":"tap","x":0.25,"y":0.5}));
            calls.lock().unwrap().push(name.into());
            Json(json!({"ok":true,"device":name}))
        }));
    tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
    url
}

fn register(root: &Path, name: &str, url: &str, token: &str) {
    let path = root.join(format!("instances/{name}.json"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, json!({"url":url,"token":token}).to_string()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[tokio::test]
async fn stdio_selects_exactly_one_instance_per_call_and_never_falls_back() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".android-use");
    let calls = Calls::default();
    let default = fixture("default", calls.clone()).await;
    let local = fixture("pixel", calls.clone()).await;
    let remote = fixture("tunnel", calls.clone()).await;
    register(&root, "pixel", &local, "secret-pixel");
    register(&root, "lab/pixel", &remote, "secret-tunnel");
    register(&root, "invalid", "http://192.0.2.1:44322", "secret-invalid");
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_android-use"))
        .args(["--url", &default, "mcp"])
        .env("HOME", home.path())
        .env("ANDROID_USE_TOKEN", "secret-default")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let requests = [
        json!({"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"fleet","version":"1"}}}),
        json!({"method":"tools/call","params":{"name":"phone_instances","arguments":{}}}),
        json!({"method":"tools/call","params":{"name":"phone_tap","arguments":{"instance":"lab/pixel","x":0.25,"y":0.5}}}),
        json!({"method":"tools/call","params":{"name":"phone_tap","arguments":{"instance":"lab/missing","x":0.25,"y":0.5}}}),
        json!({"method":"tools/call","params":{"name":"phone_tap","arguments":{"instance":"invalid","x":0.25,"y":0.5}}}),
        json!({"method":"tools/call","params":{"name":"phone_tap","arguments":{"instance":"pixel","x":0.25,"y":0.5}}}),
        json!({"method":"tools/call","params":{"name":"phone_tap","arguments":{"x":0.25,"y":0.5}}}),
    ];
    for (id, mut req) in requests.into_iter().enumerate() {
        req["id"] = json!(id);
        req["jsonrpc"] = json!("2.0");
        input
            .write_all(format!("{req}\n").as_bytes())
            .await
            .unwrap();
        let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(!line.contains("secret-"));
        let reply: Value = serde_json::from_str(&line).unwrap();
        let data = &reply["result"]["structuredContent"];
        match id {
            0 => input
                .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
                .await
                .unwrap(),
            1 => {
                let rows = data["instances"].as_array().unwrap();
                assert_eq!(rows.len(), 4);
                assert_eq!(rows[0]["instance"], "default");
                assert_eq!(rows[1]["available"], false);
                assert_eq!(rows[2]["instance"], "lab/pixel");
                assert_eq!(rows[2]["device"], "tunnel");
                assert_eq!(rows[2]["drivable"], true);
                assert_eq!(rows[2]["human_handoff"], false);
                assert_eq!(rows[2]["released"], false);
                assert!(rows[2]["owner"].is_null());
                assert_eq!(rows[3]["instance"], "pixel");
                assert!(calls.lock().unwrap().is_empty());
            }
            2 => assert_eq!(data["device"], "tunnel"),
            3 => assert_eq!(data["error"], "unknown_instance"),
            4 => assert_eq!(data["error"], "invalid_instance_configuration"),
            5 => assert_eq!(data["device"], "pixel"),
            6 => assert_eq!(data["device"], "default"),
            _ => unreachable!(),
        }
    }
    assert_eq!(*calls.lock().unwrap(), ["tunnel", "pixel", "default"]);
    drop(input);
    tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap();
}

#[test]
fn named_inventory_never_implicitly_selects_a_device_or_retargets_a_live_session() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    for name in ["", "default", "Default", "..", "/etc", "host/name", "a\\b"] {
        assert!(local_path(path, name).is_err());
    }
    register(path, "only", "http://127.0.0.1:44324", "token");
    let inventory = Inventory::load(path, None, "test").unwrap();
    assert!(inventory.select(None).is_err());
    assert!(inventory.select(Some("../only")).is_err());
    register(path, "only", "http://127.0.0.1:44325", "token");
    assert_eq!(
        inventory.select(Some("only")).unwrap().url,
        "http://127.0.0.1:44324"
    );
    for url in [
        "http://127.0.0.1:8080/agent/input",
        "http://0.0.0.0:8080",
        "http://127.0.0.1/?q=x",
    ] {
        assert!(DaemonClient::new(url.into(), "token".into(), "test".into()).is_err());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            local_path(path, "only").unwrap(),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert!(Inventory::load(path, None, "test")
            .unwrap()
            .select(Some("only"))
            .is_err());
    }
}

#[cfg(unix)]
#[test]
fn direct_adb_cannot_bypass_another_instances_device_lock() {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".android-use/locks");
    fs::create_dir_all(&dir).unwrap();
    let lock = fs::File::create(dir.join(format!("{:x}.lock", Sha256::digest(b"pixel")))).unwrap();
    fs2::FileExt::try_lock_exclusive(&lock).unwrap();
    let adb = home.path().join("adb");
    fs::write(&adb, "#!/bin/sh\nif [ \"$1\" = devices ]; then printf 'List of devices attached\\npixel device usb:1\\n'; else touch \"$HOME/unexpected\"; fi\n").unwrap();
    fs::set_permissions(&adb, fs::Permissions::from_mode(0o700)).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_android-use"))
        .args(["adb", "--serial", "pixel", "recents"])
        .env("HOME", home.path())
        .env("ANDROID_USE_ADB", adb)
        .output()
        .unwrap();
    let data: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(data["error"], "device_busy");
    assert!(!home.path().join("unexpected").exists());
}
