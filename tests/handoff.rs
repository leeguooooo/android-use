use android_use::{
    http::{router, ApiState, Session},
    mcp::DaemonClient,
};
use phone_control::{BackendFuture, DeviceBackend, Dispatch, Screen};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::Mutex;

struct Mock;
impl DeviceBackend for Mock {
    fn platform(&self) -> &'static str {
        "android"
    }
    fn read(&mut self) -> BackendFuture<'_, Screen> {
        Box::pin(async {
            Ok(Screen {
                device: "fixture".into(),
                app: "app".into(),
                width: 100.0,
                height: 200.0,
                elements: vec![],
            })
        })
    }
    fn dispatch(&mut self, _: Dispatch) -> BackendFuture<'_, ()> {
        panic!("unexpected input during handoff")
    }
    fn screenshot(&mut self) -> BackendFuture<'_, Vec<u8>> {
        Box::pin(async { Ok(b"\x89PNG\r\n\x1a\n".to_vec()) })
    }
}

async fn daemon() -> String {
    let app = router(ApiState::new(
        Arc::new(Mutex::new(Session::new(Mock))),
        "fixture-token".into(),
    ));
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", socket.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    url
}
fn client(url: &str, owner: &str) -> DaemonClient {
    DaemonClient::new(url.into(), "fixture-token".into(), owner.into()).unwrap()
}
async fn set_mode(client: &DaemonClient, mode: &str) -> Value {
    client
        .request("/agent/mode", Some(json!({"mode":mode,"confirm":true})))
        .await
}

#[tokio::test]
async fn human_handoff_blocks_all_automation_until_same_operator_returns_control() {
    let url = daemon().await;
    let agent = client(&url, "agent");
    let human = client(&url, "desk");
    let denied = DaemonClient::new(url.clone(), "wrong".into(), "desk".into()).unwrap();
    assert_eq!(set_mode(&denied, "human").await["error"], "unauthorized");
    assert_eq!(
        human
            .request("/agent/mode", Some(json!({"mode":"human"})))
            .await["error"],
        "invalid_mode"
    );
    assert_eq!(set_mode(&human, "unknown").await["error"], "invalid_mode");
    assert_eq!(
        agent.request("/agent/lease", Some(json!({}))).await["ok"],
        true
    );
    for _ in 0..2 {
        assert_eq!(set_mode(&human, "human").await["human_handoff"], true);
    }
    let status = agent.request("/agent/status", None).await;
    assert_eq!(status["owner"], "desk");
    assert_eq!(status["human_handoff"], true);
    assert_eq!(status["released"], true);
    assert_eq!(status["drivable"], false);
    assert_eq!(status["available"], true);
    for (path, body) in [
        ("/agent/lease", json!({})),
        ("/agent/actions", json!({"steps":[{"type":"back"}]})),
        ("/agent/input", json!({"type":"home"})),
        ("/agent/device", json!({"command":"recents"})),
        ("/agent/flow/reset", json!({})),
        ("/agent/disconnect", json!({})),
        ("/agent/release", json!({})),
        ("/agent/mode", json!({"mode":"agent","confirm":true})),
        ("/agent/mode", json!({"mode":"human","confirm":true})),
    ] {
        let blocked = agent.request(path, Some(body)).await;
        assert_eq!(blocked["error"], "human_handoff", "{path}: {blocked}");
        assert_eq!(blocked["outcome"], "not_sent");
        assert_eq!(blocked["retry_safe"], false);
    }
    assert_eq!(
        human.request("/agent/lease", Some(json!({}))).await["error"],
        "human_handoff"
    );
    assert_eq!(
        human.request("/agent/elements", None).await["error"],
        "human_handoff"
    );
    assert!(agent
        .screenshot()
        .await
        .unwrap_err()
        .contains("human_handoff"));
    assert!(agent.observe_screenshot().await.is_ok());
    assert_eq!(
        agent.request("/agent/observe/elements", None).await["observed"],
        true
    );
    assert_eq!(set_mode(&human, "agent").await["human_handoff"], false);
    assert_eq!(
        agent.request("/agent/lease", Some(json!({}))).await["ok"],
        true
    );
    // A repeated handback must not evict a newly acquired lease.
    assert_eq!(set_mode(&human, "agent").await["ok"], true);
    let status = human.request("/agent/status", None).await;
    assert_eq!(status["owner"], "agent");
    assert_eq!(status["drivable"], true);
    assert_eq!(status["human_handoff"], false);
}

#[tokio::test]
async fn observers_leave_leases_alone_and_other_sessions_stay_independent() {
    let url = daemon().await;
    let agent = client(&url, "agent");
    let watch = client(&url, "watch");
    let other = client(&daemon().await, "agent");
    for owner in [Value::Null, json!("agent")] {
        if !owner.is_null() {
            assert_eq!(
                agent.request("/agent/lease", Some(json!({}))).await["ok"],
                true
            );
        }
        assert!(watch.observe_screenshot().await.is_ok());
        assert_eq!(
            watch.request("/agent/observe/elements", None).await["observed"],
            true
        );
        assert_eq!(watch.request("/agent/status", None).await["owner"], owner);
    }
    assert_eq!(set_mode(&watch, "human").await["ok"], true);
    assert_eq!(
        other.request("/agent/lease", Some(json!({}))).await["ok"],
        true
    );
}
