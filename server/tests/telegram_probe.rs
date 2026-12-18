//! The Compose probe runs as a separate process. Even a failed check must exit
//! immediately, without trying to authenticate, poll Telegram or log secrets.
#[test]
fn telegram_probe_without_a_running_watcher_is_silent_and_unhealthy() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_telegram"))
        .arg("--health")
        .env_remove("DATABASE_URL")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
}
