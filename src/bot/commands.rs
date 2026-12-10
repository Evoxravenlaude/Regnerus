//! What people can ask of the bot, in a private chat.
//!
//! Access is by admin id or invite code, as in Yeks. Entities and evidence
//! are one shared graph for the whole circle; follows and pauses belong to
//! each user.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::app::App;
use crate::app::Prompt;
use crate::bot::cards;
use crate::bot::investigate::{Tracked, wallet_list};
use crate::bot::png;
use crate::bot::telegram::{Card, answer_callback, delete, edit, edit_caption, edit_photo, send, send_photo};
use crate::bot::wallets::looks_like_secret;
use crate::model::*;
use crate::store::StoreResult;
use crate::util::{esc, is_solana_address, short};

const PRIVATE_NOTICE: &str = "🔒 This bot is private. Ask for an invite code, then send <code>/start CODE</code>.";

/// The entity id in `12` or `E#12`.
fn entity_id_of(text: &str) -> Option<EntityId> {
    let digits = text.trim().trim_start_matches(['E', 'e']).trim_start_matches('#');
    digits.parse::<EntityId>().ok().filter(|id| *id > 0)
}

/// A list's page from `/entities 2`: counted from 1 by people, from 0 here.
pub(crate) fn page_arg(args: &[&str]) -> usize {
    args.first().and_then(|a| a.parse::<usize>().ok()).unwrap_or(1).saturating_sub(1)
}

/// A ten-character code from the process's random hasher keys. Good enough
/// for an invite that an admin hands to a friend; not a secret key.
fn invite_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
    let mut out = String::new();
    while out.len() < 10 {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_usize(out.len());
        let mut bits = hasher.finish();
        for _ in 0..5 {
            out.push(ALPHABET[(bits % ALPHABET.len() as u64) as usize] as char);
            bits /= ALPHABET.len() as u64;
        }
    }
    out.truncate(10);
    out
}

fn problem(error: impl std::fmt::Display) -> Card {
    log::error!("command failed: {error}");
    Card::disposable("⚠️ Something went wrong on my side. It is in the log.")
}

impl App {
    /// One update from `getUpdates`.
    pub async fn on_update(self: &Arc<Self>, update: &Value) {
        if let Some(message) = update.get("message") {
            self.on_message(message).await;
        } else if let Some(callback) = update.get("callback_query") {
            self.on_callback(callback).await;
        }
    }

    /// The account for this sender, creating it for an admin or on a valid
    /// invite code. `None` means no access.
    async fn admit(&self, user: i64, name: &str, text: &str) -> StoreResult<Option<Account>> {
        let now = self.now();
        if self.settings.admin_ids.contains(&user) {
            return Ok(Some(self.store.upsert_account(user, name, true, now).await?));
        }
        if self.store.account(user).await?.is_some() {
            // Keeps the name current, and drops the admin flag of someone
            // who is no longer in ADMIN_IDS.
            return Ok(Some(self.store.upsert_account(user, name, false, now).await?));
        }
        let mut words = text.split_whitespace();
        let command = words.next().unwrap_or("");
        if command.split('@').next() == Some("/start")
            && let Some(code) = words.next()
            && self.store.redeem_invite(&code.to_ascii_uppercase()).await?
        {
            log::info!("{user} joined with an invite code");
            return Ok(Some(self.store.upsert_account(user, name, false, now).await?));
        }
        Ok(None)
    }

    async fn on_message(self: &Arc<Self>, message: &Value) {
        if message.get("chat").and_then(|c| c.get("type")).and_then(Value::as_str) != Some("private") {
            return; // groups come later; cards go to DMs
        }
        let Some(user) = message.get("from").and_then(|f| f.get("id")).and_then(Value::as_i64) else { return };
        let Some(chat) = message.get("chat").and_then(|c| c.get("id")).and_then(Value::as_i64) else { return };
        let Some(text) = message.get("text").and_then(Value::as_str).map(str::trim) else { return };
        let from = message.get("from");
        let name = from
            .and_then(|f| f.get("username").and_then(Value::as_str).map(|u| format!("@{u}")))
            .or_else(|| from.and_then(|f| f.get("first_name")).and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default();

        let account = match self.admit(user, &name, text).await {
            Ok(Some(account)) => account,
            Ok(None) => {
                send(self.tg.as_ref(), chat, &Card::text(PRIVATE_NOTICE)).await;
                return;
            }
            Err(error) => {
                send(self.tg.as_ref(), chat, &problem(error)).await;
                return;
            }
        };
        // Last time's short notices go as the next message comes, as in mntin.
        self.clear_ephemerals(account.id).await;
        // A pasted private key is deleted at once, and a Wallets step waiting
        // on text takes the message before anything else.
        if !text.starts_with('/') || looks_like_secret(text) {
            let typed = message.get("message_id").and_then(Value::as_i64);
            if self.wallet_input(&account, chat, typed, text).await {
                return;
            }
        }
        // A command always wins over a question the bot was waiting on.
        if text.starts_with('/') {
            self.prompts.lock().remove(&account.id);
            self.clear_flow(account.id);
        } else {
            let waiting = self.prompts.lock().get(&account.id).cloned();
            if let Some(prompt) = waiting {
                let ttl = self.settings.prompt_ttl_s as i64;
                if ttl > 0 && self.now() - prompt.asked_at > ttl {
                    // Too late to be an answer: it is read as an ordinary message.
                    self.prompts.lock().remove(&account.id);
                } else {
                    let message_id = message.get("message_id").and_then(Value::as_i64);
                    self.answer_prompt(&account, prompt, text, message_id).await;
                    return;
                }
            }
        }
        let card = self.run_command(&account, text).await;
        let command = text.split_whitespace().next().unwrap_or("").split('@').next().unwrap_or("").to_ascii_lowercase();
        let png = if matches!(command.as_str(), "/start" | "/menu") { self.home_png(&account).await } else { None };
        let shown = self.show(account.id, chat, None, false, &card, png).await;
        // A pasted wallet's scan redraws the card it just got.
        self.settle_anchor(account.id, chat, shown).await;
    }

    /// Sends a card. A disposable one is remembered, and deleted after
    /// `EPHEMERAL_TTL_SECONDS` or at the user's next button or message.
    async fn reply(self: &Arc<Self>, user: i64, chat: i64, card: &Card) -> Option<i64> {
        let sent = send(self.tg.as_ref(), chat, card).await;
        if card.ephemeral
            && let Some(message_id) = sent
        {
            self.ephemerals.lock().entry(user).or_default().push((chat, message_id));
            let ttl = self.settings.ephemeral_ttl_s;
            if ttl > 0 {
                let app = self.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(ttl)).await;
                    let still_there = {
                        let mut notes = app.ephemerals.lock();
                        let list = notes.entry(user).or_default();
                        let before = list.len();
                        list.retain(|note| *note != (chat, message_id));
                        list.len() != before
                    };
                    if still_there {
                        delete(app.tg.as_ref(), chat, message_id).await;
                    }
                });
            }
        }
        sent
    }

    /// Deletes the disposable notices still in this user's chat.
    async fn clear_ephemerals(&self, user: i64) {
        let notes = self.ephemerals.lock().remove(&user).unwrap_or_default();
        for (chat, message_id) in notes {
            delete(self.tg.as_ref(), chat, message_id).await;
        }
    }

    /// Puts a screen where it belongs, as mntin's `card_show` does. `over`
    /// is the message it replaces, if any; `over_photo` says that message is
    /// a picture. A picture replaces a picture in place; between a picture
    /// and text the old message is deleted and the new one sent, since
    /// Telegram cannot turn one into the other. When a picture cannot be
    /// sent, the text screen is shown. Returns the message the screen is on.
    async fn show(self: &Arc<Self>, user: i64, chat: i64, over: Option<i64>, over_photo: bool, card: &Card, png: Option<Vec<u8>>) -> Option<i64> {
        match (over, png) {
            (Some(message_id), Some(png)) if over_photo => {
                if edit_photo(self.tg.as_ref(), chat, message_id, png, card).await {
                    Some(message_id)
                } else {
                    delete(self.tg.as_ref(), chat, message_id).await;
                    self.reply(user, chat, card).await
                }
            }
            (Some(message_id), Some(png)) => match send_photo(self.tg.as_ref(), chat, png, card).await {
                Some(sent) => {
                    delete(self.tg.as_ref(), chat, message_id).await;
                    Some(sent)
                }
                None => edit(self.tg.as_ref(), chat, message_id, card).await.then_some(message_id),
            },
            // A text screen opened from the picture keeps the picture: only the
            // caption and buttons change. Too long for a caption, it goes as text.
            (Some(message_id), None) if over_photo => {
                if edit_caption(self.tg.as_ref(), chat, message_id, card).await {
                    Some(message_id)
                } else {
                    delete(self.tg.as_ref(), chat, message_id).await;
                    self.reply(user, chat, card).await
                }
            }
            (Some(message_id), None) => edit(self.tg.as_ref(), chat, message_id, card).await.then_some(message_id),
            (None, Some(png)) => match send_photo(self.tg.as_ref(), chat, png, card).await {
                Some(sent) => Some(sent),
                None => self.reply(user, chat, card).await,
            },
            (None, None) => self.reply(user, chat, card).await,
        }
    }

    /// The home screen's picture, drawn off the async threads; `None` with
    /// `CARDS=off` or when drawing fails (the text screen is shown).
    async fn home_png(&self, account: &Account) -> Option<Vec<u8>> {
        if !self.settings.cards {
            return None;
        }
        let live = self.trade_settings(account.id).await.live && self.settings.is_live();
        let mode = if live { PositionMode::Live } else { PositionMode::Paper };
        let positions = self.store.positions_of_account(account.id, 0).await.ok()?;
        let closed: Vec<&Position> = positions.iter().filter(|p| p.mode == mode && p.status == PositionStatus::Closed).collect();
        let follows = self.store.follows_of_account(account.id).await.ok()?;
        let view = png::HomeCard {
            live,
            pnl_lamports: closed.iter().map(|p| p.pnl_lamports()).sum(),
            closed: closed.len(),
            won: closed.iter().filter(|p| p.pnl_lamports() > 0).count(),
            following: follows.iter().filter(|f| f.mode != FollowMode::Off).count(),
            open: positions.iter().filter(|p| p.is_open()).count(),
            candidates: self.store.wallets_in_state(WalletState::Candidate).await.ok()?.len(),
            now: self.now(),
        };
        match tokio::task::spawn_blocking(move || png::home_card(&view)).await {
            Ok(Ok(png)) => Some(png),
            Ok(Err(error)) => {
                log::warn!("home card for {} not drawn: {error}", account.id);
                None
            }
            Err(error) => {
                log::warn!("home card for {} not drawn: {error}", account.id);
                None
            }
        }
    }

    /// Drops a question nobody answered in `PROMPT_TTL_SECONDS`, and puts back
    /// the screen it was asked from.
    fn expire_prompt_later(self: &Arc<Self>, account: &Account, id: u64) {
        let ttl = self.settings.prompt_ttl_s;
        if ttl == 0 {
            return;
        }
        let (app, account) = (self.clone(), account.clone());
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(ttl)).await;
            let expired = {
                let mut prompts = app.prompts.lock();
                match prompts.get(&account.id) {
                    Some(prompt) if prompt.id == id => prompts.remove(&account.id),
                    _ => None,
                }
            };
            let Some(prompt) = expired else { return };
            let Some((_, _, back)) = cards::prompt_text(&prompt.key) else { return };
            // A question asked from a trader's page or an exchange's gives that screen back.
            let card = if let Some(id) = prompt.key.strip_prefix("ask:").and_then(|id| id.parse::<EntityId>().ok()) {
                app.trader_page(&account, id, None, None).await.ok()
            } else if let Some(service) = prompt.key.strip_prefix("exname:") {
                app.name_page(service, None).await.ok()
            } else {
                app.menu(&account, back).await.1
            };
            if let Some(mut card) = card {
                card.text = format!("⌛ That question timed out.\n\n{}", card.text);
                edit(app.tg.as_ref(), prompt.chat, prompt.message_id, &card).await;
            }
        });
    }

    /// A typed answer to a prompt. Settings go through `/set`, so they take
    /// exactly what it takes; a refused value asks again. Everything else
    /// runs its command. The answer replaces the question's card in place
    /// and the typed message is removed, as in mntin.
    async fn answer_prompt(self: &Arc<Self>, account: &Account, prompt: Prompt, text: &str, typed: Option<i64>) {
        let Some((_, _, back)) = cards::prompt_text(&prompt.key) else {
            self.prompts.lock().remove(&account.id);
            return;
        };
        let card = if prompt.key.starts_with("wz:") {
            // The wizard carries on from a typed amount.
            self.prompts.lock().remove(&account.id);
            self.wizard_typed(account, &prompt.key["wz:".len()..], text).await
        } else if let Some(id) = prompt.key.strip_prefix("ask:").and_then(|id| id.parse::<EntityId>().ok()) {
            // A question about one trader: it goes to the brain, and the card
            // goes back to the trader's page, saying the answer is coming.
            self.prompts.lock().remove(&account.id);
            self.ask_in_background(account, &format!("About E#{id}: {}", text.trim()));
            let question: String = text.trim().chars().take(120).collect();
            let banner = format!("🧠 Asked: <i>{}</i>\nThe answer comes as a message of its own.", esc(&question));
            self.trader_page(account, id, None, Some(banner)).await.unwrap_or_else(problem)
        } else if let Some(service) = prompt.key.strip_prefix("exname:") {
            // An exchange's name typed after Other…: named as a button would.
            self.prompts.lock().remove(&account.id);
            if account.is_admin { self.name_exchange(account, service, text.trim()).await.0 } else { Card::text("Only an admin can name an exchange.") }
        } else if back == "settings" {
            let reply = self.run_command(account, &format!("/set {} {}", prompt.key, text.trim())).await;
            if reply.text.starts_with("Usage") {
                let now = cards::setting_now(&self.trade_settings(account.id).await, &prompt.key);
                cards::prompt_card(&prompt.key, now.as_deref(), Some(&format!("<code>{}</code> was not taken.", esc(text.trim()))))
            } else {
                self.prompts.lock().remove(&account.id);
                let mut card = cards::with_nav(reply, "home", None);
                card.text = format!("✅ Saved.\n\n{}", card.text);
                card
            }
        } else {
            self.prompts.lock().remove(&account.id);
            let reply = match prompt.key.as_str() {
                "track" => self.run_command(account, text).await,
                "find" => self.find_entities(account, text).await.unwrap_or_else(problem),
                // Ask: the text goes to the brain as any free text would.
                "ask" => self.run_command(account, text).await,
                key if key.starts_with("copy:") => {
                    let mut parts = key["copy:".len()..].splitn(2, ':');
                    let (id, field) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                    self.run_command(account, &format!("/copy {id} {field} {}", text.trim())).await
                }
                other => self.run_command(account, &format!("/{other} {}", text.trim())).await,
            };
            cards::with_nav(reply, back, None)
        };
        let shown = edit(self.tg.as_ref(), prompt.chat, prompt.message_id, &card).await;
        self.settle_anchor(account.id, prompt.chat, shown.then_some(prompt.message_id)).await;
        if let Some(typed) = typed {
            delete(self.tg.as_ref(), prompt.chat, typed).await;
        }
    }

    /// Runs one line of text as this account and returns the reply.
    pub async fn run_command(self: &Arc<Self>, account: &Account, text: &str) -> Card {
        let mut words = text.split_whitespace();
        let first = words.next().unwrap_or("");
        let args: Vec<&str> = words.collect();
        if !first.starts_with('/') {
            // Several wallets and nothing else: an audit, one card for all.
            if let Some(list) = wallet_list(text) {
                return self.track_batch(account, &list).await.unwrap_or_else(problem);
            }
            // A bare address is the commonest thing to send: track it.
            return if is_solana_address(first) {
                self.cmd_track(account, first, &args.join(" ")).await.unwrap_or_else(problem)
            } else if self.brain().is_some() {
                self.ask_in_background(account, text)
            } else {
                Card::disposable("Paste a Solana wallet address to start a case. /start opens the menu, /help explains the rest.")
            };
        }
        let command = first.split('@').next().unwrap_or(first).to_ascii_lowercase();
        let admin_only = matches!(
            command.as_str(),
            "/link"
                | "/unlink"
                | "/label"
                | "/unlabel"
                | "/labels"
                | "/code"
                | "/users"
                | "/merge"
                | "/split"
                | "/confirm"
                | "/review"
                | "/copyable"
                | "/kill"
                | "/unkill"
                | "/watch"
                | "/unwatch"
                | "/remove"
        );
        if admin_only && !account.is_admin {
            return Card::disposable("🔒 That command is for admins.");
        }
        let result = match command.as_str() {
            "/start" | "/menu" => self.home(account).await,
            "/help" => Ok(cards::help_card(account.is_admin)),
            "/track" => match args.first() {
                Some(address) => self.cmd_track(account, address, &args[1..].join(" ")).await,
                None => Ok(Card::text("Usage: <code>/track ADDRESS label</code>")),
            },
            "/entities" => self.cmd_entities(account, page_arg(&args)).await,
            "/entity" => match args.first().and_then(|a| entity_id_of(a)) {
                Some(id) => self.entity_view(account, id).await,
                None => Ok(Card::text("Usage: <code>/entity ID</code>")),
            },
            "/wallet" => match args.first() {
                Some(address) if is_solana_address(address) => self.cmd_wallet(account, address).await,
                _ => Ok(Card::text("Usage: <code>/wallet ADDRESS</code>")),
            },
            "/follow" => self.cmd_follow(account, &args).await,
            "/rename" => self.cmd_rename(account, &args).await,
            "/retire" => self.cmd_status(account, &args, EntityStatus::Retired).await,
            "/revive" => self.cmd_status(account, &args, EntityStatus::Tracking).await,
            // A trader, for good: the card asks first and lists what goes.
            "/remove" => match args.first().and_then(|a| entity_id_of(a)) {
                Some(id) => self.remove_trader_page(id, None).await,
                None => Ok(Card::text("Usage: <code>/remove ID</code> removes a trader and everything kept about it, after asking. <code>/retire ID</code> only stops watching it.")),
            },
            "/pause" => self.store.set_paused(account.id, true).await.map(|_| Card::disposable("Paused. No cards until you send /resume.")),
            "/resume" => self.store.set_paused(account.id, false).await.map(|_| Card::disposable("Resumed.")),
            "/health" => self.cmd_health().await,
            "/budget" => Ok(cards::budget_card(&self.budget.snapshot())),
            "/link" => self.cmd_link(account, &args).await,
            "/unlink" => self.cmd_unlink(account, &args).await,
            "/label" => self.cmd_label(&args).await,
            "/unlabel" => self.cmd_unlabel(&args).await,
            "/labels" => Ok(cards::labels_card(&self.labels.all())),
            // A watched address: off, off for good with what it proved, or on again.
            "/watch" | "/unwatch" => match args.first() {
                Some(address) if is_solana_address(address) => match (command.as_str(), args.get(1).copied()) {
                    ("/watch", _) => self.set_watch(address, true).await.map(Card::text),
                    ("/unwatch", Some("remove")) => self.remove_deposit(address).await.map(Card::text),
                    _ => self.set_watch(address, false).await.map(Card::text),
                },
                _ => {
                    Ok(Card::text("Usage: <code>/unwatch ADDRESS</code> stops watching it, <code>/unwatch ADDRESS remove</code> takes it off the trader, <code>/watch ADDRESS</code> watches it again"))
                }
            },
            "/code" => self.cmd_code(account, &args).await,
            "/users" => self.store.accounts().await.map(|accounts| cards::users_card(&accounts)),
            other => self.more_command(account, other, &args).await,
        };
        let mut card = result.unwrap_or_else(problem);
        // A usage line is a nudge, not a record: it goes with the next message.
        if card.text.starts_with("Usage") {
            card.ephemeral = true;
        }
        card
    }

    /// A question for the brain. It runs in the background: updates are
    /// handled one at a time, and an investigation can take a minute. The
    /// answer arrives as a message of its own.
    fn ask_in_background(self: &Arc<Self>, account: &Account, question: &str) -> Card {
        let (app, account, question) = (self.clone(), account.clone(), question.to_string());
        tokio::spawn(async move {
            let answer = app.ask_brain(&account, &question).await;
            app.notifier.alert(account.id, &crate::bot::case::brain_card(&answer)).await;
        });
        Card::disposable("🧠 Looking into it…")
    }

    /// The home screen: where this user stands, and a button for every screen.
    pub async fn home(&self, account: &Account) -> StoreResult<Card> {
        let follows = self.store.follows_of_account(account.id).await?;
        let entities = self.store.entities().await?.into_iter().filter(|e| e.status != EntityStatus::Retired).count();
        // Open positions are few; reading them all and keeping this user's is
        // cheaper than reading this user's whole history.
        let open = self.store.open_positions().await?.iter().filter(|p| p.account == account.id).count();
        let candidates = self.store.wallets_in_state(WalletState::Candidate).await?.len();
        let chose_live = self.trade_settings(account.id).await.live;
        let server_live = self.settings.is_live();
        Ok(cards::home_card(&cards::HomeView {
            is_admin: account.is_admin,
            live: chose_live && server_live,
            live_blocked: chose_live && !server_live,
            paused: account.paused,
            killed: self.killed().await,
            entities,
            following: follows.iter().filter(|f| f.mode != FollowMode::Off).count(),
            auto: follows.iter().filter(|f| f.mode == FollowMode::Auto).count(),
            open,
            candidates,
            now: self.now(),
        }))
    }

    /// A menu button: `m:SCREEN [ARG]` draws a screen in place of the card
    /// the button sits on, with « Back to the screen it belongs under.
    /// Most screens are a command's reply; Tools, Status and Admin are menus.
    async fn menu(self: &Arc<Self>, account: &Account, screen: &str) -> (String, Option<Card>, Option<Vec<u8>>) {
        let name = screen.split_whitespace().next().unwrap_or("home");
        let back = match name {
            "budget" | "weights" | "help" | "paper" => "status",
            "labels" | "users" | "code" => "admin",
            "entities" | "candidates" | "unnamed" => "forensics",
            "wallets" => "settings",
            _ => "home",
        };
        let (toast, card) = match name {
            "home" => (String::new(), self.home(account).await.ok()),
            "forensics" => (String::new(), self.forensics_section().await.ok().map(|card| cards::with_nav(card, "home", Some("forensics")))),
            "copy" => (String::new(), self.copy_section(account).await.ok().map(|card| cards::with_nav(card, "home", Some("copy")))),
            "wallets" => (String::new(), self.wallets_panel(account).await.ok()),
            "tools" => (String::new(), Some(cards::with_nav(cards::tools_card(), "home", None))),
            "unnamed" => (String::new(), self.unnamed_page().await.ok().map(|card| cards::with_nav(card, "forensics", Some("unnamed")))),
            "status" => {
                let health = self.run_command(account, "/health").await;
                (String::new(), Some(cards::with_nav(cards::status_buttons(health), "home", Some("status"))))
            }
            "admin" if account.is_admin => (String::new(), Some(cards::with_nav(cards::admin_card(self.killed().await), "home", Some("admin")))),
            "pause" | "resume" => {
                let reply = self.run_command(account, &format!("/{name}")).await;
                // The pause flag lives on the account, so read it again.
                let account = self.store.account(account.id).await.ok().flatten().unwrap_or_else(|| account.clone());
                (cards::toast_of(&reply.text), self.home(&account).await.ok())
            }
            "kill" | "unkill" => {
                let reply = self.run_command(account, &format!("/{name}")).await;
                let card = if account.is_admin { cards::with_nav(cards::admin_card(self.killed().await), "home", Some("admin")) } else { reply.clone() };
                (cards::toast_of(&reply.text), Some(card))
            }
            _ => {
                let reply = self.run_command(account, &format!("/{screen}")).await;
                // A screen that only shows is safe to redraw; one that acts
                // (an invite code, applying weights) is not run twice by a tap.
                let refresh = (name != "code" && !screen.starts_with("weights ")).then_some(screen);
                (String::new(), Some(cards::with_nav(reply, back, refresh)))
            }
        };
        // Home is a picture where it can be one.
        let png = match name {
            "home" | "pause" | "resume" => {
                let account = self.store.account(account.id).await.ok().flatten().unwrap_or_else(|| account.clone());
                self.home_png(&account).await
            }
            _ => None,
        };
        (toast, card, png)
    }

    /// Find: entities whose label holds the words, the entity with that id,
    /// or the entity a wallet belongs to.
    async fn find_entities(&self, account: &Account, typed: &str) -> StoreResult<Card> {
        let query = typed.trim();
        let lower = query.to_lowercase();
        let by_id = entity_id_of(query);
        let by_wallet = match is_solana_address(query) {
            true => self.store.wallet(query).await?.and_then(|w| w.entity_id),
            false => None,
        };
        let rows = self.entity_rows(account).await?;
        let found: Vec<_> =
            rows.into_iter().filter(|(entity, _, _)| Some(entity.id) == by_id || Some(entity.id) == by_wallet || (!lower.is_empty() && entity.label.to_lowercase().contains(&lower))).collect();
        Ok(cards::entities_card(&found, 0, Some(query)))
    }

    pub(crate) async fn follow_mode(&self, account: AccountId, entity: EntityId) -> StoreResult<FollowMode> {
        Ok(self.store.follows_of_account(account).await?.into_iter().find(|f| f.entity_id == entity).map(|f| f.mode).unwrap_or(FollowMode::Off))
    }

    /// The trader page as this account sees it.
    pub async fn entity_view(&self, account: &Account, id: EntityId) -> StoreResult<Card> {
        self.trader_page(account, id, None, None).await
    }

    /// Reads a newly watched wallet's recent history in the background and
    /// brings the stream's subscriptions up to date.
    pub(crate) fn start_watching(self: &Arc<Self>, address: &str) {
        self.refresh.notify_one();
        let app = self.clone();
        let address = address.to_string();
        tokio::spawn(async move {
            let read = app.backfill_wallet(&address).await;
            log::info!("read {read} past transactions of {address}");
        });
    }

    async fn cmd_track(self: &Arc<Self>, account: &Account, address: &str, label: &str) -> StoreResult<Card> {
        if !is_solana_address(address) {
            return Ok(Card::text("That is not a Solana address (32 bytes of base58)."));
        }
        Ok(match self.track(account, address, label, None).await? {
            Tracked::Service(label) => {
                Card::text(format!("🏦 That address is labelled as a service: {} ({}). A service is never anyone's wallet, so it is not tracked.", esc(&label.name), label.class))
            }
            Tracked::Following(id) => self.trader_page(account, id, None, Some("✅ <b>Already tracked. You follow it now.</b>".to_string())).await?,
            Tracked::Known(wallet) => {
                let banner = format!("ℹ️ This wallet is {} for E#{}.", wallet.state, wallet.entity_id.unwrap_or_default());
                self.wallet_page(account, address, None, Some(banner)).await?
            }
            Tracked::Started(entity) => {
                let banner = format!("✅ <b>Tracking started</b> as E#{}. {}", entity.id, cards::hint("Its alerts begin with its next trade."));
                self.trader_page(account, entity.id, None, Some(banner)).await?
            }
        })
    }

    /// Every entity that is not retired, with its linked wallets and this user's follow.
    async fn entity_rows(&self, account: &Account) -> StoreResult<Vec<(Entity, usize, FollowMode)>> {
        let follows = self.store.follows_of_account(account.id).await?;
        let mut rows = Vec::new();
        for entity in self.store.entities().await? {
            if entity.status == EntityStatus::Retired {
                continue;
            }
            let wallets = self.store.wallets_of(entity.id).await?.iter().filter(|w| w.state == WalletState::Linked).count();
            let follow = follows.iter().find(|f| f.entity_id == entity.id).map(|f| f.mode).unwrap_or(FollowMode::Off);
            rows.push((entity, wallets, follow));
        }
        Ok(rows)
    }

    async fn cmd_entities(&self, account: &Account, page: usize) -> StoreResult<Card> {
        Ok(cards::entities_card(&self.entity_rows(account).await?, page, None))
    }

    pub(crate) async fn cmd_wallet(&self, account: &Account, address: &str) -> StoreResult<Card> {
        self.wallet_page(account, address, None, None).await
    }

    async fn cmd_follow(&self, account: &Account, args: &[&str]) -> StoreResult<Card> {
        let usage = "Usage: <code>/follow ID off</code>, <code>/follow ID cards</code> or <code>/follow ID auto [SOL]</code>";
        let (Some(id), Some(mode)) = (args.first().and_then(|a| entity_id_of(a)), args.get(1).and_then(|m| FollowMode::parse(&m.to_ascii_lowercase()))) else {
            return Ok(Card::text(usage));
        };
        if self.store.entity(id).await?.is_none() {
            return Ok(Card::text(format!("There is no trader E#{id}.")));
        }
        // An own size for this entity, in SOL; without one the /settings size applies.
        let key = format!("{}:{id}", account.id);
        match args.get(2).map(|size| size.parse::<f64>()) {
            Some(Ok(sol)) if mode == FollowMode::Auto && sol > 0.0 && sol <= 100.0 => self.store.put_doc("follow_size", &key, &json!((sol * 1e9) as u64), self.now()).await?,
            Some(_) => return Ok(Card::text(usage)),
            None => {
                self.store.delete_doc("follow_size", &key).await?;
            }
        }
        self.store.set_follow(account.id, id, mode).await?;
        self.entity_view(account, id).await
    }

    /// The entity, if this account may change it: its creator or an admin.
    async fn editable(&self, account: &Account, id: EntityId) -> StoreResult<Result<Entity, Card>> {
        let Some(entity) = self.store.entity(id).await? else { return Ok(Err(Card::text(format!("There is no trader E#{id}.")))) };
        if !account.is_admin && entity.created_by != account.id {
            return Ok(Err(Card::text("Only the person who added this trader, or an admin, can change it.")));
        }
        Ok(Ok(entity))
    }

    async fn cmd_rename(&self, account: &Account, args: &[&str]) -> StoreResult<Card> {
        let Some(id) = args.first().and_then(|a| entity_id_of(a)) else { return Ok(Card::text("Usage: <code>/rename ID new label</code>")) };
        let label: String = args[1..].join(" ").chars().take(40).collect();
        if label.is_empty() {
            return Ok(Card::text("Usage: <code>/rename ID new label</code>"));
        }
        if let Err(card) = self.editable(account, id).await? {
            return Ok(card);
        }
        self.store.rename_entity(id, &label).await?;
        self.entity_view(account, id).await
    }

    async fn cmd_status(self: &Arc<Self>, account: &Account, args: &[&str], status: EntityStatus) -> StoreResult<Card> {
        let Some(id) = args.first().and_then(|a| entity_id_of(a)) else { return Ok(Card::text("Usage: <code>/retire ID</code> or <code>/revive ID</code>")) };
        if let Err(card) = self.editable(account, id).await? {
            return Ok(card);
        }
        self.store.set_entity_status(id, status).await?;
        self.refresh.notify_one();
        self.entity_view(account, id).await
    }

    async fn cmd_health(&self) -> StoreResult<Card> {
        let counts = self.store.counts().await?;
        let mut card = cards::health_card(&self.health.snapshot(), &counts, &self.rpc_host, self.settings.commitment.as_str(), self.now());
        let (queued, running) = self.store.job_counts().await?;
        let open = self.store.open_positions().await?.len();
        let venue = self.venue().map(|v| v.name()).unwrap_or_else(|| "none".to_string());
        let mode = if self.killed().await {
            "stopped by /kill"
        } else if self.settings.is_live() {
            "LIVE"
        } else {
            "paper only"
        };
        let reviewer = self.reviewer().map(|r| r.model()).unwrap_or_else(|| "off".to_string());
        card.text = format!(
            "{}\nForensics queue: {queued} waiting · {running} running\nTrader: {mode} · venue {} · {} · proofs {}\nReviewer: {}",
            card.text,
            esc(&venue),
            crate::util::count(open, "open position", "open positions"),
            self.proof_count().await,
            esc(&reviewer)
        );
        Ok(card)
    }

    async fn cmd_link(self: &Arc<Self>, account: &Account, args: &[&str]) -> StoreResult<Card> {
        let usage = "Usage: <code>/link ADDRESS ID</code>";
        let (Some(address), Some(id)) = (args.first().filter(|a| is_solana_address(a)), args.get(1).and_then(|a| entity_id_of(a))) else {
            return Ok(Card::text(usage));
        };
        if let Some(label) = self.labels.get(address) {
            return Ok(Card::text(format!("That address is labelled as a service: {} ({}). It cannot be linked to a trader.", esc(&label.name), label.class)));
        }
        let Some(entity) = self.store.entity(id).await? else { return Ok(Card::text(format!("There is no trader E#{id}."))) };
        let now = self.now();
        let existing = self.store.wallet(address).await?;
        if let Some(old) = existing.as_ref().and_then(|w| w.entity_id).filter(|old| *old != id) {
            // It moves: what tied it to the old entity no longer stands.
            self.store.void_evidence(address, old).await?;
        }
        self.store
            .put_wallet(&Wallet { address: address.to_string(), entity_id: Some(id), state: WalletState::Linked, score: 100, linked_by: Some(LinkedBy::Admin), first_seen: now, last_signature: None })
            .await?;
        self.store
            .add_evidence(&NewEvidence {
                wallet: address.to_string(),
                entity_id: id,
                kind: "admin_link".into(),
                family: "manual".into(),
                points: 100,
                signatures: Vec::new(),
                details: json!({ "by": account.id }),
                source: "admin".into(),
                observed_at: now,
            })
            .await?;
        self.start_watching(address);
        log::info!("{} linked {address} to {}", account.id, entity.tag());
        self.trader_page(account, id, None, Some(format!("🔗 {} linked to E#{id} by an admin.", crate::bot::cards::addr_link(address)))).await
    }

    async fn cmd_unlink(self: &Arc<Self>, account: &Account, args: &[&str]) -> StoreResult<Card> {
        let Some(address) = args.first().filter(|a| is_solana_address(a)) else { return Ok(Card::text("Usage: <code>/unlink ADDRESS</code>")) };
        let Some(wallet) = self.store.wallet(address).await? else { return Ok(Card::text("That wallet is not known to the bot.")) };
        let Some(id) = wallet.entity_id else { return Ok(Card::text("That wallet is not attached to an entity.")) };
        // Kept as rejected, so it is not proposed for this entity again.
        self.store.void_evidence(address, id).await?;
        self.store.put_wallet(&Wallet { state: WalletState::Rejected, score: 0, linked_by: None, ..wallet }).await?;
        self.refresh.notify_one();
        log::info!("{} unlinked {address} from E#{id}", account.id);
        let banner = format!("❌ {} unlinked from E#{id} and ruled out: it will not be proposed for it again.", crate::bot::cards::addr_link(address));
        self.trader_page(account, id, None, Some(banner)).await
    }

    async fn cmd_label(self: &Arc<Self>, args: &[&str]) -> StoreResult<Card> {
        let classes = LabelClass::all().iter().map(|c| c.as_str()).collect::<Vec<_>>().join(", ");
        let usage = format!("Usage: <code>/label ADDRESS class name</code>\nclasses: {classes}");
        let (Some(address), Some(class)) = (args.first().filter(|a| is_solana_address(a)), args.get(1).and_then(|c| LabelClass::parse(&c.to_ascii_lowercase()))) else {
            return Ok(Card::text(usage));
        };
        let name: String = args[2..].join(" ").chars().take(40).collect();
        if name.is_empty() {
            return Ok(Card::text(usage));
        }
        if let Some(wallet) = self.store.wallet(address).await?
            && wallet.state == WalletState::Linked
        {
            return Ok(Card::text("That wallet is linked to an entity. Unlink it before labelling it as a service."));
        }
        // A deposit address is one person's address at an exchange. Labelled
        // as the exchange, everyone who paid into it would look exchange-funded.
        if class == LabelClass::CexHot
            && let Some(deposit) = self.store.deposit(address).await?
        {
            return Ok(Card::text(format!(
                "{} is a deposit address: E#{}'s own address at an exchange, not the exchange's hot wallet. Label the address it sweeps to instead.",
                esc(&short(address)),
                deposit.entity_id
            )));
        }
        let label = Label { address: address.to_string(), class, name: name.to_ascii_lowercase(), source: "admin".into() };
        self.store.put_label(&label).await?;
        self.labels.set(label.clone());
        // Naming an exchange settles the deposit addresses held for it.
        let mut settled = String::new();
        if class == LabelClass::CexHot {
            let exchange = label.name.split_whitespace().next().unwrap_or("exchange");
            let promoted = self.promote_unnamed(address, exchange).await?;
            if promoted > 0 {
                settled = format!(" {} now watched: anyone new who pays in is linked.", crate::util::count(promoted, "deposit address is", "deposit addresses are"));
            }
        }
        Ok(Card::text(format!("Labelled {} as {} ({}).{settled}", esc(&short(address)), esc(&label.name), label.class)))
    }

    async fn cmd_unlabel(&self, args: &[&str]) -> StoreResult<Card> {
        let Some(address) = args.first().filter(|a| is_solana_address(a)) else { return Ok(Card::text("Usage: <code>/unlabel ADDRESS</code>")) };
        let stored = self.store.delete_label(address).await?;
        let known = self.labels.remove(address);
        Ok(Card::text(if stored || known { "Label removed." } else { "That address has no label." }))
    }

    async fn cmd_code(&self, account: &Account, args: &[&str]) -> StoreResult<Card> {
        let uses = args.first().and_then(|a| a.parse::<i32>().ok()).unwrap_or(1).clamp(1, 50);
        let code = invite_code();
        self.store.create_invite(&code, uses, account.id, self.now()).await?;
        let times = if uses == 1 { "once".to_string() } else { format!("{uses} times") };
        Ok(Card::text(format!("🎟 <b>Invite code</b>, good {times}\n<code>/start {code}</code>\n<i>Tap to copy, then send it to the person joining.</i>")))
    }

    /// A pressed button. `e:ID` opens an entity, `r:ID` refreshes its card,
    /// `f:ID:mode` changes this user's follow.
    async fn on_callback(self: &Arc<Self>, callback: &Value) {
        let Some(callback_id) = callback.get("id").and_then(Value::as_str) else { return };
        let Some(user) = callback.get("from").and_then(|f| f.get("id")).and_then(Value::as_i64) else { return };
        let data = callback.get("data").and_then(Value::as_str).unwrap_or("");
        let message = callback.get("message");
        let chat = message.and_then(|m| m.get("chat")).and_then(|c| c.get("id")).and_then(Value::as_i64);
        let message_id = message.and_then(|m| m.get("message_id")).and_then(Value::as_i64);

        let account = match self.admit(user, "", "").await {
            Ok(Some(account)) => account,
            _ => {
                answer_callback(self.tg.as_ref(), callback_id, "This bot is private.").await;
                return;
            }
        };
        // Short notices go at the next button, as in mntin.
        self.clear_ephemerals(account.id).await;
        let over_photo = message.and_then(|m| m.get("photo")).is_some();
        let mut png = None;
        // Any other button leaves a Wallets step that was waiting on text.
        if data.starts_with("wl:") {
            self.prompts.lock().remove(&account.id);
        } else {
            self.clear_flow(account.id);
        }
        let parts: Vec<&str> = data.split(':').collect();
        // The forensics screens: a trader's case, its deposit addresses, a wallet.
        let case = self.case_callback(&account, &parts, chat, message_id).await;
        if case.is_some() {
            // A case screen asks nothing, so a question left by one of its
            // buttons (Cancel included) is dropped, as `m:` screens drop it.
            // Kept, the next message would answer it: a pasted wallet would
            // name an exchange, or go to the brain as a question.
            self.prompts.lock().remove(&account.id);
        }
        let (toast, card, in_place) = match (case, parts.as_slice()) {
            (Some(answer), _) => answer,
            (None, parts) => match parts {
                // `e` opens a trader as a new message; `r` redraws the card it sits on.
                [kind @ ("e" | "r"), id] => match entity_id_of(id) {
                    Some(id) => (String::new(), self.entity_view(&account, id).await.ok(), *kind == "r"),
                    None => ("Unknown trader.".to_string(), None, false),
                },
                ["f", id, mode] => match (entity_id_of(id), FollowMode::parse(mode)) {
                    (Some(id), Some(mode)) => {
                        let done = self.store.set_follow(account.id, id, mode).await.is_ok();
                        let toast = if !done {
                            "Could not save that."
                        } else if mode == FollowMode::Off {
                            "Muted."
                        } else if mode == FollowMode::Auto {
                            "On auto: copied with your /settings."
                        } else {
                            "Following."
                        };
                        (toast.to_string(), self.entity_view(&account, id).await.ok(), true)
                    }
                    _ => ("Unknown button.".to_string(), None, false),
                },
                // Wallets: drawn in place; a step that asks for text answers onto this card.
                ["wl", rest @ ..] => {
                    let (toast, card) = self.wallet_callback(&account, rest).await;
                    if let (Some(chat), Some(message_id)) = (chat, message_id) {
                        self.place_flow(account.id, chat, message_id);
                    }
                    (toast, card, true)
                }
                // Close on the home screen removes it.
                ["m", "close"] => {
                    if let (Some(chat), Some(message_id)) = (chat, message_id) {
                        delete(self.tg.as_ref(), chat, message_id).await;
                    }
                    (String::new(), None, true)
                }
                ["m", screen] => {
                    // Leaving a question by any button drops it.
                    self.prompts.lock().remove(&account.id);
                    let (toast, card, picture) = self.menu(&account, screen).await;
                    png = picture;
                    (toast, card, true)
                }
                // A question about one trader, for the brain: typed next.
                ["p", "ask", id] => match (entity_id_of(id), chat, message_id) {
                    (Some(id), Some(chat), Some(message_id)) => {
                        let key = format!("ask:{id}");
                        let seq = self.prompt_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                        self.prompts.lock().insert(account.id, Prompt { key: key.clone(), chat, message_id, id: seq, asked_at: self.now() });
                        self.expire_prompt_later(&account, seq);
                        (String::new(), Some(cards::prompt_card(&key, None, None)), true)
                    }
                    _ => ("Unknown button.".to_string(), None, false),
                },
                // A setting's button: the question replaces the card, and the
                // next plain message is the answer.
                ["p", key] => match (cards::prompt_text(key), chat, message_id) {
                    (Some(_), Some(chat), Some(message_id)) => {
                        let id = self.prompt_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                        self.prompts.lock().insert(account.id, Prompt { key: key.to_string(), chat, message_id, id, asked_at: self.now() });
                        self.expire_prompt_later(&account, id);
                        let now = cards::setting_now(&self.trade_settings(account.id).await, key);
                        (String::new(), Some(cards::prompt_card(key, now.as_deref(), None)), true)
                    }
                    _ => ("Unknown button.".to_string(), None, false),
                },
                // The "Follow a trader" wizard: Custom asks for a typed amount.
                ["wz", "q", field] => match (cards::prompt_text(&format!("wz:{field}")), chat, message_id) {
                    (Some(_), Some(chat), Some(message_id)) => {
                        let key = format!("wz:{field}");
                        let id = self.prompt_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                        self.prompts.lock().insert(account.id, Prompt { key: key.clone(), chat, message_id, id, asked_at: self.now() });
                        self.expire_prompt_later(&account, id);
                        (String::new(), Some(cards::prompt_card(&key, None, None)), true)
                    }
                    _ => ("Unknown button.".to_string(), None, false),
                },
                ["wz", rest @ ..] => self.wizard_callback(&account, rest).await,
                // A copy task's page and its buttons.
                ["tk" | "tp" | "ta" | "td", ..] => self.task_callback(&account, parts).await,
                // A copy setting's button: the value is typed next.
                ["cq", id, field] => match (cards::prompt_text(&format!("copy:{id}:{field}")), chat, message_id) {
                    (Some(_), Some(chat), Some(message_id)) => {
                        let key = format!("copy:{id}:{field}");
                        let id = self.prompt_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                        self.prompts.lock().insert(account.id, Prompt { key: key.clone(), chat, message_id, id, asked_at: self.now() });
                        self.expire_prompt_later(&account, id);
                        (String::new(), Some(cards::prompt_card(&key, None, None)), true)
                    }
                    _ => ("Unknown button.".to_string(), None, false),
                },
                // "Other…" under a deposit-address question: the exchange's name is typed.
                ["lo", service] if !account.is_admin => ("Only an admin can name an exchange.".to_string(), None, false),
                ["lo", service] => match (chat, message_id) {
                    (Some(chat), Some(message_id)) => {
                        let key = format!("exname:{service}");
                        let id = self.prompt_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                        self.prompts.lock().insert(account.id, Prompt { key: key.clone(), chat, message_id, id, asked_at: self.now() });
                        self.expire_prompt_later(&account, id);
                        (String::new(), Some(cards::prompt_card(&key, None, None)), true)
                    }
                    _ => ("Unknown button.".to_string(), None, false),
                },
                // A toggle on the settings card: the same /live or /set a typed
                // command runs, then the card is drawn again.
                ["s", key, value] => {
                    let command = if *key == "live" { format!("/live {value}") } else { format!("/set {key} {value}") };
                    let reply = self.run_command(&account, &command).await;
                    let toast = if *key == "live" {
                        cards::toast_of(&reply.text)
                    } else if reply.text.starts_with("Usage") {
                        "That value was not taken.".to_string()
                    } else {
                        "Saved.".to_string()
                    };
                    let card = self.run_command(&account, "/settings").await;
                    (toast, Some(cards::with_nav(card, "home", Some("settings"))), true)
                }
                // Track and Trail under a wallet or a walk; Merge under a merge hint.
                ["a", address] => (String::new(), Some(self.run_command(&account, address).await), false),
                ["t", address] => (String::new(), Some(self.run_command(&account, &format!("/trail {address}")).await), false),
                ["g", from, into] => (String::new(), Some(self.run_command(&account, &format!("/merge {from} {into}")).await), false),
                other => self.more_callback(&account, other).await,
            },
        };
        answer_callback(self.tg.as_ref(), callback_id, &toast).await;
        let (Some(card), Some(chat)) = (card, chat) else {
            self.pending_anchor.lock().remove(&account.id);
            return;
        };
        // A follow toggle redraws the trader page it sits on. Opening a
        // trader from a trade card sends a new message, so the trade stays.
        let over = message_id.filter(|_| in_place);
        let shown = self.show(account.id, chat, over, over_photo, &card, png).await;
        // Track pressed under a wallet: its scan redraws the card it got.
        self.settle_anchor(account.id, chat, shown).await;
    }
}
