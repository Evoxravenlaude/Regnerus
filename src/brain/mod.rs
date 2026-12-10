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

/// The length a reply may have, in tokens, unless `BRAIN_MAX_TOKENS` says
/// otherwise. A reasoning model spends this on its reasoning before the
/// answer, so it is several times what an answer needs.
pub const MAX_TOKENS: u32 = 4_000;
/// A reply cut at the limit is asked for once more with twice the room, up to this.
const MAX_TOKENS_CEILING: u32 = 16_000;
/// Added to an answer the model could not finish.
pub const CUT_SHORT: &str = "\n… (cut short: the model ran out of room)";

/// Any provider that speaks the OpenAI chat-completions format.
pub struct OpenAiChat {
    url: String,
    key: String,
    model: String,
    client: reqwest::Client,
    max_tokens: u32,
}

impl OpenAiChat {
    /// `base_url` is the API root, such as `https://host/v1`.
    pub fn new(base_url: &str, key: &str, model: &str) -> Result<Self, String> {
        let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).timeout(Duration::from_secs(120)).build().map_err(|e| e.to_string())?;
        Ok(OpenAiChat { url: format!("{}/chat/completions", base_url.trim_end_matches('/')), key: key.to_string(), model: model.to_string(), client, max_tokens: MAX_TOKENS })
    }

    /// Sets the length a reply may have, reasoning included.
    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = max_tokens.max(1);
        self
    }

    async fn ask(&self, messages: &[Value], tools: &[Value], max_tokens: u32) -> Result<Value, String> {
        let mut body = json!({ "model": self.model, "messages": messages, "max_tokens": max_tokens, "temperature": 0.2 });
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
        answer.pointer("/choices/0").cloned().ok_or_else(|| "the model's answer had no message".to_string())
    }
}

#[async_trait]
impl ChatModel for OpenAiChat {
    async fn chat(&self, messages: &[Value], tools: &[Value]) -> Result<Value, String> {
        let cut = |choice: &Value| choice.get("finish_reason").and_then(Value::as_str) == Some("length");
        let mut choice = self.ask(messages, tools, self.max_tokens).await?;
        if cut(&choice) && self.max_tokens < MAX_TOKENS_CEILING {
            // The limit covers the model's reasoning too, and it ran out
            // before the answer did: once more, with twice the room.
            log::info!("the model's reply was cut at {} tokens: asking again with more room", self.max_tokens);
            choice = self.ask(messages, tools, (self.max_tokens * 2).min(MAX_TOKENS_CEILING)).await?;
        }
        let was_cut = cut(&choice);
        let Some(mut message) = choice.get_mut("message").map(Value::take) else { return Err("the model's answer had no message".to_string()) };
        // Still cut: an answer says so. A cut tool call is left to fail on its arguments.
        let calls = message.get("tool_calls").and_then(Value::as_array).is_some_and(|calls| !calls.is_empty());
        if was_cut
            && !calls
            && let Some(text) = message.get("content").and_then(Value::as_str)
        {
            message["content"] = json!(format!("{}{CUT_SHORT}", text.trim_end()));
        }
        Ok(message)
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
