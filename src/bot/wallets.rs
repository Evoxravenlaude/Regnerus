//! The Wallets section: buttons, as in mntin.
//!
//! A user holds up to `MAX_WALLETS` trading wallets, one of them active;
//! live copies trade from the active one (the `twallet` doc the engine
//! reads is kept equal to it). Keys live in the secrets provider (Doppler),
//! never in the database: a pasted key is deleted from the chat at once and
//! written to Doppler, and Remove deletes it there.
//!
//! Steps that need typed input (import, rename, withdraw, remove) are held
//! in memory like the menu's prompts: the answer replaces the question's card
//! in place and the typed message is deleted. Any `/command` or other button
//! cancels the step, and it lapses after `PROMPT_TTL_SECONDS`.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::app::App;
use crate::bot::cards::{head, hint};
use crate::bot::telegram::{Button, Card, delete, edit, send};
use crate::chain::solana::query::balance;
use crate::model::*;
use crate::obs::budget::Lane;
use crate::store::StoreResult;
use crate::trade::keys::valid_reference;
use crate::trade::sign::{BASE_FEE_LAMPORTS, Keypair, RENT_EXEMPT_LAMPORTS, encode_base64, sol_transfer};
use crate::util::{esc, fmt_units, is_solana_address, short};

pub const MAX_WALLETS: usize = 10;
/// An exported key's message deletes itself after this long.
pub const EXPORT_SECONDS: u64 = 60;
const NAME_MAX: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    /// Made by the bot: its key exists only in the secrets provider.
    Created,
    /// Pasted in by the user, who has the key elsewhere too.
    Imported,
    /// A secret the user put in the provider themselves (`/usewallet`).
    Linked,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnWallet {
    pub address: String,
    pub secret_ref: String,
    pub name: String,
    pub origin: Origin,
    /// Whether its key was ever shown with Export.
    #[serde(default)]
    pub exported: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalletBook {
    pub active: Option<String>,
    pub wallets: Vec<OwnWallet>,
    /// The number the next stored secret is named with.
    #[serde(default)]
    pub next: u32,
}

impl WalletBook {
    pub fn active(&self) -> Option<&OwnWallet> {
        self.active.as_ref().and_then(|a| self.find(a))
    }

    pub fn find(&self, address: &str) -> Option<&OwnWallet> {
        self.wallets.iter().find(|w| w.address == address)
    }
}

/// Whether a message is a private key (64 bytes in base58, or a JSON byte
/// list). A 32-byte seed reads like an address, so it is not caught here.
pub fn looks_like_secret(text: &str) -> bool {
    let text = text.trim();
    if text.starts_with('[') && text.ends_with(']') {
        return serde_json::from_str::<Vec<u8>>(text).is_ok_and(|b| b.len() == 64);
    }
    !text.contains(char::is_whitespace) && bs58::decode(text).into_vec().is_ok_and(|b| b.len() == 64)
}

/// Lamports in a typed amount of SOL.
fn lamports_of(text: &str) -> Option<u64> {
    text.trim()
        .trim_end_matches(|c: char| c.is_ascii_alphabetic() || c.is_whitespace())
        .parse::<f64>()
        .ok()
        .filter(|sol| sol.is_finite() && *sol > 0.0 && *sol <= 1_000_000.0)
        .map(|sol| (sol * 1e9).round() as u64)
}

fn sol(lamports: u64) -> String {
    format!("{} SOL", fmt_units(lamports, 9, 4))
}

/// To the lamport, for anything about to be sent.
fn exact(lamports: u64) -> String {
    format!("{} SOL", fmt_units(lamports, 9, 9))
}

fn row(buttons: &[(&str, &str)]) -> Vec<Button> {
    buttons.iter().map(|(text, data)| Button::callback(*text, *data)).collect()
}

fn back_row() -> Vec<Button> {
    row(&[("« Wallets", "wl:panel"), ("🏠 Home", "m:home")])
}

fn notice(text: impl Into<String>) -> Card {
    Card { ephemeral: false, text: text.into(), keyboard: vec![back_row()] }
}

impl App {
    // ---- the book ----

    pub async fn wallet_book(&self, account: AccountId) -> StoreResult<WalletBook> {
        if let Some(doc) = self.store.doc("wallets", &account.to_string()).await?
            && let Ok(book) = serde_json::from_value::<WalletBook>(doc)
        {
            return Ok(book);
        }
        // Before there was a list: the one wallet `/newwallet` or `/usewallet` set.
        let mut book = WalletBook::default();
        if let Some(old) = self.trading_wallet(account).await {
            let origin = if old.secret_ref == format!("REGNERUS_WALLET_{account}") { Origin::Created } else { Origin::Linked };
            book.active = Some(old.address.clone());
            book.wallets.push(OwnWallet { address: old.address, secret_ref: old.secret_ref, name: "W1".into(), origin, exported: false });
            book.next = 1;
        }
        Ok(book)
    }

    /// Saves the list and keeps the engine's `twallet` equal to the active wallet.
    async fn save_book(&self, account: AccountId, book: &WalletBook) -> StoreResult<()> {
        let now = self.now();
        self.store.put_doc("wallets", &account.to_string(), &serde_json::to_value(book).unwrap_or_default(), now).await?;
        match book.active() {
            Some(active) => {
                let wallet = TradingWallet { address: active.address.clone(), secret_ref: active.secret_ref.clone() };
                self.store.put_doc("twallet", &account.to_string(), &serde_json::to_value(&wallet).unwrap_or_default(), now).await?;
            }
            None => {
                self.store.delete_doc("twallet", &account.to_string()).await?;
            }
        }
        Ok(())
    }

    /// Whether any user already has this address or secret.
    async fn wallet_taken(&self, address: &str, secret_ref: Option<&str>) -> StoreResult<Option<AccountId>> {
        for (owner, doc) in self.store.docs("wallets", "", 10_000).await? {
            let Ok(book) = serde_json::from_value::<WalletBook>(doc) else { continue };
            if book.wallets.iter().any(|w| w.address == address || secret_ref.is_some_and(|r| r == w.secret_ref)) {
                return Ok(owner.parse().ok());
            }
        }
        for (owner, doc) in self.store.docs("twallet", "", 10_000).await? {
            let Ok(old) = serde_json::from_value::<TradingWallet>(doc) else { continue };
            if old.address == address || secret_ref.is_some_and(|r| r == old.secret_ref) {
                return Ok(owner.parse().ok());
            }
        }
        Ok(None)
    }

    /// Adds a wallet whose key is already stored; the first one becomes active.
    async fn add_wallet(&self, account: AccountId, mut book: WalletBook, wallet: OwnWallet) -> StoreResult<WalletBook> {
        if book.active.is_none() {
            book.active = Some(wallet.address.clone());
        }
        book.wallets.push(wallet);
        self.save_book(account, &book).await?;
        Ok(book)
    }

    /// The name of the next secret stored for this account. The first keeps
    /// the name `/newwallet` always used.
    fn next_ref(account: AccountId, book: &mut WalletBook) -> String {
        let n = book.next.max(book.wallets.len() as u32);
        book.next = n + 1;
        if n == 0 { format!("REGNERUS_WALLET_{account}") } else { format!("REGNERUS_WALLET_{account}_{}", n + 1) }
    }

    fn next_name(book: &WalletBook) -> String {
        (1..).map(|n| format!("W{n}")).find(|name| !book.wallets.iter().any(|w| &w.name == name)).unwrap_or_else(|| "W".into())
    }

    async fn open_live_positions(&self, account: AccountId) -> StoreResult<usize> {
        Ok(self.store.positions_of_account(account, 0).await?.iter().filter(|p| p.mode == PositionMode::Live && p.is_open()).count())
    }

    // ---- input steps ----

    /// Starts or advances a step. The card it was asked on is kept, so the
    /// answer can replace it.
    fn set_flow(&self, account: AccountId, step: Value) {
        let mut step = step;
        step["at"] = json!(self.now());
        let mut flows = self.wallet_flows.lock();
        if let Some(place) = flows.get(&account).and_then(|old| old.get("where")).cloned() {
            step["where"] = place;
        }
        flows.insert(account, step);
    }

    fn flow(&self, account: AccountId) -> Option<Value> {
        let step = self.wallet_flows.lock().get(&account).cloned()?;
        let ttl = self.settings.prompt_ttl_s as i64;
        if ttl > 0 && step.get("at").and_then(Value::as_i64).is_none_or(|at| self.now() - at > ttl) {
            self.clear_flow(account);
            return None;
        }
        Some(step)
    }

    pub(crate) fn clear_flow(&self, account: AccountId) {
        self.wallet_flows.lock().remove(&account);
    }

    /// Notes the card a step was just asked on, so the typed answer replaces it.
    pub(crate) fn place_flow(&self, account: AccountId, chat: i64, message_id: i64) {
        if let Some(step) = self.wallet_flows.lock().get_mut(&account)
            && step.get("where").is_none()
        {
            step["where"] = json!([chat, message_id]);
        }
    }

    /// A plain message, read before it is taken as a command, a prompt's
    /// answer or an address. `false`: not for the wallet section. A pasted
    /// private key is deleted from the chat first, whatever step the user is on.
    pub(crate) async fn wallet_input(self: &Arc<Self>, account: &Account, chat: i64, message_id: Option<i64>, text: &str) -> bool {
        let secret = looks_like_secret(text);
        if secret && let Some(id) = message_id {
            delete(self.tg.as_ref(), chat, id).await;
        }
        let Some(step) = self.flow(account.id) else {
            if secret {
                send(self.tg.as_ref(), chat, &notice("🔒 That was a private key. I deleted it from the chat; never send one unasked. To add a wallet by its key, open 👛 Wallets → 📲 Import.")).await;
            }
            return secret;
        };
        let kind = step.get("step").and_then(Value::as_str).unwrap_or("").to_string();
        let result = if secret && kind != "import" {
            Ok(notice("🔒 That was a private key. I deleted it from the chat. To add a wallet by its key, use 📲 Import."))
        } else {
            match kind.as_str() {
                "import" => self.finish_import(account, text).await,
                "rename" => self.finish_rename(account, step.get("address").and_then(Value::as_str).unwrap_or(""), text).await,
                "wd_to" => self.withdraw_to(account, text).await,
                "wd_amount" => self.withdraw_amount(account, step.get("to").and_then(Value::as_str).unwrap_or(""), lamports_of(text)).await,
                "remove" => self.finish_remove(account, step.get("address").and_then(Value::as_str).unwrap_or(""), text).await,
                // Waiting on a button (the withdrawal's Send), not on text.
                _ => return false,
            }
        };
        let card = result.unwrap_or_else(|error| notice(format!("Something went wrong: {}", esc(&error.to_string()))));
        // The answer replaces the question in place, and the typed line goes, as with the menu's prompts.
        let place = step.get("where").and_then(Value::as_array).and_then(|p| Some((p.first()?.as_i64()?, p.get(1)?.as_i64()?)));
        match place {
            Some((at_chat, at_message)) if edit(self.tg.as_ref(), at_chat, at_message, &card).await => {
                if !secret && let Some(id) = message_id {
                    delete(self.tg.as_ref(), chat, id).await;
                }
            }
            _ => {
                if let Some(sent) = send(self.tg.as_ref(), chat, &card).await {
                    self.place_flow(account.id, chat, sent);
                }
            }
        }
        true
    }

    // ---- the panel ----

    pub async fn wallets_panel(&self, account: &Account) -> StoreResult<Card> {
        let book = self.wallet_book(account.id).await?;
        let provider = self.keys().map(|k| k.name()).unwrap_or("none");
        if book.wallets.is_empty() {
            return Ok(Card {
                ephemeral: false,
                text: format!(
                    "{}\nNo trading wallet yet. Paper copies need none; live copies trade from your active wallet.\n\n➕ <b>Create</b> makes a new one. 📲 <b>Import</b> adds one you have, by its private key.\n{}",
                    head("👛", "Wallets"),
                    hint(&format!("Keys are kept by the secrets manager ({provider}), never in the bot's database."))
                ),
                keyboard: vec![row(&[("➕ Create", "wl:create"), ("📲 Import", "wl:import")]), row(&[("« Back", "m:home")])],
            });
        }
        let mut balances = Vec::new();
        for wallet in &book.wallets {
            balances.push(balance(self.rpc.as_ref(), &wallet.address, Lane::Watch).await.ok());
        }
        let shown = |held: Option<u64>| held.map(sol).unwrap_or_else(|| "balance unknown".into());
        let mut lines = vec![head("👛", &format!("Wallets · {}/{MAX_WALLETS}", book.wallets.len()))];
        if let Some(active) = book.active() {
            let held = book.wallets.iter().position(|w| w.address == active.address).and_then(|i| balances[i]);
            lines.push(format!("Active: <b>{}</b> · {}", esc(&active.name), shown(held)));
            lines.push(format!("<code>{}</code>", esc(&active.address)));
        }
        lines.push(String::new());
        let last = book.wallets.len() - 1;
        for (i, wallet) in book.wallets.iter().enumerate() {
            let branch = if i == last { "└" } else { "├" };
            let mark = if book.active.as_deref() == Some(wallet.address.as_str()) { "✅" } else { "▫️" };
            lines.push(format!("{branch} {mark} <b>{}</b> · {} · <code>{}</code>", esc(&wallet.name), shown(balances[i]), esc(&short(&wallet.address))));
        }
        lines.push(String::new());
        lines.push(hint("Live copies trade from the active wallet. Tap an address to copy it."));
        Ok(Card {
            ephemeral: false,
            text: lines.join("\n"),
            keyboard: vec![
                row(&[("📥 Deposit", "wl:deposit"), ("💸 Withdraw", "wl:withdraw")]),
                row(&[("➕ Create", "wl:create"), ("📲 Import", "wl:import")]),
                row(&[("🔁 Switch", "wl:pick:use"), ("✏️ Rename", "wl:pick:ren")]),
                row(&[("🔑 Export key", "wl:pick:exp"), ("🗑 Remove", "wl:pick:rm")]),
                row(&[("« Back", "m:home"), ("🔄 Refresh", "wl:panel")]),
            ],
        })
    }

    /// A Wallets button. Returns the toast and the card to draw in place.
    pub(crate) async fn wallet_callback(self: &Arc<Self>, account: &Account, parts: &[&str]) -> (String, Option<Card>) {
        // A button press abandons any step that was waiting for typed input.
        if !matches!(parts, ["wdmax"] | ["wdgo"]) {
            self.clear_flow(account.id);
        }
        let result = match parts {
            ["panel"] => self.wallets_panel(account).await.map(|c| (String::new(), c)),
            ["create"] => self.create_wallet(account).await.map(|c| (String::new(), c)),
            ["import"] => self.start_import(account).await.map(|c| (String::new(), c)),
            ["deposit"] => self.deposit_card(account).await.map(|c| (String::new(), c)),
            ["withdraw"] => self.start_withdraw(account).await.map(|c| (String::new(), c)),
            ["wdmax"] => self.withdraw_max(account).await.map(|c| (String::new(), c)),
            ["wdgo"] => self.withdraw_send(account).await.map(|c| (String::new(), c)),
            ["pick", action] => self.pick(account, action).await.map(|c| (String::new(), c)),
            ["use", address] => self.switch_wallet(account, address).await,
            ["ren", address] => self.start_rename(account, address).await.map(|c| (String::new(), c)),
            ["exp", address] => self.export_key(account, address).await,
            ["rm", address] => self.start_remove(account, address).await.map(|c| (String::new(), c)),
            _ => Ok(("Unknown button.".to_string(), self.wallets_panel(account).await.ok().unwrap_or_default())),
        };
        match result {
            Ok((toast, card)) => (toast, Some(card)),
            Err(error) => (format!("Something went wrong: {error}"), None),
        }
    }

    /// With one wallet, the action goes straight to it; with more, a list to choose from.
    async fn pick(self: &Arc<Self>, account: &Account, action: &str) -> StoreResult<Card> {
        let book = self.wallet_book(account.id).await?;
        let verb = match action {
            "use" => "make active",
            "ren" => "rename",
            "exp" => "export the key of",
            "rm" => "remove",
            _ => return self.wallets_panel(account).await,
        };
        if book.wallets.is_empty() {
            return self.wallets_panel(account).await;
        }
        if book.wallets.len() == 1 && action != "use" {
            let address = book.wallets[0].address.clone();
            return Ok(match action {
                "ren" => self.start_rename(account, &address).await?,
                "rm" => self.start_remove(account, &address).await?,
                _ => self.export_key(account, &address).await?.1,
            });
        }
        let mut keyboard: Vec<Vec<Button>> = book
            .wallets
            .iter()
            .map(|w| {
                let mark = if book.active.as_deref() == Some(w.address.as_str()) { "✅ " } else { "" };
                vec![Button::callback(format!("{mark}{} · {}", w.name, short(&w.address)), format!("wl:{action}:{}", w.address))]
            })
            .collect();
        keyboard.push(back_row());
        Ok(Card { ephemeral: false, text: format!("Which wallet do you want to {verb}?"), keyboard })
    }

    // ---- create and import ----

    pub(crate) async fn create_wallet(self: &Arc<Self>, account: &Account) -> StoreResult<Card> {
        let mut book = self.wallet_book(account.id).await?;
        if book.wallets.len() >= MAX_WALLETS {
            return Ok(notice(format!("You have {MAX_WALLETS} wallets, the most allowed. Remove one first.")));
        }
        let Some(keys) = self.keys() else { return Ok(notice("No key provider is configured on the server, so no wallet can be made.")) };
        if !keys.can_store() {
            return Ok(notice(
                "This server's key provider cannot store a new key safely, so the bot will not make one: a key kept only in memory would be lost, with its funds, at the next restart. An admin sets up Doppler (DOPPLER_WRITE_TOKEN) to fix this.",
            ));
        }
        let key = match Keypair::generate() {
            Ok(key) => key,
            Err(error) => return Ok(notice(format!("Could not make a key: {}.", esc(&error.to_string())))),
        };
        let reference = Self::next_ref(account.id, &mut book);
        // The key is stored first. Only when that succeeded is the wallet recorded and shown.
        if let Err(error) = keys.put(&reference, &key.secret_base58()).await {
            return Ok(notice(format!("The key could not be stored, so no wallet was made: {}.", esc(&error))));
        }
        let name = Self::next_name(&book);
        let wallet = OwnWallet { address: key.address(), secret_ref: reference, name: name.clone(), origin: Origin::Created, exported: false };
        let book = self.add_wallet(account.id, book, wallet).await?;
        let active = if book.active.as_deref() == Some(key.address().as_str()) { " It is your active wallet." } else { " 🔁 Switch makes it active." };
        let mut card = self.wallets_panel(account).await?;
        card.text =
            format!("✅ <b>{name}</b> made.{active}\n<code>{}</code>\nIts key is in the secrets manager only. 🔑 Export key shows it once, so you can keep a copy.\n\n{}", key.address(), card.text);
        Ok(card)
    }

    /// `/usewallet NAME`: a key the user put in the secrets manager under NAME.
    pub(crate) async fn use_secret(&self, account: &Account, reference: Option<&str>) -> StoreResult<Card> {
        let Some(reference) = reference.filter(|r| valid_reference(r)) else {
            return Ok(Card::text("Usage: <code>/usewallet NAME</code>, where NAME is the secret's name: capitals, digits and underscores."));
        };
        let book = self.wallet_book(account.id).await?;
        if book.wallets.iter().any(|w| w.secret_ref == reference) {
            return Ok(notice("That secret is already one of your wallets."));
        }
        if self.wallet_taken("", Some(reference)).await?.is_some_and(|owner| owner != account.id) {
            return Ok(Card::text("That secret is already someone else's trading wallet."));
        }
        if book.wallets.len() >= MAX_WALLETS {
            return Ok(notice(format!("You have {MAX_WALLETS} wallets, the most allowed. Remove one first.")));
        }
        let Some(keys) = self.keys() else { return Ok(Card::text("No key provider is configured.")) };
        let secret = match keys.reveal(reference).await {
            Ok(secret) => secret,
            Err(error) => return Ok(Card::text(format!("Could not read that secret: {}.", esc(&error)))),
        };
        let key = match Keypair::from_secret(&secret) {
            Ok(key) => key,
            Err(error) => return Ok(Card::text(format!("That secret is not a Solana key: {}.", esc(&error.to_string())))),
        };
        if book.find(&key.address()).is_some() {
            return Ok(notice("That wallet is already in your list."));
        }
        let name = Self::next_name(&book);
        let mut book = book;
        // `/usewallet` always made the wallet the one copies trade from, unless
        // live positions are open in the current one.
        if self.open_live_positions(account.id).await? == 0 {
            book.active = Some(key.address());
        }
        let book = self.add_wallet(account.id, book, OwnWallet { address: key.address(), secret_ref: reference.to_string(), name, origin: Origin::Linked, exported: false }).await?;
        let mut card = self.wallets_panel(account).await?;
        card.text = format!(
            "Trading wallet set to <code>{}</code> ({} wallets).

{}",
            key.address(),
            book.wallets.len(),
            card.text
        );
        Ok(card)
    }

    async fn start_import(&self, account: &Account) -> StoreResult<Card> {
        let book = self.wallet_book(account.id).await?;
        if book.wallets.len() >= MAX_WALLETS {
            return Ok(notice(format!("You have {MAX_WALLETS} wallets, the most allowed. Remove one first.")));
        }
        if !self.keys().is_some_and(|k| k.can_store()) {
            return Ok(notice("This server's key provider cannot store keys, so nothing can be imported. An admin sets up Doppler (DOPPLER_WRITE_TOKEN) to fix this."));
        }
        self.set_flow(account.id, json!({ "step": "import" }));
        Ok(Card {
            ephemeral: false,
            text: "📲 <b>Import a wallet</b>\n\nSend its private key as your next message: base58 (as Phantom and Solflare export it) or a list of 64 numbers.\n\nI delete your message the moment it arrives and keep the key in the secrets manager, never in the bot's database.".into(),
            keyboard: vec![row(&[("✖ Cancel", "wl:panel")])],
        })
    }

    async fn finish_import(self: &Arc<Self>, account: &Account, text: &str) -> StoreResult<Card> {
        let key = match Keypair::from_secret(text) {
            Ok(key) if looks_like_secret(text) => key,
            _ => {
                return Ok(Card {
                    ephemeral: false,
                    text: "That is not a private key. Send the full key (base58, or 64 numbers in brackets), or tap Cancel.".into(),
                    keyboard: vec![row(&[("✖ Cancel", "wl:panel")])],
                });
            }
        };
        self.clear_flow(account.id);
        let address = key.address();
        let mut book = self.wallet_book(account.id).await?;
        if book.find(&address).is_some() {
            return Ok(notice(format!("<code>{}</code> is already one of your wallets.", esc(&address))));
        }
        if self.wallet_taken(&address, None).await?.is_some() {
            return Ok(notice("That wallet already belongs to another user of this bot."));
        }
        if book.wallets.len() >= MAX_WALLETS {
            return Ok(notice(format!("You have {MAX_WALLETS} wallets, the most allowed. Remove one first.")));
        }
        let Some(keys) = self.keys() else { return Ok(notice("No key provider is configured.")) };
        let reference = Self::next_ref(account.id, &mut book);
        if let Err(error) = keys.put(&reference, &key.secret_base58()).await {
            return Ok(notice(format!("The key could not be stored, so nothing was imported: {}.", esc(&error))));
        }
        let name = Self::next_name(&book);
        self.add_wallet(account.id, book, OwnWallet { address: address.clone(), secret_ref: reference, name: name.clone(), origin: Origin::Imported, exported: false }).await?;
        log::info!("{} imported wallet {address}", account.id);
        let mut card = self.wallets_panel(account).await?;
        card.text = format!("✅ Imported as <b>{name}</b>. Your message with the key was deleted.\n\n{}", card.text);
        Ok(card)
    }

    // ---- switch, rename, export ----

    async fn switch_wallet(&self, account: &Account, address: &str) -> StoreResult<(String, Card)> {
        let mut book = self.wallet_book(account.id).await?;
        let Some(wallet) = book.find(address).cloned() else { return Ok(("That wallet is gone.".into(), self.wallets_panel(account).await?)) };
        if book.active.as_deref() == Some(address) {
            return Ok((format!("{} is already active.", wallet.name), self.wallets_panel(account).await?));
        }
        let open = self.open_live_positions(account.id).await?;
        if open > 0 {
            return Ok((
                String::new(),
                notice(format!(
                    "You have {open} open live position(s) bought from the active wallet. Close them (/positions) before switching, so their sells come from the wallet that holds the tokens."
                )),
            ));
        }
        book.active = Some(address.to_string());
        self.save_book(account.id, &book).await?;
        Ok((format!("{} is active now.", wallet.name), self.wallets_panel(account).await?))
    }

    async fn start_rename(&self, account: &Account, address: &str) -> StoreResult<Card> {
        let book = self.wallet_book(account.id).await?;
        let Some(wallet) = book.find(address) else { return self.wallets_panel(account).await };
        self.set_flow(account.id, json!({ "step": "rename", "address": address }));
        Ok(Card { ephemeral: false, text: format!("✏️ Send a new name for <b>{}</b> (up to {NAME_MAX} characters).", esc(&wallet.name)), keyboard: vec![row(&[("✖ Cancel", "wl:panel")])] })
    }

    async fn finish_rename(&self, account: &Account, address: &str, text: &str) -> StoreResult<Card> {
        let name: String = text.trim().chars().filter(|c| !c.is_control()).take(NAME_MAX).collect();
        if name.is_empty() {
            return Ok(Card { ephemeral: false, text: "Send a name with at least one letter, or tap Cancel.".into(), keyboard: vec![row(&[("✖ Cancel", "wl:panel")])] });
        }
        self.clear_flow(account.id);
        let mut book = self.wallet_book(account.id).await?;
        let Some(wallet) = book.wallets.iter_mut().find(|w| w.address == address) else { return self.wallets_panel(account).await };
        wallet.name = name;
        self.save_book(account.id, &book).await?;
        self.wallets_panel(account).await
    }

    /// Sends the key in a message of its own that deletes itself.
    async fn export_key(self: &Arc<Self>, account: &Account, address: &str) -> StoreResult<(String, Card)> {
        let mut book = self.wallet_book(account.id).await?;
        let Some(wallet) = book.find(address).cloned() else { return Ok(("That wallet is gone.".into(), self.wallets_panel(account).await?)) };
        let Some(keys) = self.keys() else { return Ok((String::new(), notice("No key provider is configured."))) };
        let secret = match keys.reveal(&wallet.secret_ref).await {
            Ok(secret) => secret,
            Err(error) => return Ok((String::new(), notice(format!("Could not read the key: {}.", esc(&error))))),
        };
        // Exported as base58 of 64 bytes, which every wallet app imports.
        let secret = Keypair::from_secret(&secret).map(|k| k.secret_base58()).unwrap_or(secret);
        let text = format!(
            "🔑 <b>{}</b> private key\n<tg-spoiler><code>{}</code></tg-spoiler>\n\nTap to reveal, then copy. Anyone with this key owns the wallet. This message deletes itself in {EXPORT_SECONDS} seconds.",
            esc(&wallet.name),
            esc(&secret)
        );
        let chat = account.id;
        if let Some(message_id) = send(self.tg.as_ref(), chat, &Card::text(text)).await {
            let app = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(EXPORT_SECONDS)).await;
                delete(app.tg.as_ref(), chat, message_id).await;
            });
        }
        if let Some(w) = book.wallets.iter_mut().find(|w| w.address == address) {
            w.exported = true;
        }
        self.save_book(account.id, &book).await?;
        log::info!("{} exported the key of {address}", account.id);
        Ok(("Key sent below.".into(), self.wallets_panel(account).await?))
    }

    // ---- remove ----

    async fn start_remove(&self, account: &Account, address: &str) -> StoreResult<Card> {
        let book = self.wallet_book(account.id).await?;
        let Some(wallet) = book.find(address).cloned() else { return self.wallets_panel(account).await };
        let active = book.active.as_deref() == Some(address);
        if active {
            let open = self.open_live_positions(account.id).await?;
            if open > 0 {
                return Ok(notice(format!("{} is the active wallet and has {open} open live position(s). Close them (/positions) first.", esc(&wallet.name))));
            }
        }
        let held = balance(self.rpc.as_ref(), address, Lane::Watch).await.ok();
        // A key the bot made exists nowhere else: with money in it, it is not deleted unseen.
        if wallet.origin == Origin::Created && !wallet.exported && held != Some(0) {
            return Ok(notice(format!(
                "<b>{}</b> holds {} and its key exists only in the secrets manager. Withdraw the SOL or 🔑 Export the key first, or the money is lost.",
                esc(&wallet.name),
                held.map(sol).unwrap_or_else(|| "an unknown balance".into())
            )));
        }
        self.set_flow(account.id, json!({ "step": "remove", "address": address }));
        let what = match wallet.origin {
            Origin::Linked => "The bot forgets it. The secret you stored yourself stays in the secrets manager.",
            _ => "Its key is deleted from the secrets manager for good.",
        };
        let money = match held {
            Some(0) => String::new(),
            Some(lamports) => format!("\n⚠️ It still holds <b>{}</b>. Make sure you have its key.", sol(lamports)),
            None => "\n⚠️ Its balance could not be read.".into(),
        };
        Ok(Card {
            ephemeral: false,
            text: format!("🗑 <b>Remove {}</b>\n<code>{}</code>\n{what}{money}\n\nType <code>delete</code> to confirm.", esc(&wallet.name), esc(address)),
            keyboard: vec![row(&[("✖ Cancel", "wl:panel")])],
        })
    }

    async fn finish_remove(&self, account: &Account, address: &str, text: &str) -> StoreResult<Card> {
        if !text.trim().eq_ignore_ascii_case("delete") {
            return Ok(Card { ephemeral: false, text: "Not removed. Type <code>delete</code> to confirm, or tap Cancel.".into(), keyboard: vec![row(&[("✖ Cancel", "wl:panel")])] });
        }
        self.clear_flow(account.id);
        let mut book = self.wallet_book(account.id).await?;
        let Some(wallet) = book.find(address).cloned() else { return self.wallets_panel(account).await };
        if wallet.origin != Origin::Linked {
            let Some(keys) = self.keys() else { return Ok(notice("No key provider is configured, so the key could not be deleted. Nothing was removed.")) };
            if let Err(error) = keys.delete(&wallet.secret_ref).await {
                return Ok(notice(format!("The key could not be deleted ({}). Nothing was removed.", esc(&error))));
            }
        }
        book.wallets.retain(|w| w.address != address);
        if book.active.as_deref() == Some(address) {
            book.active = book.wallets.first().map(|w| w.address.clone());
        }
        self.save_book(account.id, &book).await?;
        log::info!("{} removed wallet {address}", account.id);
        let mut card = self.wallets_panel(account).await?;
        card.text = format!("🗑 <b>{}</b> removed.\n\n{}", esc(&wallet.name), card.text);
        Ok(card)
    }

    // ---- deposit and withdraw (the active wallet) ----

    async fn deposit_card(&self, account: &Account) -> StoreResult<Card> {
        let book = self.wallet_book(account.id).await?;
        let Some(active) = book.active() else { return self.wallets_panel(account).await };
        let held = balance(self.rpc.as_ref(), &active.address, Lane::Watch).await.map(sol).unwrap_or_else(|_| "unknown".into());
        Ok(Card {
            ephemeral: false,
            text: format!(
                "📥 <b>Deposit to {}</b>\n\nSend SOL on Solana to:\n<code>{}</code>\n(tap to copy)\n\nBalance: <b>{held}</b>\nFund it only with what you are willing to trade. {} stays in it on buys for fees.",
                esc(&active.name),
                esc(&active.address),
                sol(self.settings.sol_reserve_lamports)
            ),
            keyboard: vec![vec![Button::url("🔍 Solscan", format!("https://solscan.io/account/{}", active.address))], back_row()],
        })
    }

    async fn start_withdraw(&self, account: &Account) -> StoreResult<Card> {
        let book = self.wallet_book(account.id).await?;
        let Some(active) = book.active() else { return self.wallets_panel(account).await };
        let held = balance(self.rpc.as_ref(), &active.address, Lane::Copy).await.unwrap_or(0);
        if held <= BASE_FEE_LAMPORTS {
            return Ok(notice(format!("<b>{}</b> holds {}: nothing to withdraw.", esc(&active.name), sol(held))));
        }
        self.set_flow(account.id, json!({ "step": "wd_to" }));
        Ok(Card {
            ephemeral: false,
            text: format!("💸 <b>Withdraw from {}</b> ({})\n\nSend the Solana address to send SOL to.", esc(&active.name), sol(held)),
            keyboard: vec![row(&[("✖ Cancel", "wl:panel")])],
        })
    }

    async fn withdraw_to(&self, account: &Account, text: &str) -> StoreResult<Card> {
        let to = text.trim();
        let book = self.wallet_book(account.id).await?;
        let Some(active) = book.active() else { return self.wallets_panel(account).await };
        if !is_solana_address(to) {
            return Ok(Card { ephemeral: false, text: "That is not a Solana address. Send the address to withdraw to, or tap Cancel.".into(), keyboard: vec![row(&[("✖ Cancel", "wl:panel")])] });
        }
        if to == active.address {
            return Ok(Card { ephemeral: false, text: "That is the wallet itself. Send another address, or tap Cancel.".into(), keyboard: vec![row(&[("✖ Cancel", "wl:panel")])] });
        }
        self.set_flow(account.id, json!({ "step": "wd_amount", "to": to }));
        let held = balance(self.rpc.as_ref(), &active.address, Lane::Copy).await.unwrap_or(0);
        Ok(Card {
            ephemeral: false,
            text: format!("💸 To <code>{}</code>\n\nHow much? Send an amount in SOL, or tap Max ({}).", esc(to), exact(held.saturating_sub(BASE_FEE_LAMPORTS))),
            keyboard: vec![row(&[("Max", "wl:wdmax"), ("✖ Cancel", "wl:panel")])],
        })
    }

    async fn withdraw_max(&self, account: &Account) -> StoreResult<Card> {
        let Some(step) = self.flow(account.id).filter(|s| s.get("step").and_then(Value::as_str) == Some("wd_amount")) else {
            return Ok(notice("That withdrawal has expired. Start again with 💸 Withdraw."));
        };
        let to = step.get("to").and_then(Value::as_str).unwrap_or("").to_string();
        let book = self.wallet_book(account.id).await?;
        let Some(active) = book.active() else { return self.wallets_panel(account).await };
        let held = balance(self.rpc.as_ref(), &active.address, Lane::Copy).await.unwrap_or(0);
        self.withdraw_amount(account, &to, Some(held.saturating_sub(BASE_FEE_LAMPORTS))).await
    }

    /// Checks the amount and asks for a last confirmation.
    async fn withdraw_amount(&self, account: &Account, to: &str, lamports: Option<u64>) -> StoreResult<Card> {
        let retry = |text: String| Card { ephemeral: false, text, keyboard: vec![row(&[("Max", "wl:wdmax"), ("✖ Cancel", "wl:panel")])] };
        let Some(lamports) = lamports.filter(|l| *l > 0) else { return Ok(retry("Send an amount in SOL, like <code>0.5</code>, or tap Max.".into())) };
        let book = self.wallet_book(account.id).await?;
        let Some(active) = book.active() else { return self.wallets_panel(account).await };
        let held = match balance(self.rpc.as_ref(), &active.address, Lane::Copy).await {
            Ok(held) => held,
            Err(error) => return Ok(notice(format!("Could not read the balance ({}). Try again.", esc(&error.to_string())))),
        };
        let total = lamports.saturating_add(BASE_FEE_LAMPORTS);
        if total > held {
            return Ok(retry(format!("{} holds {}; {} plus the fee does not fit. Send a smaller amount, or tap Max.", esc(&active.name), sol(held), sol(lamports))));
        }
        let left = held - total;
        if left > 0 && left < RENT_EXEMPT_LAMPORTS {
            return Ok(retry(format!("That would leave {}, below the {} a Solana account must keep. Send all of it (Max), or leave at least that much.", sol(left), sol(RENT_EXEMPT_LAMPORTS))));
        }
        if lamports < RENT_EXEMPT_LAMPORTS && balance(self.rpc.as_ref(), to, Lane::Copy).await.unwrap_or(0) == 0 {
            return Ok(retry(format!("The destination is empty, and a new account needs at least {}. Send more.", sol(RENT_EXEMPT_LAMPORTS))));
        }
        self.set_flow(account.id, json!({ "step": "wd_confirm", "to": to, "lamports": lamports, "from": active.address }));
        Ok(Card {
            ephemeral: false,
            text: format!(
                "💸 <b>Confirm withdrawal</b>\n\nFrom: <b>{}</b> <code>{}</code>\nTo: <code>{}</code>\nAmount: <b>{}</b> (fee {})\n\nThis cannot be undone.",
                esc(&active.name),
                esc(&short(&active.address)),
                esc(to),
                exact(lamports),
                exact(BASE_FEE_LAMPORTS)
            ),
            keyboard: vec![row(&[("✅ Send", "wl:wdgo"), ("✖ Cancel", "wl:panel")])],
        })
    }

    async fn withdraw_send(&self, account: &Account) -> StoreResult<Card> {
        let Some(step) = self.flow(account.id).filter(|s| s.get("step").and_then(Value::as_str) == Some("wd_confirm")) else {
            return Ok(notice("That withdrawal has expired or was already sent. Start again with 💸 Withdraw."));
        };
        // One press sends once.
        self.clear_flow(account.id);
        let (Some(to), Some(lamports), Some(from)) = (step.get("to").and_then(Value::as_str), step.get("lamports").and_then(Value::as_u64), step.get("from").and_then(Value::as_str)) else {
            return Ok(notice("That withdrawal could not be read. Start again."));
        };
        let book = self.wallet_book(account.id).await?;
        let Some(wallet) = book.find(from).cloned() else { return Ok(notice("That wallet is gone.")) };
        let Some(keys) = self.keys() else { return Ok(notice("No key provider is configured.")) };
        let key = match keys.reveal(&wallet.secret_ref).await.map_err(|e| e.to_string()).and_then(|s| Keypair::from_secret(&s).map_err(|e| e.to_string())) {
            Ok(key) if key.address() == wallet.address => key,
            Ok(_) => return Ok(notice("The stored key does not match this wallet's address. Nothing was sent.")),
            Err(error) => return Ok(notice(format!("Could not read the key ({}). Nothing was sent.", esc(&error)))),
        };
        let blockhash = match self.rpc.raw("getLatestBlockhash", json!([{ "commitment": "confirmed" }]), Lane::Copy).await {
            Ok(result) => result.pointer("/value/blockhash").and_then(Value::as_str).map(str::to_string),
            Err(error) => return Ok(notice(format!("The RPC did not answer ({}). Nothing was sent.", esc(&error.to_string())))),
        };
        let Some(blockhash) = blockhash else { return Ok(notice("The RPC gave no blockhash. Nothing was sent.")) };
        let (bytes, signature) = match sol_transfer(&key, to, lamports, &blockhash) {
            Ok(signed) => signed,
            Err(error) => return Ok(notice(format!("Could not build the transfer: {}. Nothing was sent.", esc(&error.to_string())))),
        };
        let sent = self.rpc.raw("sendTransaction", json!([encode_base64(&bytes), { "encoding": "base64", "preflightCommitment": "confirmed" }]), Lane::Copy).await;
        if let Err(error) = sent {
            return Ok(notice(format!("The network refused the transfer: {}. Nothing was sent.", esc(&error.to_string()))));
        }
        log::info!("{} withdrew {lamports} lamports from {from} to {to}: {signature}", account.id);
        let mut confirmed = false;
        for _ in 0..4 {
            tokio::time::sleep(Duration::from_millis(1_500)).await;
            if let Ok(status) = self.rpc.raw("getSignatureStatuses", json!([[signature]]), Lane::Copy).await
                && status.pointer("/value/0/confirmationStatus").and_then(Value::as_str).is_some_and(|s| s == "confirmed" || s == "finalized")
            {
                confirmed = status.pointer("/value/0/err").is_none_or(Value::is_null);
                break;
            }
        }
        let state = if confirmed { "✅ Confirmed." } else { "Sent; not confirmed yet. Check it on Solscan in a minute." };
        Ok(Card {
            ephemeral: false,
            text: format!("💸 {} sent to <code>{}</code>\n{state}\n<code>{}</code>", exact(lamports), esc(to), esc(&signature)),
            keyboard: vec![vec![Button::url("🔍 Solscan", format!("https://solscan.io/tx/{signature}"))], back_row()],
        })
    }
}
