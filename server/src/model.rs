use crate::{
    agent::sensitive,
    auth::History,
    upstream::{parse, read},
    Failure, Result, Services,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{io, time::Duration};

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
    pub wire: Wire,
    pub url: String,
    pub model: String,
    pub key: Option<String>,
}

impl Profile {
    pub fn load(text: &str) -> io::Result<Self> {
        let mut profile = Self::configured(text, |name| std::env::var(name).ok())?;
        if profile.wire == Wire::Ollama {
            if let Ok(url) = std::env::var("WAILLET_OLLAMA_URL") {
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

    pub(super) fn configured(text: &str, secret: fn(&str) -> Option<String>) -> io::Result<Self> {
        let c: Config =
            toml::from_str(text).map_err(|_| io::Error::other("Invalid CWallet agent config"))?;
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
                secret(env)
                    .filter(|k| !k.trim().is_empty())
                    .ok_or_else(|| io::Error::other(format!("Missing {env}")))?,
            )
        };
        Ok(Self {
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
