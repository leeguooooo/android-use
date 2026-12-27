use std::process::Command;

#[test]
fn public_download_cannot_read_or_rotate_a_pairing() {
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_android-use"))
            .env("HOME", home.path())
            .arg("pair")
            .args(args)
            .output()
            .unwrap()
    };
    let first = run(&["--download-qr"]);
    assert!(first.status.success(), "{:?}", first.stderr);
    assert!(home.path().read_dir().unwrap().next().is_none());
    let text = String::from_utf8(first.stdout.clone()).unwrap();
    assert_eq!(
        text.lines().nth(1),
        Some(android_use::accessibility::APK_URL)
    );
    assert_eq!(text.lines().skip(2).count(), 23);
    assert!(text.lines().skip(2).all(|l| l.chars().count() == 45));
    let dir = home.path().join(".android-use");
    std::fs::create_dir(&dir).unwrap();
    let file = dir.join("pairing.json");
    std::fs::write(&file, "private sentinel").unwrap();
    assert_eq!(run(&["--download-qr"]).stdout, first.stdout);
    for args in [
        &[][..],
        &["--download-qr", "--host", "127.0.0.1"],
        &["--download-qr", "--phone-port", "1234"],
        &["--download-qr", "--replace"],
    ] {
        assert_eq!(run(args).status.code(), Some(2));
    }
    assert_eq!(std::fs::read_to_string(file).unwrap(), "private sentinel");
}
