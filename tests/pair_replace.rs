use std::process::{Command, Output};
fn pair(root: &std::path::Path, host: &str, replace: bool) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_android-use"));
    cmd.env("HOME", root)
        .env("USERPROFILE", root)
        .args(["pair", "--host", host]);
    if replace {
        cmd.arg("--replace");
    }
    cmd.output().unwrap()
}
#[test]
fn replacement_is_explicit_and_preserves_a_valid_pair_on_error() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let old = pair(home, "127.0.0.1", false);
    assert!(old.status.success());
    let path = home.join(".android-use/pairing.json");
    let initial = std::fs::read(&path).unwrap();
    assert!(!pair(home, "127.0.0.2", false).status.success());
    assert!(!pair(home, "invalid", true).status.success());
    assert!(initial == std::fs::read(&path).unwrap());
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(home.join(".android-use/pairing.lock"))
        .unwrap();
    fs2::FileExt::try_lock_exclusive(&lock).unwrap();
    assert!(!pair(home, "127.0.0.2", true).status.success());
    drop(lock);
    let new = pair(home, "192.0.2.77", true);
    assert!(new.status.success());
    assert!(String::from_utf8_lossy(&new.stderr).contains("not assigned"));
    let one: serde_json::Value = serde_json::from_slice(&old.stdout).unwrap();
    let two: serde_json::Value = serde_json::from_slice(&new.stdout).unwrap();
    assert!(one["token"] != two["token"] && one["fingerprint"] != two["fingerprint"]);
    assert!(two["endpoint"] == "wss://192.0.2.77:44323/phone");
    for suffix in ["cert", "key"] {
        assert!(home
            .join(format!(
                ".android-use/phone-{}-{suffix}.pem",
                two["fingerprint"].as_str().unwrap()
            ))
            .is_file());
    }
}
