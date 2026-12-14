//! ADB-only, user-mediated text transfer. No background clipboard API,
//! polling, WebView bridge, file, server log or persistent forwarding.
use super::adb;
use axum::{
    body::Bytes,
    extract::DefaultBodyLimit,
    http::{HeaderMap, StatusCode},
    response::Html,
    routing::get as get_route,
    Router,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

const PAGE: &str = r#"<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Android Use — Share text</title>
<h2>Share text with the connected computer</h2>
<p>Only share text you intend to print in the computer's terminal. Never paste passwords, verification codes or private keys.</p>
<p>请粘贴要交给已连接电脑的文字，确认后将显示在终端。不要粘贴密码、验证码或密钥。</p>
<textarea id="text" rows="7" cols="28" autocomplete="off" spellcheck="false"></textarea>
<p><button id="send">Send text / 确认发送</button> <button id="cancel">Cancel / 取消</button></p>
<p id="status"></p>
<script>
const field=document.getElementById('text');
async function finish(action) {
  const value=action==='send'?field.value:'';
  if(action==='send'&&!value.length)return;
  try {
    const r=await fetch(location.pathname,{method:'POST',headers:{'X-Android-Use':action},body:value,cache:'no-store'});
    if(!r.ok)throw Error();
    field.value='';
    document.body.textContent=action==='send'?'Sent · 已发送':'Cancelled · 已取消';
  }catch{document.getElementById('status').textContent='Transfer not confirmed. Check the terminal. 请查看终端。'}
}
document.getElementById('send').onclick=()=>finish('send');
document.getElementById('cancel').onclick=()=>finish('cancel');
window.addEventListener('pagehide',()=>{field.value=''});
</script></html>"#;

fn page(route: &str, origin: String, tx: oneshot::Sender<Option<String>>) -> Router {
    let sender = Arc::new(Mutex::new(Some(tx)));
    Router::new().route(route, get_route(|| async {
        ([
            ("cache-control","no-store"),
            ("referrer-policy","no-referrer"),
            ("content-security-policy","default-src 'none'; script-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"),
        ],Html(PAGE))
    }).post(move |headers: HeaderMap, body: Bytes| async move {
        if headers.get("origin").and_then(|v|v.to_str().ok()) != Some(origin.as_str()) {
            return StatusCode::FORBIDDEN;
        }
        let text = match headers.get("x-android-use").and_then(|v|v.to_str().ok()) {
            Some("cancel") if body.is_empty() => None,
            Some("send") if !body.is_empty() => match String::from_utf8(body.to_vec()) {
                Ok(text) => Some(text),
                Err(_) => return StatusCode::BAD_REQUEST,
            },
            _ => return StatusCode::BAD_REQUEST,
        };
        match sender.lock().ok().and_then(|mut slot|slot.take()) {
            Some(tx) if tx.is_closed() => StatusCode::GONE,
            Some(tx) => { let _ = tx.send(text); StatusCode::NO_CONTENT }
            None => StatusCode::GONE,
        }
    })).layer(DefaultBodyLimit::max(65536))
}

pub(super) async fn get(serial: &str) -> Result<Value, Value> {
    let failure = |code: &str| json!({"ok":false,"error":code,"message":"No text received. Use an authorized ADB connection and approve the transfer on the phone."});
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|_| failure("clipboard_listener"))?;
    let host = listener
        .local_addr()
        .map_err(|_| failure("clipboard_listener"))?
        .port();
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|_| failure("clipboard_listener"))?;
    let route = format!("/share/{:032x}", u128::from_le_bytes(random));
    let link = adb(
        serial,
        &["reverse", "--no-rebind", "tcp:0", &format!("tcp:{host}")],
        10,
    )
    .await?;
    let port = link
        .stdout
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|port| link.ok && *port > 0)
        .ok_or_else(|| failure("clipboard_reverse_unsupported"))?;
    let origin = format!("http://127.0.0.1:{port}");
    let url = format!("{origin}{route}");
    let (tx, rx) = oneshot::channel();
    let (stop, shutdown) = oneshot::channel();
    let app = page(&route, origin, tx);
    let mut service = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown.await;
            })
            .await
    });
    let transfer = async {
        let opened = adb(
            serial,
            &[
                "shell",
                "am",
                "start",
                "-a",
                "android.intent.action.VIEW",
                "-d",
                &url,
            ],
            10,
        )
        .await?;
        if !opened.ok || opened.stderr.contains("Error:") {
            return Err(failure("clipboard_page_failed"));
        }
        eprintln!("Paste and confirm on the phone within 90 seconds. Do not share secrets.");
        match rx.await {
            Ok(Some(text)) => Ok(json!({"ok":true,"text":text,"source":"confirmed_paste"})),
            _ => Err(failure("clipboard_cancelled")),
        }
    };
    let result = tokio::select! {
        r=transfer=>r,
        _=tokio::signal::ctrl_c()=>Err(failure("clipboard_cancelled")),
        _=tokio::time::sleep(std::time::Duration::from_secs(90))=>Err(failure("clipboard_timeout")),
    };
    let _ = stop.send(());
    if tokio::time::timeout(std::time::Duration::from_secs(1), &mut service)
        .await
        .is_err()
    {
        service.abort();
    }
    if !adb(serial, &["reverse", "--remove", &format!("tcp:{port}")], 5)
        .await
        .is_ok_and(|r| r.ok)
    {
        eprintln!("Could not confirm removal of the temporary ADB reverse mapping on tcp:{port}.");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn transport_requires_approval_and_delivers_once() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let url = format!("{origin}/test");
        let (tx, mut rx) = oneshot::channel();
        let app = page("/test", origin.clone(), tx);
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        assert_eq!(
            client
                .post(&url)
                .body("fixture")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        let send = || {
            client
                .post(&url)
                .header("origin", &origin)
                .header("x-android-use", "send")
        };
        assert_eq!(
            send()
                .body("a".repeat(65537))
                .send()
                .await
                .unwrap()
                .status(),
            413
        );
        assert!(rx.try_recv().is_err());
        assert_eq!(send().body("模拟文本").send().await.unwrap().status(), 204);
        assert_eq!(rx.await.unwrap().as_deref(), Some("模拟文本"));
        assert_eq!(send().body("second").send().await.unwrap().status(), 410);
        task.abort();
    }
}
