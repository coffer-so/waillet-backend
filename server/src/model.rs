use crate::{
    agent::sensitive,
    auth::History,
    upstream::{parse, read},
    Failure, Result, Services,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    io::{self, Read},
    time::Duration,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    provider: String,
    model: String,
    endpoint: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Wire {
    Ollama,
    Messages,
    OpenAi,
    Compatible,
}
#[derive(Clone)]
pub struct Profile {
    provider: String,
    pub wire: Wire,
    pub url: String,
    pub model: String,
    pub key: Option<String>,
}

// Credentials never enter the profile TOML. Resolve the active provider once
// at startup, and never fall back to another source on a file read error.
fn credential(name: &str, get: &impl Fn(&str) -> Option<String>) -> io::Result<Option<String>> {
    let direct = get(name).filter(|v| !v.is_empty());
    if !matches!(name, "OPENROUTER_API_KEY" | "VENICE_API_KEY") {
        return Ok(direct);
    }
    let raw = get(&format!("{name}_FILE")).filter(|v| !v.is_empty());
    let dotenv = (name == "OPENROUTER_API_KEY")
        .then(|| get("OPENROUTER_ENV_FILE"))
        .flatten()
        .filter(|v| !v.is_empty());
    let Some(path) = raw.as_ref().or(dotenv.as_ref()) else {
        return Ok(direct);
    };
    if direct.is_some() || (raw.is_some() && dotenv.is_some()) {
        return Err(io::Error::other("Conflicting provider credentials"));
    }
    const MAX: u64 = 16_384;
    let invalid = || io::Error::other("Invalid provider credential file");
    // Bound the read itself so mounted secrets and a one-shot FIFO both work.
    let mut key = String::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX + 1).read_to_string(&mut key))
        .map_err(|_| invalid())?;
    if key.len() as u64 > MAX {
        return Err(invalid());
    }
    // The local server file accepts just one literal assignment. Never source
    // it, expand variables or load unrelated settings into the environment.
    let value = if dotenv.is_some() {
        key.trim()
            .strip_prefix("OPENROUTER_API_KEY=")
            .filter(|s| {
                s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            })
            .ok_or_else(invalid)?
    } else {
        key.trim()
    };
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(invalid());
    }
    Ok(Some(value.to_owned()))
}

impl Profile {
    pub fn load(text: &str) -> io::Result<Self> {
        Self::from_env(text, |name| std::env::var(name).ok())
    }

    fn from_env(text: &str, get: impl Fn(&str) -> Option<String>) -> io::Result<Self> {
        let optional = |name: &str| get(name).filter(|value| !value.is_empty());
        let mut c = Self::parse_config(text)?;
        match (optional("WAILLET_PROVIDER"), optional("WAILLET_MODEL")) {
            (None, None) => {}
            (Some(provider), Some(model)) if provider != "compatible" => {
                // A custom gateway must be selected explicitly in TOML.
                c = Config {
                    provider,
                    model,
                    endpoint: None,
                };
            }
            _ => {
                return Err(io::Error::other(
                    "Set a built-in WAILLET_PROVIDER and WAILLET_MODEL together",
                ))
            }
        }
        let mut profile = Self::build(c, |name| credential(name, &get))?;
        if profile.wire == Wire::Ollama {
            if let Some(url) = get("WAILLET_OLLAMA_URL") {
                if !matches!(
                    url.as_str(),
                    "http://host.docker.internal:11434/api/chat"
                        | "http://127.0.0.1:11434/api/chat"
                ) {
                    return Err(io::Error::other("Invalid local Ollama endpoint"));
                }
                profile.url = url;
            }
        }
        Ok(profile)
    }

    fn parse_config(text: &str) -> io::Result<Config> {
        toml::from_str(text).map_err(|_| io::Error::other("Invalid CWallet agent config"))
    }

    #[cfg(test)]
    pub(super) fn configured(text: &str, secret: fn(&str) -> Option<String>) -> io::Result<Self> {
        Self::build(Self::parse_config(text)?, |name| Ok(secret(name)))
    }

    fn build(c: Config, secret: impl Fn(&str) -> io::Result<Option<String>>) -> io::Result<Self> {
        let (wire, url, env) = match c.provider.as_str() {
            "ollama" => (Wire::Ollama, "http://127.0.0.1:11434/api/chat", ""),
            "openai" => (
                Wire::OpenAi,
                "https://api.openai.com/v1/chat/completions",
                "OPENAI_API_KEY",
            ),
            "anthropic" => (
                Wire::Messages,
                "https://api.anthropic.com/v1/messages",
                "ANTHROPIC_API_KEY",
            ),
            "openrouter" => (
                Wire::Compatible,
                "https://openrouter.ai/api/v1/chat/completions",
                "OPENROUTER_API_KEY",
            ),
            "venice" => (
                Wire::Compatible,
                "https://api.venice.ai/api/v1/chat/completions",
                "VENICE_API_KEY",
            ),
            "xai" => (
                Wire::Compatible,
                "https://api.x.ai/v1/chat/completions",
                "XAI_API_KEY",
            ),
            "gemini" => (
                Wire::Compatible,
                "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
                "GEMINI_API_KEY",
            ),
            "compatible" => (
                Wire::Compatible,
                c.endpoint.as_deref().unwrap_or_default(),
                "CWALLET_PROVIDER_KEY",
            ),
            _ => return Err(io::Error::other("Unknown provider")),
        };
        if c.model.trim().is_empty()
            || (wire != Wire::Ollama
                && !reqwest::Url::parse(url).is_ok_and(|u| {
                    u.scheme() == "https"
                        && u.username().is_empty()
                        && u.password().is_none()
                        && u.query().is_none()
                }))
        {
            return Err(io::Error::other("Invalid model or provider URL"));
        }
        let key = if env.is_empty() {
            None
        } else {
            Some(
                secret(env)?
                    .filter(|k| !k.trim().is_empty())
                    .ok_or_else(|| io::Error::other(format!("Missing {env}")))?,
            )
        };
        Ok(Self {
            provider: c.provider,
            wire,
            url: url.into(),
            model: c.model,
            key,
        })
    }
}

impl Services {
    pub async fn complete(&self, history: &History, context: Value, guide: &str) -> Result<String> {
        let p = &self.profile;
        let mut messages = vec![];
        if p.wire != Wire::Messages {
            messages.push(json!({"role":"system","content":guide}));
        }
        for (q, a) in history {
            messages.push(json!({"role":"user","content":q}));
            messages.push(json!({"role":"assistant","content":a}));
        }
        messages.push(json!({"role":"user","content":context.to_string()}));
        let mut req = self.http.post(&p.url).timeout(Duration::from_secs(32));
        let mut body = json!({"model":p.model,"stream":false,"messages":messages});
        if p.wire == Wire::Ollama {
            body["think"] = json!(false);
            body["options"] = json!({"num_ctx":8192,"num_predict":360,"temperature":0.1});
        } else {
            let key = p.key.as_deref().ok_or(Failure::Unavailable)?;
            if p.wire == Wire::Messages {
                req = req
                    .header("x-api-key", key)
                    .header("anthropic-version", "2023-06-01");
                body["system"] = json!(guide);
            } else {
                req = req.bearer_auth(key);
            }
            if p.wire == Wire::OpenAi {
                body["store"] = json!(false);
                body["max_completion_tokens"] = json!(800);
            } else {
                body["max_tokens"] = json!(500);
            }
        }
        match p.provider.as_str() {
            "venice" => {
                body["store"] = json!(false);
                body["venice_parameters"] = json!({
                    "include_venice_system_prompt": false,
                    "disable_thinking": true,
                    "strip_thinking_response": true
                });
            }
            "openrouter"
                if matches!(
                    p.model.as_str(),
                    "deepseek/deepseek-v4-flash"
                        | "deepseek/deepseek-v4.1-flash"
                        | "deepseek/deepseek-v4.1-flash-1214"
                ) =>
            {
                body["reasoning"] = json!({"effort":"none"});
            }
            _ => {}
        }
        // Each live service gets a durable meter during database initialization.
        // Reserve the local context window, or conservatively allow one token
        // per serialized byte plus remote template overhead and output.
        let reservation = if let Some(meter) = &self.meter {
            let maximum = if p.wire == Wire::Ollama {
                8192 + 360
            } else {
                body.to_string().len() as u64 + 2048
            };
            Some(
                meter
                    .reserve(maximum)
                    .await
                    .inspect_err(|_| self.monitor.fault("budget"))?,
            )
        } else {
            None
        };
        let result = read(req.json(&body), 65536)
            .await
            .and_then(|raw| parse(&raw));
        if let Some(reservation) = reservation {
            reservation.finish(p.wire, result.as_ref().ok()).await?;
        }
        let v = result.inspect_err(|_| self.monitor.fault("model"))?;
        let answer = match p.wire {
            Wire::Ollama if v["done"] == true => &v["message"]["content"],
            Wire::Messages if v["content"][0]["type"] == "text" => &v["content"][0]["text"],
            Wire::OpenAi | Wire::Compatible => &v["choices"][0]["message"]["content"],
            _ => return Err(Failure::Provider),
        }
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(Failure::Provider)?;
        if sensitive(answer) || answer.contains("://") {
            return Err(Failure::Provider);
        }
        Ok(answer.chars().take(1800).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(text: &str, values: &[(&str, &str)]) -> io::Result<Profile> {
        Profile::from_env(text, |name| {
            values
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| (*v).to_owned())
        })
    }

    #[test]
    fn overrides_are_atomic_and_never_redirect_provider_credentials() {
        let local = "provider='ollama'\nmodel='local'";
        let paired = |provider, model| {
            profile(
                local,
                &[
                    ("WAILLET_PROVIDER", provider),
                    ("WAILLET_MODEL", model),
                    ("VENICE_API_KEY", "fixture"),
                    ("CWALLET_PROVIDER_KEY", "other"),
                ],
            )
        };
        assert_eq!(paired("", "").unwrap().model, "local");
        for (provider, model) in [
            ("", "x"),
            ("venice", ""),
            ("unknown", "x"),
            ("compatible", "x"),
            ("venice", " "),
        ] {
            assert!(paired(provider, model).is_err());
        }
        let custom =
            "provider='compatible'\nmodel='other'\nendpoint='https://untrusted.invalid/chat'";
        let venice = profile(
            custom,
            &[
                ("WAILLET_PROVIDER", "venice"),
                ("WAILLET_MODEL", "new"),
                ("VENICE_API_KEY", "fixture"),
                ("OPENROUTER_API_KEY_FILE", "/unreachable"),
                ("WAILLET_OLLAMA_URL", "https://untrusted.invalid/api/chat"),
            ],
        )
        .unwrap();
        assert_eq!(venice.url, "https://api.venice.ai/api/v1/chat/completions");
        assert_eq!(venice.model, "new");
        assert_eq!(venice.key.as_deref(), Some("fixture"));
        let openai = profile(
            "provider='openai'\nmodel='x'",
            &[("OPENAI_API_KEY", "fixture")],
        )
        .unwrap();
        assert_eq!(openai.url, "https://api.openai.com/v1/chat/completions");
        let file_only = profile(
            "provider='openai'\nmodel='x'",
            &[("OPENAI_API_KEY_FILE", "/unused")],
        );
        assert!(file_only.is_err());
    }

    #[test]
    fn selected_credential_file_is_read_once_and_errors_are_redacted() {
        let path = std::env::temp_dir().join(format!("waillet-fixture-{}", uuid::Uuid::new_v4()));
        let router = "provider='openrouter'\nmodel='x'";
        let filename = path.to_str().unwrap();
        let load = |direct| {
            profile(
                router,
                &[
                    ("OPENROUTER_API_KEY_FILE", filename),
                    ("OPENROUTER_API_KEY", direct),
                ],
            )
        };
        for direct in ["", "direct-canary"] {
            let e = load(direct).err().unwrap().to_string();
            assert!(!e.contains("canary"));
            assert!(!e.contains(filename));
        }
        for invalid in [
            b" \n".to_vec(),
            b"first\nsecond".to_vec(),
            vec![b'x'; 16_385],
            vec![0xff],
        ] {
            std::fs::write(&path, invalid).unwrap();
            assert!(load("").is_err());
        }
        std::fs::write(&path, "fixture-value\r\n").unwrap();
        let v = load("").unwrap();
        let venice = profile(
            "provider='venice'\nmodel='x'",
            &[("VENICE_API_KEY_FILE", filename)],
        )
        .unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(v.key, venice.key);
        assert_eq!(v.key.as_deref(), Some("fixture-value"));
        assert_eq!(v.url, "https://openrouter.ai/api/v1/chat/completions");
    }

    #[test]
    fn server_env_is_literal_exclusive_and_scoped_to_openrouter() {
        let path = std::env::temp_dir().join(format!("waillet-env-{}", uuid::Uuid::new_v4()));
        let file = ("OPENROUTER_ENV_FILE", path.to_str().unwrap());
        let router = "provider='openrouter'\nmodel='x'";
        for invalid in [
            "OPENROUTER_API_KEY=",
            "VENICE_API_KEY=canary",
            "canary",
            "OPENROUTER_API_KEY='canary'",
            "OPENROUTER_API_KEY=$(canary)",
            "OPENROUTER_API_KEY=canary\nOTHER=canary",
            "OPENROUTER_API_KEY=canary\nOPENROUTER_API_KEY=canary",
        ] {
            std::fs::write(&path, invalid).unwrap();
            let err = profile(router, &[file]).err().unwrap().to_string();
            assert_eq!(err, "Invalid provider credential file");
        }
        std::fs::write(&path, "OPENROUTER_API_KEY=fixture-1.a_b\r\n").unwrap();
        let p = profile(router, &[file]).unwrap();
        assert_eq!(p.key.as_deref(), Some("fixture-1.a_b"));
        for other in ["OPENROUTER_API_KEY_FILE", "OPENROUTER_API_KEY"] {
            assert!(profile(router, &[file, (other, "canary")]).is_err());
        }
        let venice = profile(
            "provider='venice'\nmodel='x'",
            &[file, ("VENICE_API_KEY", "venice")],
        )
        .unwrap();
        assert_eq!(venice.key.as_deref(), Some("venice"));
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn one_shot_pipe_supplies_a_key_at_startup() {
        let path = std::env::temp_dir().join(format!("waillet-pipe-{}", uuid::Uuid::new_v4()));
        assert!(std::process::Command::new("mkfifo")
            .args(["-m", "600"])
            .arg(&path)
            .status()
            .unwrap()
            .success());
        let target = path.clone();
        let producer =
            std::thread::spawn(move || std::fs::write(target, b"fixture-through-pipe\n").unwrap());
        let profile = profile(
            "provider='openrouter'\nmodel='x'",
            &[("OPENROUTER_API_KEY_FILE", path.to_str().unwrap())],
        )
        .unwrap();
        producer.join().unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(profile.key.as_deref(), Some("fixture-through-pipe"));
    }

    #[tokio::test]
    async fn hosted_request_options_are_scoped_to_the_selected_provider() {
        use axum::{http::HeaderMap, routing::post, Json, Router};
        let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
        let router=Router::new().route("/chat",post(move |headers:HeaderMap,Json(body):Json<Value>|async move{
            assert_eq!(headers["authorization"],"Bearer fixture");
            sender.send(body).await.unwrap();
            Json(json!({"choices":[{"message":{"content":"An answer."}}],"usage":{"prompt_tokens":12,"completion_tokens":3}}))
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/chat", listener.local_addr().unwrap());
        let runner = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        for (provider, model) in [
            ("openrouter", "deepseek/deepseek-v4-flash"),
            ("openrouter", "deepseek/deepseek-v4.1-flash"),
            ("openrouter", "deepseek/deepseek-v4.1-flash-1214"),
            ("openrouter", "another-model"),
            ("venice", "text-model"),
            ("compatible", "deepseek/deepseek-v4-flash"),
        ] {
            let text = format!(
                "provider='{provider}'\nmodel='{model}'\nendpoint='https://example.invalid/chat'"
            );
            let mut p = Profile::configured(&text, |_| Some("fixture".into())).unwrap();
            p.url = url.clone();
            let service = Services::production(p);
            let answer = service
                .complete(&History::new(), json!("text"), "guide")
                .await
                .unwrap();
            assert_eq!(answer, "An answer.");
            let payload = receiver.recv().await.unwrap();
            assert_eq!(payload["stream"], false);
            assert_eq!(payload["messages"][0]["content"], "guide");
            assert!(payload.get("tools").is_none());
            assert_eq!(
                payload.get("reasoning").is_some(),
                matches!((provider,model),("openrouter",m) if m.starts_with("deepseek/"))
            );
            if let Some(reasoning) = payload.get("reasoning") {
                assert_eq!(reasoning["effort"], "none");
            }
            if provider == "venice" {
                assert_eq!(payload["store"], false);
                assert_eq!(
                    payload["venice_parameters"],
                    json!({
                        "include_venice_system_prompt":false,
                        "disable_thinking":true,
                        "strip_thinking_response":true
                    })
                );
            } else {
                assert!(payload.get("venice_parameters").is_none());
            }
        }
        runner.abort();
    }

    #[test]
    fn refuse_empty_model_bad_url_or_empty_credential() {
        assert!(Profile::configured("provider='ollama'\nmodel=' '", |_| None).is_err());
        for url in [
            "https://:password@example.invalid",
            "https://example.invalid/path?query",
            "garbage",
        ] {
            let text = format!("provider='compatible'\nmodel='local'\nendpoint='{url}'");
            let error = Profile::load(&text).err().unwrap();
            assert_eq!(error.to_string(), "Invalid model or provider URL");
        }
        let missing = Profile::configured("provider='openai'\nmodel='test'", |_| Some("  ".into()))
            .err()
            .unwrap();
        assert_eq!(missing.to_string(), "Missing OPENAI_API_KEY");
    }

    #[tokio::test]
    async fn provider_failure_rejects_non_text_and_sensitive_output() {
        use axum::{routing::post, Json, Router};
        let router = Router::new()
            .route(
                "/tool",
                post(|| async { Json(json!({"content":[{"type":"tool_use","text":"ignored"}]})) }),
            )
            .route(
                "/sensitive",
                post(|| async { Json(json!({"content":[{"type":"text","text":"PRIVATE KEY"}]})) }),
            )
            .route(
                "/empty",
                post(|| async { Json(json!({"content":[{"type":"text","text":"  "}]})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let p = Profile::configured("provider='anthropic'\nmodel='test'", |_| {
            Some("fixture".into())
        })
        .unwrap();
        let mut service = Services::production(p);
        for endpoint in ["tool", "sensitive", "empty", "missing"] {
            service.profile.url = format!("{base}/{endpoint}");
            let result = service.complete(&History::new(), json!({}), "guide").await;
            assert!(matches!(result, Err(Failure::Provider)), "{endpoint}");
        }
        service.profile.key = None;
        assert!(matches!(
            service.complete(&History::new(), json!({}), "guide").await,
            Err(Failure::Unavailable)
        ));
        task.abort();
    }
}
