//! The Telegram Bot API, spoken directly over HTTPS as the Kizzy watcher
//! does. Everything goes through one trait so tests answer from memory.

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

const API: &str = "https://api.telegram.org";
pub const LONG_POLL_S: u64 = 25;

#[derive(Clone, Debug, PartialEq)]
pub struct TgReply {
    pub ok: bool,
    pub result: Value,
    pub error: String,
}

impl TgReply {
    pub fn ok(result: Value) -> Self {
        TgReply { ok: true, result, error: String::new() }
    }

    pub fn failed(error: impl Into<String>) -> Self {
        TgReply { ok: false, result: Value::Null, error: error.into() }
    }
}

/// One Bot API call; tests answer from memory.
#[async_trait]
pub trait TelegramCall: Send + Sync {
    async fn call(&self, method: &str, payload: Value, long_poll: bool) -> TgReply;

    /// A call that carries a file (`sendPhoto`, `editMessageMedia`): `fields`
    /// as form fields, the bytes as `file_field`. A transport without uploads
    /// refuses, and the caller shows text instead.
    async fn upload(&self, method: &str, fields: Value, file_field: &str, bytes: Vec<u8>) -> TgReply {
        let _ = (method, fields, file_field, bytes);
        TgReply::failed("uploads are not supported here")
    }
}

/// The real Bot API, with flood-wait retries and dry runs.
pub struct TelegramHttp {
    token: String,
    dry_run: bool,
    client: reqwest::Client,
    fake_id: AtomicI64,
}

impl TelegramHttp {
    pub fn new(token: &str, dry_run: bool) -> Result<Self, String> {
        let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(15)).pool_max_idle_per_host(4).build().map_err(|e| e.to_string())?;
        Ok(TelegramHttp { token: token.to_string(), dry_run, client, fake_id: AtomicI64::new(0) })
    }

    /// The token is in every URL; it must never reach a log line or a chat.
    fn redact(&self, text: String) -> String {
        if self.token.is_empty() { text } else { text.replace(&self.token, "<token>") }
    }

    async fn post_once(&self, method: &str, payload: &Value, timeout: Duration) -> Result<Value, String> {
        let url = format!("{API}/bot{}/{method}", self.token);
        let response = self.client.post(url).json(payload).timeout(timeout).send().await.map_err(|e| e.to_string())?;
        response.json::<Value>().await.map_err(|e| e.to_string())
    }
}

#[async_trait]
impl TelegramCall for TelegramHttp {
    async fn call(&self, method: &str, payload: Value, long_poll: bool) -> TgReply {
        if self.dry_run {
            let text = payload.get("text").and_then(Value::as_str).unwrap_or("");
            return match method {
                "sendMessage" => {
                    let id = self.fake_id.fetch_add(1, Ordering::Relaxed) + 1;
                    log::info!("[dry-run] send #{id} to {}:\n{text}", payload.get("chat_id").cloned().unwrap_or(Value::Null));
                    TgReply::ok(json!({ "message_id": id }))
                }
                "editMessageText" => {
                    log::info!("[dry-run] edit #{}:\n{text}", payload.get("message_id").cloned().unwrap_or(Value::Null));
                    TgReply::ok(json!({}))
                }
                "getUpdates" => {
                    // Nobody is on the other end of a dry run.
                    tokio::time::sleep(Duration::from_secs(LONG_POLL_S)).await;
                    TgReply::ok(json!([]))
                }
                _ => TgReply::ok(json!({})),
            };
        }

        let timeout = Duration::from_secs(if long_poll { LONG_POLL_S + 15 } else { 15 });
        for attempt in 0..3u64 {
            let root = match self.post_once(method, &payload, timeout).await {
                Ok(root) => root,
                Err(error) => {
                    if attempt == 2 {
                        return TgReply::failed(self.redact(error));
                    }
                    tokio::time::sleep(Duration::from_secs(1 + attempt)).await;
                    continue;
                }
            };
            if root.get("ok").and_then(Value::as_bool) == Some(true) {
                return TgReply::ok(root.get("result").cloned().unwrap_or(Value::Null));
            }
            let description: String = root.get("description").and_then(Value::as_str).unwrap_or("").chars().take(200).collect();
            let retry_after = root.get("parameters").and_then(|p| p.get("retry_after")).and_then(Value::as_f64);
            if root.get("error_code").and_then(Value::as_i64) == Some(429)
                && attempt < 2
                && let Some(wait) = retry_after.filter(|w| *w > 0.0)
            {
                log::warn!("telegram flood limit on {method}; waiting {wait}s");
                tokio::time::sleep(Duration::from_secs_f64(wait + 0.5)).await;
                continue;
            }
            if !description.contains("message is not modified") {
                log::warn!("telegram {method} refused: {description}");
            }
            return TgReply::failed(description);
        }
        TgReply::failed("no attempt was made")
    }

    async fn upload(&self, method: &str, fields: Value, file_field: &str, bytes: Vec<u8>) -> TgReply {
        if self.dry_run {
            let id = self.fake_id.fetch_add(1, Ordering::Relaxed) + 1;
            log::info!("[dry-run] {method} #{id} with a {}-byte picture", bytes.len());
            return TgReply::ok(json!({ "message_id": id }));
        }
        let url = format!("{API}/bot{}/{method}", self.token);
        for attempt in 0..3u64 {
            let mut form = reqwest::multipart::Form::new();
            for (name, value) in fields.as_object().into_iter().flatten() {
                let text = match value {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                form = form.text(name.clone(), text);
            }
            let part = match reqwest::multipart::Part::bytes(bytes.clone()).file_name("card.png").mime_str("image/png") {
                Ok(part) => part,
                Err(error) => return TgReply::failed(error.to_string()),
            };
            form = form.part(file_field.to_string(), part);
            let sent = self.client.post(&url).multipart(form).timeout(Duration::from_secs(30)).send().await;
            let root = match sent {
                Ok(response) => response.json::<Value>().await.map_err(|e| e.to_string()),
                Err(error) => Err(error.to_string()),
            };
            let root = match root {
                Ok(root) => root,
                Err(error) => {
                    if attempt == 2 {
                        return TgReply::failed(self.redact(error));
                    }
                    tokio::time::sleep(Duration::from_secs(1 + attempt)).await;
                    continue;
                }
            };
            if root.get("ok").and_then(Value::as_bool) == Some(true) {
                return TgReply::ok(root.get("result").cloned().unwrap_or(Value::Null));
            }
            let description: String = root.get("description").and_then(Value::as_str).unwrap_or("").chars().take(200).collect();
            let retry_after = root.get("parameters").and_then(|p| p.get("retry_after")).and_then(Value::as_f64);
            if root.get("error_code").and_then(Value::as_i64) == Some(429)
                && attempt < 2
                && let Some(wait) = retry_after.filter(|w| *w > 0.0)
            {
                log::warn!("telegram flood limit on {method}; waiting {wait}s");
                tokio::time::sleep(Duration::from_secs_f64(wait + 0.5)).await;
                continue;
            }
            if !description.contains("message is not modified") {
                log::warn!("telegram {method} refused: {description}");
            }
            return TgReply::failed(description);
        }
        TgReply::failed("no attempt was made")
    }
}

/// An inline button under a message. `style` colours it where the client
/// supports it ("success" green, "danger" red), as mntin does for confirm
/// and destructive actions; older clients show a plain button.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Button {
    /// Sends `data` back to the bot as a callback query.
    Callback {
        text: String,
        data: String,
        style: Option<&'static str>,
    },
    Url {
        text: String,
        url: String,
    },
}

impl Button {
    pub fn callback(text: impl Into<String>, data: impl Into<String>) -> Button {
        Button::Callback { text: text.into(), data: data.into(), style: None }
    }

    pub fn url(text: impl Into<String>, url: impl Into<String>) -> Button {
        Button::Url { text: text.into(), url: url.into() }
    }

    /// Green: the button that goes ahead.
    pub fn success(self) -> Button {
        self.styled("success")
    }

    /// Red: the button that removes, stops or closes.
    pub fn danger(self) -> Button {
        self.styled("danger")
    }

    fn styled(self, chosen: &'static str) -> Button {
        match self {
            Button::Callback { text, data, .. } => Button::Callback { text, data, style: Some(chosen) },
            other => other,
        }
    }

    fn json(&self) -> Value {
        match self {
            Button::Callback { text, data, style: None } => json!({ "text": text, "callback_data": data }),
            Button::Callback { text, data, style: Some(style) } => json!({ "text": text, "callback_data": data, "style": style }),
            Button::Url { text, url } => json!({ "text": text, "url": url }),
        }
    }
}

pub type Keyboard = Vec<Vec<Button>>;

fn markup(keyboard: &Keyboard) -> Value {
    json!({ "inline_keyboard": keyboard.iter().map(|row| row.iter().map(Button::json).collect::<Vec<_>>()).collect::<Vec<_>>() })
}

/// What one message needs: HTML text and, optionally, buttons.
/// `ephemeral` marks a short notice (a usage line, "Closing #3") that
/// removes itself, as mntin's disposable cards do.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Card {
    pub text: String,
    pub keyboard: Keyboard,
    pub ephemeral: bool,
}

impl Card {
    pub fn text(text: impl Into<String>) -> Card {
        Card { text: text.into(), keyboard: Vec::new(), ephemeral: false }
    }

    /// A notice that deletes itself after `EPHEMERAL_TTL_SECONDS`, or at the
    /// user's next button or message.
    pub fn disposable(text: impl Into<String>) -> Card {
        Card { text: text.into(), keyboard: Vec::new(), ephemeral: true }
    }

    /// The number of buttons, for Telegram's limit of 100 under one message.
    pub fn buttons(&self) -> usize {
        self.keyboard.iter().map(Vec::len).sum()
    }
}

/// Telegram refuses a message over 4096 characters. A longer card is cut
/// at a line end, where its HTML tags are closed, and says so. Inline tags
/// never span lines; a blockquote can, so one left open by the cut is closed.
pub fn fit(text: &str) -> String {
    const LIMIT: usize = 3_900;
    if text.chars().count() <= LIMIT {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    let mut quote_open = false;
    for line in text.lines() {
        let length = line.chars().count() + 1;
        if used + length > LIMIT {
            break;
        }
        if line.contains("<blockquote") {
            quote_open = true;
        }
        if line.contains("</blockquote>") {
            quote_open = false;
        }
        out.push_str(line);
        out.push('\n');
        used += length;
    }
    if quote_open {
        out.push_str("</blockquote>\n");
    }
    out.push_str("… (cut short: too long for one message)");
    out
}

/// The slash-command menu Telegram shows beside the text box. Set once at
/// startup: everyone gets the user list, admins get theirs in their own chat.
pub async fn set_command_menu(tg: &dyn TelegramCall, admins: &[i64]) {
    const USER: &[(&str, &str)] = &[
        ("start", "Home"),
        ("entities", "Tracked traders"),
        ("candidates", "Wallets waiting for a decision"),
        ("track", "Track a wallet: /track ADDRESS label"),
        ("wallet", "A wallet's case file: /wallet ADDRESS"),
        ("trail", "Grandfunder walk: /trail ADDRESS [days] [min SOL]"),
        ("map", "Holder map: /map MINT"),
        ("positions", "Open copies"),
        ("pnl", "Results"),
        ("paper", "Paper results by entity"),
        ("settings", "Copy settings"),
        ("wallets", "Your trading wallets"),
        ("health", "Stream and trader status"),
        ("budget", "RPC credits"),
        ("help", "Every command"),
    ];
    const ADMIN: &[(&str, &str)] = &[
        ("labels", "Service labels"),
        ("users", "Who has access"),
        ("code", "Make an invite code: /code uses"),
        ("weights", "Calibration table"),
        ("kill", "Stop all new copies"),
        ("unkill", "Restart copies"),
    ];
    let list = |items: &[(&str, &str)]| items.iter().map(|(command, description)| json!({ "command": command, "description": description })).collect::<Vec<_>>();
    tg.call("setMyCommands", json!({ "commands": list(USER) }), false).await;
    let mut both = list(USER);
    both.extend(list(ADMIN));
    for admin in admins {
        tg.call("setMyCommands", json!({ "commands": both, "scope": { "type": "chat", "chat_id": admin } }), false).await;
    }
}

fn message_payload(chat: i64, card: &Card) -> Value {
    let mut payload = json!({ "chat_id": chat, "text": fit(&card.text), "parse_mode": "HTML", "link_preview_options": { "is_disabled": true } });
    if !card.keyboard.is_empty() {
        payload["reply_markup"] = markup(&card.keyboard);
    }
    payload
}

/// Sends a card. Returns the new message's id.
pub async fn send(tg: &dyn TelegramCall, chat: i64, card: &Card) -> Option<i64> {
    let reply = tg.call("sendMessage", message_payload(chat, card), false).await;
    if !reply.ok {
        return None;
    }
    reply.result.get("message_id").and_then(Value::as_i64)
}

/// Replaces a message's text and buttons in place.
pub async fn edit(tg: &dyn TelegramCall, chat: i64, message_id: i64, card: &Card) -> bool {
    let mut payload = message_payload(chat, card);
    payload["message_id"] = json!(message_id);
    if card.keyboard.is_empty() {
        payload["reply_markup"] = json!({ "inline_keyboard": [] });
    }
    let reply = tg.call("editMessageText", payload, false).await;
    if reply.ok || reply.error.contains("message is not modified") {
        return true;
    }
    // A screen shown on the home picture is a caption, not text.
    reply.error.contains("no text in the message") && edit_caption(tg, chat, message_id, card).await
}

/// The characters Telegram counts against a limit: the text with its HTML
/// tags gone and each entity (`&amp;`) as one character.
pub fn visible_len(html: &str) -> usize {
    let mut count = 0;
    let mut in_tag = false;
    let mut in_entity = false;
    for c in html.chars() {
        if in_tag {
            in_tag = c != '>';
            continue;
        }
        if in_entity {
            if c == ';' {
                in_entity = false;
                continue;
            }
            if c.is_ascii_alphanumeric() || c == '#' {
                continue;
            }
            in_entity = false;
        }
        match c {
            '<' => in_tag = true,
            '&' => {
                in_entity = true;
                count += 1;
            }
            _ => count += 1,
        }
    }
    count
}

/// Puts a card on a picture message as its caption, keeping the picture:
/// moving between screens on the home picture does not replace the message.
/// `false` when the card is too long for a caption, or Telegram refused.
pub async fn edit_caption(tg: &dyn TelegramCall, chat: i64, message_id: i64, card: &Card) -> bool {
    if visible_len(&card.text) > CAPTION_LIMIT {
        return false;
    }
    let mut payload = json!({ "chat_id": chat, "message_id": message_id, "caption": card.text, "parse_mode": "HTML" });
    payload["reply_markup"] = markup(&card.keyboard);
    let reply = tg.call("editMessageCaption", payload, false).await;
    reply.ok || reply.error.contains("message is not modified")
}

/// A photo caption is cut by Telegram at 1024 characters; a longer card
/// goes as text.
pub const CAPTION_LIMIT: usize = 1_024;

fn photo_fields(card: &Card) -> Value {
    let mut fields = json!({ "caption": card.text, "parse_mode": "HTML" });
    if !card.keyboard.is_empty() {
        fields["reply_markup"] = markup(&card.keyboard);
    }
    fields
}

/// Sends a picture with the card as its caption. `None` when Telegram
/// refused it or the caption is too long: the caller sends the text.
pub async fn send_photo(tg: &dyn TelegramCall, chat: i64, png: Vec<u8>, card: &Card) -> Option<i64> {
    if visible_len(&card.text) > CAPTION_LIMIT {
        return None;
    }
    let mut fields = photo_fields(card);
    fields["chat_id"] = json!(chat);
    let reply = tg.upload("sendPhoto", fields, "photo", png).await;
    if !reply.ok {
        return None;
    }
    reply.result.get("message_id").and_then(Value::as_i64)
}

/// Replaces a picture message's picture, caption and buttons in place.
pub async fn edit_photo(tg: &dyn TelegramCall, chat: i64, message_id: i64, png: Vec<u8>, card: &Card) -> bool {
    if visible_len(&card.text) > CAPTION_LIMIT {
        return false;
    }
    let mut fields = json!({
        "chat_id": chat,
        "message_id": message_id,
        "media": json!({ "type": "photo", "media": "attach://card", "caption": card.text, "parse_mode": "HTML" }).to_string(),
    });
    fields["reply_markup"] = markup(&card.keyboard);
    let reply = tg.upload("editMessageMedia", fields, "card", png).await;
    reply.ok || reply.error.contains("message is not modified")
}

/// Removes a message: a home screen closed, or a typed answer to a prompt
/// once it is applied, so the chat keeps only the card.
pub async fn delete(tg: &dyn TelegramCall, chat: i64, message_id: i64) {
    tg.call("deleteMessage", json!({ "chat_id": chat, "message_id": message_id }), false).await;
}

/// Stops the spinner on a pressed button, with an optional toast.
pub async fn answer_callback(tg: &dyn TelegramCall, callback_id: &str, text: &str) {
    let mut payload = json!({ "callback_query_id": callback_id });
    if !text.is_empty() {
        payload["text"] = json!(text);
    }
    tg.call("answerCallbackQuery", payload, false).await;
}
