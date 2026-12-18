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
    for mode in 0..4 {
        let mut cmd = api();
        match mode {
            0 => {}
            1 => {
                cmd.env("DATABASE_URL", "secret-canary");
            }
            2 => {
                cmd.env("DATABASE_URL", "unused")
                    .env("CWALLET_CONFIG", "missing-secret-canary.toml");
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
fn proxy_configuration_rejects_nonliteral_and_ambiguous_values() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    for value in [
        OsStr::new(""),
        OsStr::new("secret-canary.invalid"),
        OsStr::new("172.18.0.0/16"),
        OsStr::new("127.0.0.1,172.18.0.1"),
        OsStr::from_bytes(b"secret-canary\xff"),
    ] {
        let out = api()
            .env("WAILLET_TRUSTED_PROXY_IP", value)
            .arg("--check-provider")
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&out.stderr).contains("canary"));
    }
    for value in ["127.0.0.1", "172.18.0.1", "2001:db8::1"] {
        assert!(api()
            .env("WAILLET_TRUSTED_PROXY_IP", value)
            .arg("--check-provider")
            .status()
            .unwrap()
            .success());
    }
}

#[test]
fn readiness_and_graceful_shutdown() {
    let mut service = api();
    service.env(
        "WAILLET_OLLAMA_URL",
        "http://host.docker.internal:11434/api/chat",
    );
    service.env("WAILLET_TRUSTED_PROXY_IP", "127.0.0.1");
    verify_lifecycle(service, "-TERM");
}

#[test]
fn cloud_config_requires_key_and_ignores_local_model_override() {
    let config = std::env::temp_dir().join(format!("waillet-{}.toml", uuid::Uuid::new_v4()));
    std::fs::write(
        &config,
        "provider='compatible'\nmodel='test'\nendpoint='https://127.0.0.1:1/v1/chat/completions'",
    )
    .unwrap();
    let mut service = api();
    service.env("CWALLET_CONFIG", &config).env(
        "DATABASE_URL",
        std::env::var("CWALLET_TEST_DATABASE_URL").unwrap(),
    );
    let missing = service.output().unwrap();
    assert!(!missing.status.success());
    assert_eq!(
        String::from_utf8(missing.stderr).unwrap().trim(),
        r#"{"level":"critical","event":"service_failed"}"#
    );
    service
        .env("CWALLET_PROVIDER_KEY", "test-fixture")
        .env("WAILLET_OLLAMA_URL", "invalid");
    verify_lifecycle(service, "-INT");
    std::fs::remove_file(config).unwrap();
}

#[test]
fn panic_hook_suppresses_non_unicode_argument() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    // std::env::args panics on non-UTF-8 input after the panic hook has been installed.
    let output = api()
        .arg(OsStr::from_bytes(b"redaction-canary\xff"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8(output.stderr).unwrap().trim(),
        r#"{"level":"critical","event":"panic"}"#
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_command_probes_wildcards_on_matching_loopback() {
    use axum::{http::StatusCode, routing::get, Router};
    for (loopback, wildcard) in [("127.0.0.1:0", "0.0.0.0"), ("[::1]:0", "[::]")] {
        let socket = tokio::net::TcpListener::bind(loopback).await.unwrap();
        let port = socket.local_addr().unwrap().port();
        let router = Router::new().route("/ready", get(|| async { StatusCode::NO_CONTENT }));
        let handle = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
        let status = api()
            .env("WAILLET_BIND", format!("{wildcard}:{port}"))
            .arg("--health")
            .status()
            .unwrap();
        handle.abort();
        assert!(status.success());
    }
}

fn verify_lifecycle(mut service: Command, signal: &str) {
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
    let mut server = service
        .env("DATABASE_URL", url)
        .env("WAILLET_BIND", &address)
        .env("WAILLET_METRICS_BIND", "127.0.0.1:0")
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
        .args([signal, &server.id().to_string()])
        .status()
        .unwrap()
        .success());
    let result = server.wait_with_output().unwrap();
    assert!(result.status.success());
    let logs = String::from_utf8(result.stdout).unwrap();
    assert!(logs.contains("startup") && logs.contains("shutdown"));
    assert!(!probe());
}

#[test]
fn cloud_preflight_runs_without_database_and_never_echoes_credentials() {
    let path = std::env::temp_dir().join(format!("waillet-{}", uuid::Uuid::new_v4()));
    let mut cmd = api();
    cmd.arg("--check-provider")
        .env("WAILLET_PROVIDER", "venice")
        .env("WAILLET_MODEL", "deepseek-v4-1-flash-1214")
        .env("VENICE_API_KEY_FILE", &path);
    for bad in ["", "invalid credential-canary"] {
        std::fs::write(&path, bad).unwrap();
        let out = cmd.output().unwrap();
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        assert_eq!(
            String::from_utf8(out.stderr).unwrap().trim(),
            "Invalid provider configuration. Check the selected profile and credential file."
        );
    }
    std::fs::write(&path, "credential-canary").unwrap();
    let out = cmd.output().unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(out.status.success());
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
}

#[test]
fn rpc_configuration_is_exclusive_and_errors_are_redacted() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let file = std::env::temp_dir().join(format!("rpc-canary-{}", uuid::Uuid::new_v4()));
    std::fs::write(&file, "https://shared.region.getblock.io/fixture-canary/\n").unwrap();
    let verify = |command: &mut Command, valid: bool| {
        let result = command.arg("--check-provider").output().unwrap();
        assert_eq!(result.status.success(), valid);
        assert!(result.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&result.stderr).contains("canary"));
        if valid {
            assert!(result.stderr.is_empty());
        }
    };
    let solana = "CWALLET_RPC_URL_FILE";
    let avalanche = "CWALLET_AVALANCHE_RPC_URL_FILE";
    let direct = "CWALLET_RPC_URL";
    verify(&mut api(), true);
    verify(api().env(direct, "http://127.0.0.1:8899"), true);
    verify(
        api().env(direct, "https://custom.invalid/rpc?key=fixture-canary"),
        true,
    );
    verify(api().env(solana, &file).env(avalanche, &file), true);
    verify(
        api()
            .env(direct, "https://custom.invalid")
            .env(solana, &file),
        false,
    );
    verify(api().env(direct, "").env(solana, &file), false);
    verify(
        api()
            .env("CWALLET_AVALANCHE_RPC_URL", "https://custom.invalid")
            .env(avalanche, &file),
        false,
    );
    for name in [solana, avalanche, direct] {
        verify(api().env(name, ""), false);
        verify(
            api().env(name, OsStr::from_bytes(b"fixture-canary\xff")),
            false,
        );
    }
    std::fs::write(
        &file,
        "https://shared.region.getblock.io/fixture-canary?extra",
    )
    .unwrap();
    for name in [solana, avalanche] {
        verify(api().env(name, &file), false);
    }
    std::fs::remove_file(&file).unwrap();
    verify(api().env(solana, &file), false);
}
