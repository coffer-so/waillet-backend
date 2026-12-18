//! Numeric counters and fixed event names are the entire operational interface.
//! This router is served on the container network only, never on the wallet port.
pub use crate::usage::Usage;
use crate::{
    model::Wire,
    upstream::{parse, read},
    App, Result,
};
use axum::{
    extract::{MatchedPath, Request, State},
    http::{header, StatusCode},
    middleware::Next,
    response::Response,
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Event {
    pub at: u64,
    pub kind: String,
    pub status: u16,
    pub ms: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub instance: Uuid,
    pub uptime_s: u64,
    pub db_ok: bool,
    pub db_started_us: u64,
    pub model_ok: Option<bool>,
    pub users: u64,
    pub chats: u64,
    pub usage: Usage,
    pub requests: u64,
    pub failures: u64,
    pub errors: u64,
    pub rejected: u64,
    pub inflight: u64,
    pub requests_60s: u64,
    pub errors_60s: u64,
    pub avg_ms: u64,
    pub pool_busy: u64,
    pub pool_max: u64,
    pub rss_mb: Option<u64>,
    pub cpu_pct: Option<f64>,
    pub last_error: Option<Event>,
    pub logs: Vec<Event>,
}

#[derive(Default)]
struct Bucket {
    second: u64,
    requests: u64,
    errors: u64,
    ms: u64,
}
#[derive(Default)]
struct Counters {
    requests: u64,
    failures: u64,
    errors: u64,
    rejected: u64,
    inflight: u64,
    recent: VecDeque<Bucket>,
    logs: VecDeque<Event>,
    last_error: Option<Event>,
    cpu: Option<(Instant, u64)>,
}

pub(crate) struct Monitor {
    instance: Uuid,
    start: Instant,
    counters: Mutex<Counters>,
}

impl Default for Monitor {
    fn default() -> Self {
        Self {
            instance: Uuid::new_v4(),
            start: Instant::now(),
            counters: Mutex::default(),
        }
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn log_line(event: &Event, request_id: Option<Uuid>) -> serde_json::Value {
    serde_json::json!({"event":event,"request_id":request_id,
        "level":if event.status>=500 {"critical"} else if event.status>=400 {"warn"} else {"info"}})
}

impl Monitor {
    fn record(&self, kind: &'static str, status: u16, ms: u64, id: Option<Uuid>) {
        let e = Event {
            at: now(),
            kind: kind.into(),
            status,
            ms,
        };
        {
            let mut c = self.counters.lock().unwrap();
            let second = self.start.elapsed().as_secs();
            if c.recent.back().is_none_or(|b| b.second != second) {
                c.recent.push_back(Bucket {
                    second,
                    ..Default::default()
                });
                if c.recent.len() > 60 {
                    c.recent.pop_front();
                }
            }
            if id.is_some() {
                c.requests += 1;
                c.failures += u64::from(status >= 500);
                c.rejected += u64::from(status == 429);
                let b = c.recent.back_mut().unwrap();
                b.requests += 1;
                b.ms += ms;
            }
            if status >= 500 {
                c.errors += 1;
                c.last_error = Some(e.clone());
                c.recent.back_mut().unwrap().errors += 1;
            }
            if c.logs.len() >= 12 {
                c.logs.pop_front();
            }
            c.logs.push_back(e.clone());
        }
        println!("{}", log_line(&e, id));
    }

    pub(crate) fn fault(&self, kind: &'static str) {
        self.record(kind, 503, 0, None)
    }

    fn snapshot(&self, (rss_mb, cpu): (Option<u64>, Option<u64>)) -> Snapshot {
        let mut c = self.counters.lock().unwrap();
        let uptime_s = self.start.elapsed().as_secs();
        let mut requests = 0;
        let mut ms = 0;
        let mut errors = 0;
        for b in c
            .recent
            .iter()
            .filter(|b| uptime_s.saturating_sub(b.second) < 60)
        {
            requests += b.requests;
            ms += b.ms;
            errors += b.errors;
        }
        Snapshot {
            instance: self.instance,
            uptime_s,
            requests: c.requests,
            failures: c.failures,
            errors: c.errors,
            rejected: c.rejected,
            inflight: c.inflight,
            requests_60s: requests,
            errors_60s: errors,
            avg_ms: ms.checked_div(requests).unwrap_or_default(),
            rss_mb,
            cpu_pct: cpu.and_then(|us| cpu_delta(&mut c.cpu, Instant::now(), us)),
            last_error: c.last_error.clone(),
            logs: c.logs.iter().cloned().collect(),
            ..Default::default()
        }
    }
}

fn cpu_delta(previous: &mut Option<(Instant, u64)>, at: Instant, micros: u64) -> Option<f64> {
    let (last, old) = previous.replace((at, micros))?;
    let elapsed = at.saturating_duration_since(last).as_secs_f64();
    (elapsed > 0.).then(|| micros.saturating_sub(old) as f64 / elapsed / 10000.)
}

fn stat(source: &str, key: &str) -> Option<u64> {
    source.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        if parts.next()? != key {
            return None;
        }
        parts.next()?.parse().ok()
    })
}

fn resources() -> (Option<u64>, Option<u64>) {
    let status = std::fs::read_to_string("/proc/self/status");
    let cpu = std::fs::read_to_string("/sys/fs/cgroup/cpu.stat");
    parse_resources(status.as_deref().ok(), cpu.as_deref().ok())
}

fn parse_resources(status: Option<&str>, cpu: Option<&str>) -> (Option<u64>, Option<u64>) {
    let rss = status.and_then(|v| stat(v, "VmRSS:"));
    let micros = cpu.and_then(|v| stat(v, "usage_usec"));
    (rss.map(|k| k / 1024), micros)
}

struct Inflight(Arc<Monitor>);
impl Drop for Inflight {
    fn drop(&mut self) {
        self.0.counters.lock().unwrap().inflight -= 1;
    }
}

pub(crate) async fn observe(State(m): State<Arc<Monitor>>, req: Request, next: Next) -> Response {
    let kind = match req
        .extensions()
        .get::<MatchedPath>()
        .map(MatchedPath::as_str)
    {
        Some("/v1/challenge") => "challenge",
        Some("/v1/login") => "login",
        Some("/v1/reset") => "reset",
        Some("/v1/chat") => "chat",
        Some("/v1/coffer/faq") => "faq",
        Some("/v1/wallet") => "wallet",
        Some("/health" | "/ready") => "database",
        _ => "unknown",
    };
    let id = Uuid::new_v4();
    let start = Instant::now();
    m.counters.lock().unwrap().inflight += 1;
    let _guard = Inflight(m.clone());
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert("x-request-id", id.to_string().parse().unwrap());
    if kind != "database" || !response.status().is_success() {
        m.record(
            kind,
            response.status().as_u16(),
            start.elapsed().as_millis() as u64,
            Some(id),
        );
    }
    response
}

pub(crate) async fn ready(State(s): State<App>) -> StatusCode {
    match tokio::time::timeout(
        Duration::from_secs(2),
        sqlx::query("SELECT 1").execute(&s.store.pool),
    )
    .await
    {
        Ok(Ok(_)) => StatusCode::NO_CONTENT,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn db_metrics(s: &App) -> Result<(u64, u64, u64, Usage)> {
    let (users, chats, started): (i64, i64, i64) = sqlx::query_as(
        "SELECT count(DISTINCT address),count(*),
            (extract(epoch from pg_postmaster_start_time())*1000000)::bigint
            FROM chats WHERE expires_at>now()",
    )
    .fetch_one(&s.store.pool)
    .await?;
    let usage = s
        .services
        .meter
        .as_ref()
        .ok_or(crate::Failure::Unavailable)?
        .snapshot()
        .await?;
    Ok((users as u64, chats as u64, started as u64, usage))
}

async fn model_ready(s: &App) -> Option<bool> {
    let p = &s.services.profile;
    if p.wire != Wire::Ollama {
        return None;
    }
    let Some(base) = p.url.strip_suffix("/api/chat") else {
        return Some(false);
    };
    let req = s
        .services
        .http
        .get(format!("{base}/api/tags"))
        .timeout(Duration::from_secs(2));
    Some(
        read(req, 262144)
            .await
            .and_then(|raw| parse(&raw))
            .is_ok_and(|v| {
                v["models"].as_array().is_some_and(|models| {
                    models
                        .iter()
                        .any(|m| m["name"] == p.model || m["name"] == format!("{}:latest", p.model))
                })
            }),
    )
}

async fn snapshot(
    State(s): State<App>,
) -> ([(header::HeaderName, &'static str); 1], Json<Snapshot>) {
    let pool = &s.store.pool;
    let mut v = s.services.monitor.snapshot(resources());
    v.pool_max = pool.options().get_max_connections().into();
    v.pool_busy = u64::from(pool.size()).saturating_sub(pool.num_idle() as u64);
    let (db, model) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(2), db_metrics(&s)),
        model_ready(&s)
    );
    v.model_ok = model;
    if let Ok(Ok((users, chats, started, usage))) = db {
        v.db_ok = true;
        v.db_started_us = started;
        v.users = users;
        v.chats = chats;
        v.usage = usage;
    }
    ([(header::CACHE_CONTROL, "no-store")], Json(v))
}

pub(crate) fn routes(s: App) -> Router {
    Router::new()
        .route("/snapshot", get(snapshot))
        .with_state(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_telemetry_and_linux_resource_units() {
        let m = Monitor::default();
        // Seed an old window to exercise eviction and stale event exclusion.
        {
            let mut c = m.counters.lock().unwrap();
            for second in 1..=60 {
                c.recent.push_back(Bucket {
                    second,
                    ..Default::default()
                });
            }
        }
        m.fault("sweep");
        assert_eq!(m.counters.lock().unwrap().recent.len(), 60);
        for _ in 0..15 {
            m.record("chat", 429, 10, Some(Uuid::new_v4()));
        }
        let v = m.snapshot((None, None));
        assert_eq!(v.logs.len(), 12);
        assert_eq!(v.rejected, 15);
        assert_eq!(v.requests_60s, 15);
        assert_eq!(v.avg_ms, 10);
        assert_eq!(v.errors, 1);
        assert_eq!(v.last_error.as_ref().unwrap().kind, "sweep");
        let entry = log_line(v.last_error.as_ref().unwrap(), None);
        assert_eq!(entry["level"], "critical");
        assert!(entry["request_id"].is_null());
        let rss = "VmSize: 123 kB\nVmRSS: 5120 kB";
        assert_eq!(stat(rss, "VmRSS:"), Some(5120));
        assert_eq!(stat(rss, "Vm"), None);
        assert_eq!(
            stat("usage_usec 503\nuser_usec 10", "usage_usec"),
            Some(503)
        );
        let t = Instant::now();
        let mut c = None;
        assert_eq!(cpu_delta(&mut c, t, 100), None);
        assert_eq!(cpu_delta(&mut c, t, 100), None);
        assert_eq!(
            cpu_delta(&mut c, t + Duration::from_secs(2), 500_100),
            Some(25.0)
        );
    }
    #[test]
    fn resources_survive_missing_files_reset_and_stale_activity() {
        let linux = parse_resources(Some("VmRSS: 5632 kB"), Some("usage_usec 250"));
        assert_eq!(linux, (Some(5), Some(250)));
        assert_eq!(parse_resources(None, None), (None, None));
        assert_eq!(
            parse_resources(Some("VmRSS: ? kB"), Some("usage_usec -1")),
            (None, None)
        );
        assert_eq!(
            parse_resources(Some("VmRSS: 1024 kB"), None),
            (Some(1), None)
        );
        let m = Monitor {
            start: Instant::now() - Duration::from_secs(90),
            ..Default::default()
        };
        m.counters.lock().unwrap().recent.push_back(Bucket {
            second: 20,
            requests: 12,
            errors: 4,
            ms: 600,
        });
        let first = m.snapshot(linux);
        assert!(first.cpu_pct.is_none());
        assert_eq!(first.rss_mb, Some(5));
        assert_eq!(
            (first.requests_60s, first.errors_60s, first.avg_ms),
            (0, 0, 0)
        );
        m.counters.lock().unwrap().cpu = Some((Instant::now() - Duration::from_secs(1), 250));
        assert_eq!(m.snapshot((None, Some(1))).cpu_pct, Some(0.0));
    }

    #[tokio::test]
    async fn discovery_requires_an_installed_model_and_a_bounded_response() {
        use crate::{model::Profile, Services};
        use axum::extract::Path;
        let models = Router::new().route(
            "/{fixture}/api/tags",
            get(|Path(fixture): Path<String>| async move {
                match fixture.as_str() {
                    "exact" => r#"{"models":[{"name":"test"}]}"#.into(),
                    "default" => r#"{"models":[{"name":"test:latest"}]}"#.into(),
                    "other" => r#"{"models":[{"name":"test:other"}]}"#.into(),
                    "invalid" => "{".into(),
                    "oversize" => " ".repeat(262145),
                    _ => "{}".into(),
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, models).await.unwrap() });
        let db = std::env::var("CWALLET_TEST_DATABASE_URL").unwrap();
        for fixture in [
            "exact", "default", "other", "invalid", "oversize", "missing",
        ] {
            let mut profile =
                Profile::configured("provider='ollama'\nmodel='test'", |_| None).unwrap();
            profile.url = format!("{base}/{fixture}/api/chat");
            let app = crate::connect(&db, Services::production(profile))
                .await
                .unwrap();
            assert_eq!(
                model_ready(&app).await,
                Some(matches!(fixture, "exact" | "default")),
                "{fixture}"
            );
            app.store.pool.close().await;
        }
        task.abort();
    }
}
