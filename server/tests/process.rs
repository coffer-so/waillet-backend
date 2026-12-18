//! Start only the child under test, with a disposable database and ephemeral ports.
#![cfg(unix)]
use std::{
    net::TcpListener,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn api() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cwallet-backend"));
    cmd.env_clear();
    if let Some(path) = std::env::var_os("LLVM_PROFILE_FILE") {
        cmd.env("LLVM_PROFILE_FILE", path);
    }
    cmd
}

#[test]
fn rejects_bad_configuration_without_printing_values() {
    for mode in 0..3 {
        let mut cmd = api();
        match mode {
            0 => {}
            1 => {
                cmd.env("DATABASE_URL", "secret-canary");
            }
            _ => {
                cmd.env("DATABASE_URL", "unused")
                    .env("WAILLET_OLLAMA_URL", "https://secret-canary");
            }
        }
        let output = cmd.output().unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let err = String::from_utf8(output.stderr).unwrap();
        assert!(err.contains("service_failed") && !err.contains("secret-canary"));
    }
    assert!(!api()
        .env("WAILLET_BIND", "invalid")
        .arg("--health")
        .status()
        .unwrap()
        .success());
}

#[test]
fn readiness_and_graceful_shutdown() {
    let url = std::env::var("CWALLET_TEST_DATABASE_URL").unwrap();
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap().to_string();
    let probe = || {
        api()
            .env("WAILLET_BIND", &address)
            .arg("--health")
            .status()
            .unwrap()
            .success()
    };
    drop(socket);
    let mut server = api()
        .env("DATABASE_URL", url)
        .env("WAILLET_BIND", &address)
        .env("WAILLET_METRICS_BIND", "127.0.0.1:0")
        .env(
            "WAILLET_OLLAMA_URL",
            "http://host.docker.internal:11434/api/chat",
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while !probe() {
        if server.try_wait().unwrap().is_some() || Instant::now() > deadline {
            let _ = server.kill();
            let _ = server.wait();
            panic!("API did not become ready");
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(Command::new("kill")
        .args(["-TERM", &server.id().to_string()])
        .status()
        .unwrap()
        .success());
    let result = server.wait_with_output().unwrap();
    assert!(result.status.success());
    let logs = String::from_utf8(result.stdout).unwrap();
    assert!(logs.contains("startup") && logs.contains("shutdown"));
    assert!(!probe());
}
