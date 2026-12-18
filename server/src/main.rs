#![forbid(unsafe_code)]

use std::{env, io, net::SocketAddr, process::ExitCode, time::Duration};
use tokio::net::TcpListener;

async fn ready(url: &str, client: reqwest::ClientBuilder) -> bool {
    let Ok(http) = client
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
    else {
        return false;
    };
    http.get(url)
        .send()
        .await
        .is_ok_and(|r| r.status() == reqwest::StatusCode::NO_CONTENT)
}

async fn shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _=term.recv()=>(),
            _=tokio::signal::ctrl_c()=>(),
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
    println!(r#"{{"level":"info","event":"shutdown"}}"#);
}

fn listener_address(configured: Option<String>, default_port: u16) -> String {
    configured.unwrap_or_else(|| format!("127.0.0.1:{default_port}"))
}

fn bind_address() -> io::Result<SocketAddr> {
    listener_address(env::var("WAILLET_BIND").ok(), 8787)
        .parse()
        .map_err(|_| io::Error::other("Invalid WAILLET_BIND"))
}

fn read_config() -> io::Result<String> {
    std::fs::read_to_string(env::var("CWALLET_CONFIG").unwrap_or_else(|_| "agent.toml".into()))
}

async fn run() -> io::Result<()> {
    let url = env::var("DATABASE_URL").map_err(|_| io::Error::other("DATABASE_URL required"))?;
    // Compose orders the initial start. Docker may restore the API first after reboot.
    if url.ends_with("?host=/var/run/postgresql") {
        for _ in 0..40 {
            if std::path::Path::new("/var/run/postgresql/.s.PGSQL.5432").exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    let config = read_config()?;
    let (api, metrics) = cwallet_backend::routers(&url, &config).await?;
    let socket = TcpListener::bind(bind_address()?).await?;
    let private = TcpListener::bind(listener_address(
        env::var("WAILLET_METRICS_BIND").ok(),
        9090,
    ))
    .await?;
    println!(r#"{{"level":"info","event":"startup"}}"#);
    let serve = axum::serve(
        socket,
        api.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown());
    tokio::select! {
        result=serve=>result,
        result=axum::serve(private,metrics)=>result,
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    // Do not put panic payloads, database URLs, or provider responses into Docker logs.
    std::panic::set_hook(Box::new(|_| {
        eprintln!(r#"{{"level":"critical","event":"panic"}}"#);
        std::process::exit(1)
    }));
    let mode = env::args().nth(1);
    if mode.as_deref() == Some("--check-provider") {
        return match read_config().and_then(|c| cwallet_backend::check_provider(&c)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => {
                eprintln!("Invalid provider configuration. Check the selected profile and credential file.");
                ExitCode::FAILURE
            }
        };
    }
    if mode.as_deref() == Some("--health") {
        let Ok(mut address) = bind_address() else {
            return ExitCode::FAILURE;
        };
        if address.ip().is_unspecified() {
            if address.is_ipv4() {
                address.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
            } else {
                address.set_ip(std::net::Ipv6Addr::LOCALHOST.into());
            }
        }
        return if ready(
            &format!("http://{address}/ready"),
            reqwest::Client::builder(),
        )
        .await
        {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    if run().await.is_err() {
        eprintln!(r#"{{"level":"critical","event":"service_failed"}}"#);
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_listeners_stay_on_loopback() {
        for port in [8787, 9090] {
            assert_eq!(listener_address(None, port), format!("127.0.0.1:{port}"));
            assert_eq!(listener_address(Some("[::1]:0".into()), port), "[::1]:0");
        }
    }

    #[tokio::test]
    async fn healthcheck_requires_no_content() {
        use axum::{http::StatusCode, routing::get, Router};
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", socket.local_addr().unwrap());
        let router = Router::new()
            .route("/ok", get(|| async { StatusCode::NO_CONTENT }))
            .route(
                "/redirect",
                get(|| async { axum::response::Redirect::temporary("/ok") }),
            );
        let runner = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
        let ok = format!("{base}/ok");
        assert!(ready(&ok, reqwest::Client::builder()).await);
        for path in ["missing", "redirect"] {
            assert!(!ready(&format!("{base}/{path}"), reqwest::Client::builder()).await);
        }
        assert!(!ready("malformed", reqwest::Client::builder()).await);
        let invalid_client = reqwest::Client::builder().user_agent("invalid\nheader");
        assert!(!ready(&ok, invalid_client).await);
        runner.abort();
    }
}
