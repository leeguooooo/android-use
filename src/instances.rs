//! Pin private daemon connections for one MCP session. The caller supplies only
//! an inventory key, never a URL, credentials or a path.
use crate::mcp::DaemonClient;
use futures_util::{stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Serialize, Deserialize)]
pub struct Connection {
    pub url: String,
    pub token: String,
}

fn valid(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub fn local_path(root: &Path, name: &str) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(
        valid(name) && !name.eq_ignore_ascii_case("default"),
        "Use a non-default instance name with 1–64 ASCII letters, digits, '-' or '_'"
    );
    Ok(root.join("instances").join(format!("{name}.json")))
}

pub fn read(path: &Path) -> anyhow::Result<Connection> {
    let meta = fs::symlink_metadata(path)?;
    anyhow::ensure!(
        meta.is_file() && meta.len() <= 16_384,
        "Invalid instance file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        anyhow::ensure!(
            meta.mode() & 0o077 == 0 && meta.uid() == unsafe { libc::geteuid() },
            "Expected an owner-only instance file"
        );
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

#[derive(Clone, Default)]
pub struct Inventory(BTreeMap<String, Option<DaemonClient>>);

impl Inventory {
    pub fn single(client: DaemonClient) -> Self {
        Self(BTreeMap::from([("default".into(), Some(client))]))
    }
    pub fn load(root: &Path, default: Option<DaemonClient>, owner: &str) -> anyhow::Result<Self> {
        let mut inventory = Self::default();
        if let Some(client) = default {
            inventory.0.insert("default".into(), Some(client));
        }
        let path = root.join("instances");
        if path.try_exists()? {
            anyhow::ensure!(
                fs::symlink_metadata(&path)?.is_dir(),
                "Expected an instances directory"
            );
            inventory.scan(&path, "", owner)?;
        }
        Ok(inventory)
    }

    fn scan(&mut self, dir: &Path, prefix: &str, owner: &str) -> anyhow::Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if prefix.is_empty() && valid(name) && entry.file_type()?.is_dir() {
                self.scan(&entry.path(), &format!("{name}/"), owner)?;
                continue;
            }
            let Some(name) = name.strip_suffix(".json") else {
                continue;
            };
            if !valid(name) || (prefix.is_empty() && name.eq_ignore_ascii_case("default")) {
                continue;
            }
            let client = read(&entry.path())
                .and_then(|c| DaemonClient::new(c.url, c.token, owner.to_owned()));
            self.0.insert(format!("{prefix}{name}"), client.ok());
        }
        Ok(())
    }

    pub fn select(&self, name: Option<&str>) -> Result<&DaemonClient, &'static str> {
        match self.0.get(name.unwrap_or("default")) {
            Some(Some(client)) => Ok(client),
            Some(None) => Err("invalid_instance_configuration"),
            None => Err("unknown_instance"),
        }
    }

    pub async fn list(&self) -> Value {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let probes = self.0.iter().map(|(name, client)| {
            let name = name.clone();
            let client = client.clone();
            async move {
                let status = match client {
                    None => json!({"error":"invalid_instance_configuration"}),
                    Some(client) => {
                        let now = tokio::time::Instant::now();
                        if now >= deadline {
                            json!({"error":"status_not_checked_budget"})
                        } else {
                            tokio::time::timeout_at(deadline.min(now + Duration::from_secs(2)), client.request("/agent/status", None))
                                .await.unwrap_or_else(|_| json!({"error":"status_timeout"}))
                        }
                    }
                };
                let available = status["available"] == true || status["ok"] == true;
                json!({"instance":name,"available":available,"drivable":available && status["drivable"] == true,
                    "owner":status["owner"],"human_handoff":status["human_handoff"],"released":status["released"],
                    "device":status["device"],"backend":status["backend"],"error":status["error"]})
            }
        }).collect::<Vec<_>>();
        let mut rows = stream::iter(probes)
            .buffer_unordered(4)
            .collect::<Vec<_>>()
            .await;
        rows.sort_by(|a, b| a["instance"].as_str().cmp(&b["instance"].as_str()));
        json!({"ok":true,"instances":rows,"selection":"per_call","scope":"configured_daemons","implicit_target":self.0.contains_key("default").then_some("default")})
    }

    pub async fn release_used(&self) {
        let tasks = self
            .0
            .values()
            .flatten()
            .filter(|client| client.used())
            .map(|client| client.request("/agent/release", Some(json!({}))));
        let _ = tokio::time::timeout(
            Duration::from_secs(3),
            stream::iter(tasks).buffer_unordered(4).collect::<Vec<_>>(),
        )
        .await;
    }
}
