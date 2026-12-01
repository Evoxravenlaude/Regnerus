//! The brain: a chat model that investigates with the trail engine's tools.
//!
//! Built on n8n's AI Agent shape. The chat model is swappable (any
//! provider speaking the OpenAI chat-completions format), memory is a short
//! window per user kept in the store, the tools are the same code the
//! scripts run, and the job queue is the execution plane. Scripts gather and
//! prove; the model chooses the next check and explains. It never links a
//! wallet: the scoring rules are the only way in.

pub mod agent;
pub mod tools;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::review::{Review, Reviewer, SYSTEM_PROMPT, parse_review};

/// One chat model. `chat` returns the assistant's message object: `content`
/// for an answer, `tool_calls` for a request to run tools.
#[async_trait]
pub trait ChatModel: Send + Sync {
    async fn chat(&self, messages: &[Value], tools: &[Value]) -> Result<Value, String>;
    fn model(&self) -> String;
}

/// Any provider that speaks the OpenAI chat-completions format.
pub struct OpenAiChat {
    url: String,
    key: String,
    model: String,
    client: reqwest::Client,
}

impl OpenAiChat {
    /// `base_url` is the API root, such as `https://host/v1`.
    pub fn new(base_url: &str, key: &str, model: &str) -> Result<Self, String> {
        let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).timeout(Duration::from_secs(120)).build().map_err(|e| e.to_string())?;
        Ok(OpenAiChat { url: format!("{}/chat/completions", base_url.trim_end_matches('/')), key: key.to_string(), model: model.to_string(), client })
    }
}

#[async_trait]
impl ChatModel for OpenAiChat {
    async fn chat(&self, messages: &[Value], tools: &[Value]) -> Result<Value, String> {
        let mut body = json!({ "model": self.model, "messages": messages, "max_tokens": 1200, "temperature": 0.2 });
        if !tools.is_empty() {
            body["tools"] = json!(tools);
        }
        let response = self.client.post(&self.url).bearer_auth(&self.key).json(&body).send().await.map_err(|e| format!("the model could not be reached: {}", e.without_url()))?;
        let status = response.status().as_u16();
        let answer: Value = response.json().await.map_err(|_| format!("the model sent an unreadable answer (http {status})"))?;
        if !(200..300).contains(&status) {
            let message = answer.pointer("/error/message").and_then(Value::as_str).unwrap_or("no message");
            return Err(format!("the model returned http {status}: {}", message.chars().take(200).collect::<String>()));
        }
        answer.pointer("/choices/0/message").cloned().ok_or_else(|| "the model's answer had no message".to_string())
    }

    fn model(&self) -> String {
        self.model.clone()
    }
}

/// The grey-band reviewer on the brain's model: the same prompt and the
/// same strict JSON answer as the Anthropic reviewer.
pub struct BrainReviewer(Arc<dyn ChatModel>);

impl BrainReviewer {
    pub fn new(model: Arc<dyn ChatModel>) -> Self {
        BrainReviewer(model)
    }
}

#[async_trait]
impl Reviewer for BrainReviewer {
    async fn review(&self, case_file: &Value) -> Result<Review, String> {
        let messages = [json!({ "role": "system", "content": SYSTEM_PROMPT }), json!({ "role": "user", "content": format!("Case file:\n{case_file}") })];
        let message = self.0.chat(&messages, &[]).await?;
        parse_review(message.get("content").and_then(Value::as_str).unwrap_or(""))
    }

    fn model(&self) -> String {
        self.0.model()
    }
}
