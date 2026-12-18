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
        Self::configured(text, |name| std::env::var(name).ok())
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
        let v = parse(&read(req.json(&body), 65536).await?)?;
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
