//! Standalone, read-only operations bot. Only the internal snapshot is queried.
use cwallet_backend::monitor::{Event, Snapshot};
use reqwest::{redirect::Policy, Client, Response};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::time::{interval, sleep, MissedTickBehavior};
use uuid::Uuid;

const SNAPSHOT: &str = "http://api:9090/snapshot";
const HELP: &str = "Waillet operations\n/stats or /status · overview\n/tokens or /usage · token budget\n/chats · chats\n/users · users\n/load · service load\n/health · dependencies\n/logs · recent events (Unix time)";

struct Bot {
    client: Client,
    base: String,
    chat: i64,
}

#[derive(Debug, PartialEq)]
enum Failure {
    Retry(u64),
    Permanent,
}

impl Bot {
    fn new(token: &str, chat: &str) -> Option<Self> {
        let token = token.trim();
        let (id, key) = token.split_once(':')?;
        let chat = chat.trim().parse::<i64>().ok()?;
        if id.is_empty()
            || !id.bytes().all(|b| b.is_ascii_digit())
            || key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || chat <= 0
            || chat.unsigned_abs() >= 1 << 52
        {
            return None;
        }
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(28))
            .build()
            .ok()?;
        Some(Self {
            client,
            base: format!("https://api.telegram.org/bot{token}"),
            chat,
        })
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value, Failure> {
        // reqwest errors may contain the token-bearing URL. Never propagate them.
        let response = self
            .client
            .post(format!("{}/{method}", self.base))
            .json(&params)
            .send()
            .await
            .map_err(|_| Failure::Retry(5))?;
        let status = response.status();
        let body = bounded_json::<Value>(response).await.unwrap_or_default();
        let code = body["error_code"].as_u64().unwrap_or_default();
        if status.as_u16() == 429 || code == 429 {
            return Err(Failure::Retry(
                body["parameters"]["retry_after"]
                    .as_u64()
                    .unwrap_or(30)
                    .clamp(1, u32::MAX as u64),
            ));
        }
        // A deployment may briefly overlap two long polls from an old and a new process.
        if method == "getUpdates" && (status.as_u16() == 409 || code == 409) {
            return Err(Failure::Retry(30));
        }
        if status.is_server_error() || code >= 500 {
            return Err(Failure::Retry(5));
        }
        if !status.is_success() || body["ok"] == false {
            return Err(Failure::Permanent);
        }
        if body["ok"] != true || body["result"].is_null() {
            return Err(Failure::Retry(5));
        }
        Ok(body["result"].clone())
    }

    async fn username(&self) -> Result<String, Failure> {
        let user = self.call("getMe", json!({})).await?;
        user["username"]
            .as_str()
            .filter(|name| !name.is_empty() && user["is_bot"] == true)
            .map(str::to_owned)
            .ok_or(Failure::Retry(5))
    }

    async fn updates(&self, name: &str, offset: &mut i64, state: &Shared) -> Result<(), Failure> {
        let updates = self
            .call(
                "getUpdates",
                json!({
                    "offset": *offset, "limit": 10, "timeout": 20, "allowed_updates": ["message"]
                }),
            )
            .await?;
        for update in updates.as_array().ok_or(Failure::Retry(5))? {
            let Some(id) = update["update_id"]
                .as_i64()
                .filter(|id| *id >= *offset && *id < i64::MAX)
            else {
                continue;
            };
            // Advance past ignored updates too. Never retain received text.
            *offset = id + 1;
            if let Some(cmd) = command(update, self.chat, name) {
                let mut out = state.lock().unwrap();
                if out.replies.len() < 10 {
                    let reply = render(cmd, out.latest.as_ref());
                    out.replies.push_back(reply);
                }
            }
        }
        Ok(())
    }

    async fn send(&self, text: &str) -> Result<(), Failure> {
        let result = self.call("sendMessage", json!({
            "chat_id": self.chat, "text": text, "link_preview_options": {"is_disabled": true}
        })).await?;
        result["message_id"]
            .as_i64()
            .map(|_| ())
            .ok_or(Failure::Retry(5))
    }
}

async fn bounded_json<T: DeserializeOwned>(mut response: Response) -> Option<T> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > 1024 * 1024 {
            return None;
        }
        bytes.extend(chunk);
    }
    serde_json::from_slice(&bytes).ok()
}

async fn snapshot(client: &Client, url: &str) -> Option<Snapshot> {
    let response = client
        .get(url)
        .timeout(Duration::from_secs(4))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    bounded_json(response).await
}

fn command<'a>(update: &'a Value, chat: i64, name: &str) -> Option<&'a str> {
    let msg = &update["message"];
    if msg["chat"]["type"] != "private"
        || msg["chat"]["id"].as_i64() != Some(chat)
        || msg["from"]["id"].as_i64() != Some(chat)
        || msg["from"]["is_bot"] != false
    {
        return None;
    }
    let text = msg["text"].as_str()?;
    let cmd = match text.split_once('@') {
        Some((cmd, target)) if target.eq_ignore_ascii_case(name) => cmd,
        Some(_) => return None,
        None => text,
    };
    matches!(
        cmd,
        "/start"
            | "/help"
            | "/stats"
            | "/status"
            | "/tokens"
            | "/usage"
            | "/chats"
            | "/users"
            | "/load"
            | "/health"
            | "/logs"
    )
    .then_some(cmd)
}

fn event_line(e: &Event) -> String {
    // Allowlist at the egress boundary even if the snapshot schema later changes.
    let kind = match e.kind.as_str() {
        k @ ("challenge" | "login" | "wallet" | "chat" | "reset" | "sweep" | "panic" | "model"
        | "rpc" | "mcp" | "jupiter" | "kamino" | "vybe" | "budget" | "database"
        | "startup" | "cancelled") => k,
        _ => "unknown",
    };
    format!("{} · {kind} · status {} · {} ms", e.at, e.status, e.ms)
}

fn render(cmd: &str, latest: Option<&Snapshot>) -> String {
    if matches!(cmd, "/start" | "/help") {
        return HELP.into();
    }
    let Some(s) = latest else {
        return "Waillet API unavailable".into();
    };
    let count = |n: u64| {
        if s.db_ok {
            n.to_string()
        } else {
            "unknown".into()
        }
    };
    let health = format!(
        "API up {} s · PostgreSQL {} · model {}",
        s.uptime_s,
        if s.db_ok { "up" } else { "down" },
        match s.model_ok {
            Some(true) => "up",
            Some(false) => "down",
            None => "unmonitored",
        }
    );
    let u = &s.usage;
    let used = u.input.saturating_add(u.output);
    let budget = if s.db_ok && u.limit > 0 {
        let remaining = u.limit.saturating_sub(used).saturating_sub(u.reserved);
        format!(
            "Today UTC · local budget {used}/{} tokens · {} reserved · {remaining} remaining",
            u.limit, u.reserved
        )
    } else {
        "Today UTC · local budget unknown".into()
    };
    let budget = format!("{budget}\nProvider quota unavailable");
    let load = format!("Last 60 s · {} requests · {} errors\nIn flight {} · avg {} ms · pool {}/{}\nRSS {} · CPU {}",
        s.requests_60s, s.errors_60s, s.inflight, s.avg_ms, s.pool_busy, s.pool_max,
        s.rss_mb.map(|v| format!("{v} MB")).unwrap_or_else(|| "unknown".into()),
        s.cpu_pct.filter(|v| v.is_finite()).map(|v| format!("{v:.1}%")).unwrap_or_else(|| "unknown".into()));
    match cmd {
        "/health" => health,
        "/users" => format!("Users {}", count(s.users)),
        "/chats" => format!("Chats {}", count(s.chats)),
        "/load" => load,
        "/tokens" | "/usage" if s.db_ok => format!(
            "{budget}\nInput {} · output {} · {} calls · {} unmetered\nLifetime {} tokens",
            u.input, u.output, u.calls, u.unknown, u.lifetime
        ),
        "/tokens" | "/usage" => format!("{budget}\nPostgreSQL down"),
        "/logs" if s.logs.is_empty() => "No recent events".into(),
        "/logs" => s
            .logs
            .iter()
            .rev()
            .take(12)
            .map(event_line)
            .collect::<Vec<_>>()
            .join("\n"),
        _ => {
            let success = if s.requests == 0 {
                "n/a".into()
            } else {
                format!(
                    "{:.2}%",
                    s.requests.saturating_sub(s.failures) as f64 * 100.0 / s.requests as f64
                )
            };
            format!("{health}\nUsers {} · chats {}\n{budget}\n{} requests · non-5xx {success} · {} errors · {} rate limited\n{load}",
                count(s.users), count(s.chats), s.requests, s.errors, s.rejected)
        }
    }
}

#[derive(Default)]
struct Outbox {
    latest: Option<Snapshot>,
    previous: Option<(Uuid, u64)>,
    api_down: bool,
    db_down: bool,
    db_started_us: Option<u64>,
    model_down: bool,
    limited: bool,
    changes: Vec<&'static str>,
    errors: u64,
    last_error: Option<String>,
    last_alert: Option<Instant>,
    replies: VecDeque<String>,
}

type Shared = Arc<Mutex<Outbox>>;

impl Outbox {
    fn observe(&mut self, current: Option<Snapshot>) {
        self.latest = current;
        // Keep only the newest occurrence of each fixed transition, in chronological
        // order. A flapping dependency cannot evict an unrelated incident.
        let mut queue = |message| {
            self.changes.retain(|line| *line != message);
            self.changes.push(message);
        };
        let mut transition = |prior: &mut bool, down: bool, failure, recovery| {
            if *prior != down {
                *prior = down;
                queue(if down { failure } else { recovery });
            }
        };
        transition(
            &mut self.api_down,
            self.latest.is_none(),
            "CRITICAL API unavailable",
            "RECOVERED API",
        );
        if let Some(s) = &self.latest {
            transition(
                &mut self.db_down,
                !s.db_ok,
                "CRITICAL PostgreSQL unavailable",
                "RECOVERED PostgreSQL",
            );
            if let Some(ok) = s.model_ok {
                transition(
                    &mut self.model_down,
                    !ok,
                    "CRITICAL model unavailable",
                    "RECOVERED model",
                );
            }
            if s.db_ok && s.usage.limit > 0 {
                let used = s
                    .usage
                    .input
                    .saturating_add(s.usage.output)
                    .saturating_add(s.usage.reserved);
                transition(
                    &mut self.limited,
                    used >= s.usage.limit,
                    "CRITICAL daily token limit reached",
                    "RECOVERED token budget",
                );
            }
            if s.db_ok
                && s.db_started_us != 0
                && self
                    .db_started_us
                    .replace(s.db_started_us)
                    .is_some_and(|prior| prior != s.db_started_us)
            {
                queue("CRITICAL PostgreSQL restarted");
            }
            let previous = match self.previous {
                Some((id, _)) if id != s.instance => {
                    queue("CRITICAL API restarted");
                    0
                }
                Some((_, n)) => n,
                None => 0,
            };
            self.previous = Some((s.instance, s.errors));
            if s.errors > previous {
                self.errors = self.errors.saturating_add(s.errors - previous);
                self.last_error = s.last_error.as_ref().map(event_line);
            }
        }
    }

    fn alert(&mut self, now: Instant) -> Option<String> {
        // Send transitions immediately. Batch ongoing error storms into minute summaries.
        let cooling = self
            .last_alert
            .is_some_and(|t| now.duration_since(t) < Duration::from_secs(60));
        if self.changes.is_empty() && (self.errors == 0 || cooling) {
            return None;
        }
        let mut lines: Vec<String> = self.changes.drain(..).map(String::from).collect();
        if self.errors > 0 {
            self.last_alert = Some(now);
            lines.push(format!(
                "CRITICAL {} new errors",
                std::mem::take(&mut self.errors)
            ));
            lines.extend(self.last_error.take());
        }
        Some(lines.join("\n"))
    }

    fn next(&mut self, now: Instant) -> Option<(String, bool)> {
        self.alert(now)
            .map(|text| (text, true))
            .or_else(|| self.replies.pop_front().map(|text| (text, false)))
    }
}

async fn watch(client: &Client, url: &str, state: &Shared) {
    let started = Instant::now();
    let mut ticks = interval(Duration::from_secs(5));
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        let value = snapshot(client, url).await;
        let mut out = state.lock().unwrap();
        // Compose may still be starting PostgreSQL on a cold boot.
        if value.is_some() || out.previous.is_some() || started.elapsed() >= Duration::from_secs(15)
        {
            out.observe(value);
        }
    }
}

async fn poll(bot: &Bot, state: &Shared) {
    let mut name: Option<String> = None;
    let mut offset = 0;
    loop {
        let result = match &name {
            Some(username) => bot.updates(username, &mut offset, state).await,
            None => bot.username().await.map(|n| {
                println!("telegram_ready");
                name = Some(n);
            }),
        };
        match result {
            Ok(()) => {}
            Err(Failure::Retry(delay)) => {
                eprintln!("telegram_poll_failed");
                sleep(Duration::from_secs(delay)).await;
            }
            Err(Failure::Permanent) => {
                eprintln!("telegram_poll_rejected");
                return;
            }
        }
    }
}

// Keep incidents until delivered on transient failures. Replies expire after three attempts.
fn delivery_policy(result: Result<(), Failure>, alert: bool, attempt: u32) -> (bool, u64) {
    match result {
        Err(Failure::Retry(secs)) => {
            let delay = (5_u64 << attempt.min(6)).min(300);
            (alert || attempt < 2, delay.max(secs))
        }
        Ok(()) | Err(Failure::Permanent) => (false, 4),
    }
}

async fn deliver(bot: &Bot, state: &Shared) {
    loop {
        let next = state.lock().unwrap().next(Instant::now());
        let Some((text, alert)) = next else {
            sleep(Duration::from_secs(1)).await;
            continue;
        };
        let mut attempt = 0;
        loop {
            let result = bot.send(&text).await;
            match result {
                Ok(()) => println!("telegram_sent"),
                Err(Failure::Permanent) => eprintln!("telegram_send_rejected"),
                Err(Failure::Retry(_)) => eprintln!("telegram_send_failed"),
            }
            // Also observe the cooldown after the final attempt, before the next message.
            let (retry, delay) = delivery_policy(result, alert, attempt);
            sleep(Duration::from_secs(delay)).await;
            if !retry {
                break;
            }
            attempt = attempt.saturating_add(1);
        }
    }
}

#[tokio::main]
async fn main() {
    std::panic::set_hook(Box::new(|_| eprintln!("telegram_panic")));
    let token = fs::read_to_string("/run/secrets/telegram_token").unwrap_or_default();
    let chat = fs::read_to_string("/run/secrets/telegram_chat_id").unwrap_or_default();
    let Some(bot) = Bot::new(&token, &chat) else {
        eprintln!("telegram_configuration_invalid");
        std::process::exit(1);
    };
    let state = Shared::default();
    tokio::join!(
        watch(&bot.client, SNAPSHOT, &state),
        poll(&bot, &state),
        deliver(&bot, &state)
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        http::StatusCode,
        routing::{get, post},
        Json, Router,
    };
    use cwallet_backend::monitor::Usage;
    use tokio::{net::TcpListener, time::timeout};

    fn healthy() -> Snapshot {
        Snapshot {
            db_ok: true,
            model_ok: Some(true),
            users: 18,
            chats: 6,
            usage: Usage {
                input: 8,
                output: 2,
                limit: 50,
                lifetime: 55,
                ..Default::default()
            },
            requests: 40,
            failures: 1,
            rss_mb: Some(64),
            cpu_pct: Some(22.5),
            ..Default::default()
        }
    }

    fn update(text: &str) -> Value {
        json!({"update_id":5, "message":{
            "from":{"id":42, "is_bot":false}, "chat":{"id":42,"type":"private"}, "text":text
        }})
    }

    #[test]
    fn transient_alert_retries_are_retained_with_backoff_and_retry_after() {
        assert_eq!(
            delivery_policy(Err(Failure::Retry(1)), true, 6),
            (true, 300)
        );
        assert_eq!(
            delivery_policy(Err(Failure::Retry(600)), true, 99),
            (true, 600)
        );
        assert_eq!(
            delivery_policy(Err(Failure::Retry(5)), false, 1),
            (true, 10)
        );
        assert_eq!(
            delivery_policy(Err(Failure::Retry(60)), false, 2),
            (false, 60)
        );
        assert_eq!(
            delivery_policy(Err(Failure::Permanent), true, 0),
            (false, 4)
        );
        assert_eq!(delivery_policy(Ok(()), true, 0), (false, 4));
    }

    #[test]
    fn local_budget_subtracts_reservations_and_never_promises_provider_quota() {
        let mut s = healthy();
        s.usage.reserved = 31;
        for cmd in ["/stats", "/tokens", "/usage", "/status"] {
            let text = render(cmd, Some(&s));
            assert!(text.contains("local budget 10/50"));
            assert!(text.contains("9 remaining"));
            assert!(text.contains("Provider quota unavailable"));
        }
        s.usage.input = u64::MAX;
        assert!(render("/stats", Some(&s)).contains("0 remaining"));
    }

    #[test]
    fn credentials_are_private_and_path_safe() {
        for token in [
            "",
            "abc",
            ":abc",
            "x:secret",
            "10:",
            "12:secret/x",
            "12:a?x",
        ] {
            assert!(Bot::new(token, "42").is_none());
        }
        for chat in ["", "-42", "0", "4503599627370496", "name", "42.0", "42/"] {
            assert!(Bot::new("10:fake", chat).is_none());
        }
        assert_eq!(Bot::new("10:f_A-ke\n", "42\n").unwrap().chat, 42);
    }

    #[test]
    fn only_exact_private_commands_from_owner_are_recognized() {
        for cmd in [
            "/start", "/help", "/stats", "/status", "/tokens", "/usage", "/chats", "/users",
            "/load", "/health", "/logs",
        ] {
            assert_eq!(command(&update(cmd), 42, "SelfBot"), Some(cmd));
            assert_eq!(
                command(&update(&format!("{cmd}@selfbot")), 42, "SelfBot"),
                Some(cmd)
            );
        }
        for text in [
            "",
            "/help@OtherBot",
            "/stats hello",
            "/logs\n",
            "text",
            "/reset",
            "/send",
        ] {
            assert_eq!(command(&update(text), 42, "SelfBot"), None);
        }
        for (field, value) in [
            ("/message/from/id", json!(1)),
            ("/message/from/id", json!("42")),
            ("/message/from/is_bot", json!(true)),
            ("/message/from", Value::Null),
            ("/message/chat/type", json!("group")),
            ("/message/chat/id", json!(1)),
            ("/message/chat/id", json!("42")),
            ("/message/text", Value::Null),
        ] {
            let mut u = update("/logs");
            *u.pointer_mut(field).unwrap() = value;
            assert_eq!(command(&u, 42, "SelfBot"), None);
        }
        let edited = json!({"edited_message":update("/logs")["message"]});
        assert_eq!(command(&edited, 42, "SelfBot"), None);
    }

    #[test]
    fn reports_are_bounded_and_do_not_disclose_untrusted_text_or_stale_db_counts() {
        let mut s = healthy();
        assert_eq!(render("/start", None), HELP);
        assert_eq!(render("/help", None), HELP);
        assert!(render("/health", None).contains("unavailable"));
        assert_eq!(render("/users", Some(&s)), "Users 18");
        assert_eq!(render("/chats", Some(&s)), "Chats 6");
        assert!(render("/tokens", Some(&s)).contains("10/50"));
        assert!(render("/usage", Some(&s)).contains("Lifetime 55"));
        assert!(render("/stats", Some(&s)).contains("97.50%"));
        assert_eq!(render("/status", Some(&s)), render("/stats", Some(&s)));
        assert!(render("/load", Some(&s)).contains("RSS 64 MB · CPU 22.5%"));
        assert!(render("/health", Some(&s)).contains("model up"));
        assert_eq!(render("/logs", Some(&s)), "No recent events");
        s.logs = vec![
            Event {
                kind: "chat private-secret".repeat(200),
                ..Default::default()
            };
            100
        ];
        let logs = render("/logs", Some(&s));
        assert_eq!(logs.lines().count(), 12);
        assert!(!logs.contains("private-secret"));
        assert!(logs.len() < 4096);
        s.db_ok = false;
        for cmd in ["/chats", "/users", "/stats", "/usage"] {
            let body = render(cmd, Some(&s));
            assert!(body.contains("unknown"));
            assert!(
                !body.contains("Users 18") && !body.contains("Chats 6") && !body.contains("10/50")
            );
        }
    }

    #[test]
    fn fires_once_per_incident_and_recovers_without_healthy_startup_noise() {
        let now = Instant::now();
        let mut q = Outbox::default();
        let mut s = healthy();
        q.observe(Some(s.clone()));
        assert!(q.alert(now).is_none());
        q.observe(None);
        q.observe(None);
        assert_eq!(q.alert(now).unwrap(), "CRITICAL API unavailable");
        q.observe(None);
        assert!(q.alert(now).is_none());
        s.instance = Uuid::new_v4();
        s.db_ok = false;
        s.model_ok = Some(false);
        q.observe(Some(s.clone()));
        let changes = q.alert(now).unwrap();
        for text in [
            "RECOVERED API",
            "CRITICAL API restarted",
            "CRITICAL PostgreSQL",
            "CRITICAL model",
        ] {
            assert!(changes.contains(text));
        }
        s.model_ok = None;
        q.observe(Some(s.clone()));
        assert!(q.alert(now).is_none());
        s.db_ok = true;
        s.model_ok = Some(true);
        s.usage.reserved = 40;
        q.observe(Some(s.clone()));
        let changes = q.alert(now).unwrap();
        for text in [
            "RECOVERED PostgreSQL",
            "RECOVERED model",
            "CRITICAL daily token limit",
        ] {
            assert!(changes.contains(text));
        }
        s.usage.reserved = 0;
        q.observe(Some(s.clone()));
        assert_eq!(q.alert(now).unwrap(), "RECOVERED token budget");
        s.db_ok = false;
        q.observe(Some(s.clone()));
        for _ in 0..50 {
            q.observe(None);
            q.observe(Some(s.clone()));
        }
        assert_eq!(q.changes.len(), 3);
        let pending = q.alert(now).unwrap();
        assert_eq!(
            pending,
            "CRITICAL PostgreSQL unavailable\nCRITICAL API unavailable\nRECOVERED API"
        );
    }

    #[test]
    fn fast_database_restart_between_probes_and_unknown_model() {
        let mut out = Outbox::default();
        let mut s = healthy();
        s.requests = 0;
        s.db_started_us = 10;
        s.model_ok = None;
        assert!(render("/stats", Some(&s)).contains("n/a"));
        assert!(render("/health", Some(&s)).contains("unmonitored"));
        out.observe(Some(s.clone()));
        assert!(out.alert(Instant::now()).is_none());
        s.db_started_us = 20;
        out.observe(Some(s.clone()));
        assert_eq!(
            out.alert(Instant::now()).unwrap(),
            "CRITICAL PostgreSQL restarted"
        );
        s.model_ok = Some(false);
        assert!(render("/health", Some(&s)).contains("model down"));
    }

    #[test]
    fn error_delta_includes_first_snapshot_coalesces_and_resets_on_restart() {
        let now = Instant::now();
        let mut q = Outbox::default();
        let mut s = healthy();
        s.errors = 3;
        s.last_error = Some(Event {
            kind: "rpc".into(),
            status: 503,
            ..Default::default()
        });
        q.observe(Some(s.clone()));
        let first = q.alert(now).unwrap();
        assert!(first.contains("3 new errors") && first.contains("rpc") && first.contains("503"));
        q.observe(Some(s.clone()));
        assert!(q.alert(now).is_none());
        s.errors = 5;
        q.observe(Some(s.clone()));
        s.errors = 8;
        s.last_error.as_mut().unwrap().kind = "secret".into();
        q.observe(Some(s.clone()));
        q.replies.push_back("reply".into());
        assert_eq!(q.next(now).unwrap(), ("reply".into(), false));
        assert!(q.alert(now).is_none());
        let next = q.alert(now + Duration::from_secs(60)).unwrap();
        assert!(next.contains("5 new errors") && !next.contains("secret"));
        s.instance = Uuid::new_v4();
        s.errors = 2;
        q.observe(Some(s));
        let restarted = q.alert(now + Duration::from_secs(65)).unwrap();
        assert!(restarted.contains("restarted") && restarted.contains("2 new errors"));
    }

    async fn local_bot(router: Router) -> Bot {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut bot = Bot::new("10:fake", "42").unwrap();
        bot.base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        bot
    }

    #[tokio::test]
    async fn local_watcher_polls_and_delivers_only_allowed_messages() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let bot = local_bot(Router::new()
            .route("/snapshot", get(|| async {Json(healthy())}))
            .route("/getMe", post(|| async {Json(json!({"ok":true,"result":{"is_bot":true,"username":"OpsBot"}}))}))
            .route("/getUpdates", post(|Json(params): Json<Value>| async move {
                assert_eq!(params["allowed_updates"], json!(["message"]));
                if params["offset"] != 0 {
                    assert_eq!(params["offset"], 8);
                    std::future::pending::<()>().await;
                }
                let mut other = update("/logs");
                other["message"]["chat"]["id"] = json!(17);
                let mut valid = update("/users@OpsBot");
                valid["update_id"] = json!(6);
                Json(json!({"ok":true,"result":[{},other,valid,{"update_id":7,"edited_message":{}}]}))
            }))
            .route("/sendMessage", post(move |Json(params): Json<Value>| async move {
                tx.send(params).await.unwrap();
                Json(json!({"ok":true,"result":{"message_id":10}}))
            }))).await;
        let state = Shared::default();
        let url = format!("{}/snapshot", bot.base);
        let workers = async {
            let wait = async {
                while state.lock().unwrap().latest.is_none() {
                    tokio::task::yield_now().await;
                }
            };
            tokio::select! {
                _ = watch(&bot.client, &url, &state) => unreachable!(),
                _ = wait => {}
            }
            tokio::select! {
                _ = poll(&bot, &state) => unreachable!(),
                _ = deliver(&bot, &state) => unreachable!(),
                sent = rx.recv() => sent.unwrap()
            }
        };
        let sent = timeout(Duration::from_secs(3), workers).await.unwrap();
        assert_eq!(sent["chat_id"], 42);
        assert_eq!(sent["text"], "Users 18");
        assert!(sent.get("parse_mode").is_none());
        assert!(state.lock().unwrap().replies.is_empty());
    }

    #[tokio::test]
    async fn poll_retries_temporary_conflicts_and_stops_on_permanent_rejection() {
        let bot = local_bot(
            Router::new()
                .route("/getMe", post(|| async { StatusCode::UNAUTHORIZED }))
                .route("/getUpdates", post(|| async { StatusCode::CONFLICT })),
        )
        .await;
        let state = Shared::default();
        timeout(Duration::from_secs(2), poll(&bot, &state))
            .await
            .unwrap();
        let mut offset = 0;
        assert_eq!(
            bot.updates("OpsBot", &mut offset, &state).await,
            Err(Failure::Retry(30))
        );
        assert_eq!(offset, 0);
    }

    #[tokio::test]
    async fn local_delivery_queue_is_bounded_and_advances_past_ignored_updates() {
        let bot = local_bot(Router::new().route(
            "/getUpdates",
            post(|Json(params): Json<Value>| async move {
                let start = params["offset"].as_i64().unwrap();
                let updates: Vec<_> = (start..start + 10)
                    .map(|id| {
                        let mut u = update(if id % 2 == 0 { "/stats" } else { "/ignored" });
                        u["update_id"] = json!(id);
                        u
                    })
                    .collect();
                Json(json!({"ok":true,"result":updates}))
            }),
        ))
        .await;
        let state = Shared::default();
        let mut offset = 0;
        for _ in 0..5 {
            bot.updates("OpsBot", &mut offset, &state).await.unwrap();
        }
        assert_eq!(offset, 50);
        let mut out = state.lock().unwrap();
        assert_eq!(out.replies.len(), 10);
        out.observe(None);
        assert_eq!(
            out.next(Instant::now()),
            Some(("CRITICAL API unavailable".to_string(), true))
        );
        assert_eq!(out.replies.len(), 10);
    }

    #[tokio::test]
    async fn local_malformed_responses_redirects_and_rate_limits() {
        let responses = Arc::new(Mutex::new(VecDeque::from([
            (429, json!({"ok":false, "parameters":{"retry_after":73}})),
            (
                200,
                json!({"ok":false,"error_code":429, "parameters":{"retry_after":13}}),
            ),
            (503, json!({})),
            (200, json!({})),
            (403, json!({"description":"sensitive"})),
            (200, json!({"ok":false,"error_code":400})),
            (200, json!({"ok":true,"result":{}})),
            (200, json!({"ok":true,"result":{"message_id":1}})),
        ])));
        let bot = local_bot(
            Router::new()
                .route(
                    "/sendMessage",
                    post(move || async move {
                        let (code, body) = responses.lock().unwrap().pop_front().unwrap();
                        (StatusCode::from_u16(code).unwrap(), Json(body))
                    }),
                )
                .route(
                    "/getMe",
                    post(|| async { axum::response::Redirect::temporary("/sendMessage") }),
                )
                .route("/large", get(|| async { "x".repeat(1024 * 1024 + 1) }))
                .route("/bad", get(|| async { "invalid" })),
        )
        .await;
        assert_eq!(bot.username().await, Err(Failure::Permanent));
        for failure in [
            Failure::Retry(73),
            Failure::Retry(13),
            Failure::Retry(5),
            Failure::Retry(5),
            Failure::Permanent,
            Failure::Permanent,
            Failure::Retry(5),
        ] {
            assert_eq!(bot.send("test").await, Err(failure));
        }
        assert_eq!(bot.send("test").await, Ok(()));
        for path in ["large", "bad", "missing"] {
            assert!(snapshot(&bot.client, &format!("{}/{path}", bot.base))
                .await
                .is_none());
        }
    }
    #[tokio::test]
    async fn alert_survives_transport_failure_and_precedes_other_replies() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let bot = local_bot(
            Router::new()
                .route("/getMe", post(|| async { StatusCode::TOO_MANY_REQUESTS }))
                .route(
                    "/sendMessage",
                    post(move |Json(v): Json<Value>| async move {
                        let n = attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        tx.send((Instant::now(), v["text"].as_str().unwrap().to_string()))
                            .await
                            .unwrap();
                        match n {
                            0 => (StatusCode::SERVICE_UNAVAILABLE, Json(json!({}))),
                            1 => (
                                StatusCode::OK,
                                Json(json!({"ok":true,"result":{"message_id":1}})),
                            ),
                            _ => (StatusCode::FORBIDDEN, Json(json!({"ok":false}))),
                        }
                    }),
                ),
        )
        .await;
        let shared = Shared::default();
        {
            let mut s = shared.lock().unwrap();
            s.replies.push_back("queued".into());
            s.observe(None);
        }
        let receive = async {
            let (a, first) = rx.recv().await.unwrap();
            let (b, second) = rx.recv().await.unwrap();
            let (c, last) = rx.recv().await.unwrap();
            assert!(first.contains("CRITICAL"));
            assert_eq!(first, second);
            assert_eq!(last, "queued");
            assert!(b.duration_since(a) >= Duration::from_secs(5));
            assert!(c.duration_since(b) >= Duration::from_secs(4));
            sleep(Duration::from_millis(50)).await;
        };
        timeout(Duration::from_secs(15), async {
            tokio::select! {
                _=deliver(&bot,&shared)=>panic!("delivery ended"),
                _=poll(&bot,&shared)=>panic!("poll ended"),
                _=receive=>{}
            }
        })
        .await
        .unwrap();
    }
}
