//! The forensics screens' handlers: each gathers a case from the store and
//! hands it to a renderer in `case.rs`, and each button of those screens is
//! answered here. Drawing a screen never reads the chain. Two buttons do,
//! Behaviour (a wallet's latest transactions) and Update (a deposit
//! address's payers): they run in the background and redraw the card they
//! were pressed on when done.
//!
//! A pasted wallet's scan finishes a minute or two after the paste. The card
//! the paste got is its anchor: `settle_anchor` notes the message, and the
//! scan redraws it with what it found (`refresh_anchor`), so one wallet keeps
//! one message. A pasted list of wallets gets one audit card, redrawn as
//! each scan lands.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::app::App;
use crate::bot::cards::addr_link;
use crate::bot::case::*;
use crate::bot::telegram::{Card, edit};
use crate::identity::remove::Removed;
use crate::model::*;
use crate::obs::budget::Lane;
use crate::store::StoreResult;
use crate::trail::dormant::DORMANT;
use crate::trail::history::{HISTORY_ATTEMPTS, counters};
use crate::trail::payers::{PAYERS, PayerBook, payers_of, sweep_address};
use crate::trail::unnamed::HELD;
use crate::trail::walk::SCAN_QUEUED;
use crate::trail::{PAID_ONCE, Sweep, UNNAMED};
use crate::util::{ago, esc, is_solana_address};

/// A pasted list is audited this many wallets at a time.
pub const BATCH_MAX: usize = 25;
/// `docs` kind of the card a scan will redraw: `{account}:{anchor}`.
const ANCHOR: &str = "anchor";
/// `docs` kind of an audit's wallets: `{account}:{id}`.
const BATCH: &str = "batch";
/// How long a card says its scan is coming.
const SCAN_PATIENCE_S: i64 = 2 * 3_600;
/// Findings listed on the card a scan or a reading lands on.
const FOUND_SHOWN: usize = 10;

/// What a held line is about: the address it links, or the line itself.
fn subject_of(line: &str) -> &str {
    line.split_once("href=\"").and_then(|(_, rest)| rest.split_once('"')).map(|(url, _)| url).unwrap_or(line)
}

/// The lines of what a reading found, as its card lists them: one for each
/// address, the latest (a wallet that was possible and is linked now is
/// listed as linked), the linked wallets first, then the possible ones,
/// then the questions.
fn found_lines(held: &crate::app::Held) -> Vec<&str> {
    let mut lines: Vec<&str> = Vec::new();
    for (line, _) in held.iter().rev() {
        if !lines.iter().any(|kept| subject_of(kept) == subject_of(line)) {
            lines.push(line);
        }
    }
    lines.reverse();
    lines.sort_by_key(|line| match line.chars().next() {
        Some('🔗') => 0,
        Some('🟡') => 1,
        Some('❓') => 2,
        _ => 3,
    });
    lines
}
/// The work a reading of a wallet's history sets off, by job kind.
const DEEP_KINDS: &[&str] = &["history", "inspect", "trace_back", "payers", "born", "review"];

/// What tracking an address came to.
pub enum Tracked {
    /// A labelled service: never tracked.
    Service(Label),
    /// Already a trader's wallet: now followed.
    Following(EntityId),
    /// Known, but not linked: possible, weak or ruled out.
    Known(Wallet),
    /// A new trader, started from this wallet.
    Started(Entity),
}

/// The wallets in a pasted message, when the message is nothing but
/// wallets (list numbers, bullets and commas aside). A question that names
/// two wallets is a question, not a list.
pub fn wallet_list(text: &str) -> Option<Vec<String>> {
    let mut found: Vec<String> = Vec::new();
    for token in text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';')) {
        let token = token.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        if token.is_empty() || token.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if !is_solana_address(token) {
            return None;
        }
        if !found.iter().any(|f| f == token) {
            found.push(token.to_string());
        }
    }
    (found.len() >= 2).then_some(found)
}

impl App {
    // ---- tracking ----

    /// Tracks an address as a new trader, or follows the trader it already
    /// belongs to. `batch` is the audit it was pasted in, if any: its scan
    /// redraws that card instead of the wallet's own.
    pub(crate) async fn track(self: &Arc<Self>, account: &Account, address: &str, label: &str, batch: Option<&str>) -> StoreResult<Tracked> {
        if let Some(label) = self.labels.get(address) {
            return Ok(Tracked::Service(label));
        }
        if let Some(existing) = self.store.wallet(address).await?
            && let Some(entity_id) = existing.entity_id
        {
            if existing.state != WalletState::Linked {
                return Ok(Tracked::Known(existing));
            }
            if self.follow_mode(account.id, entity_id).await? == FollowMode::Off {
                self.store.set_follow(account.id, entity_id, FollowMode::Cards).await?;
            }
            // A scan still running lands on the newest card about it.
            if batch.is_none() && self.store.doc(SCAN_QUEUED, address).await?.is_some() {
                self.pending_anchor.lock().insert(account.id, format!("e:{entity_id}"));
            }
            return Ok(Tracked::Following(entity_id));
        }
        let now = self.now();
        let label = label.trim();
        let label: String = if label.is_empty() { crate::util::short(address) } else { label.chars().take(40).collect() };
        let entity = self.store.create_entity(&label, account.id, now).await?;
        self.store
            .put_wallet(&Wallet {
                address: address.to_string(),
                entity_id: Some(entity.id),
                state: WalletState::Linked,
                score: 100,
                linked_by: Some(LinkedBy::Root),
                first_seen: now,
                last_signature: None,
            })
            .await?;
        self.store
            .add_evidence(&NewEvidence {
                wallet: address.to_string(),
                entity_id: entity.id,
                kind: "root".into(),
                family: "manual".into(),
                points: 100,
                signatures: Vec::new(),
                details: json!({ "by": account.id }),
                source: "admin".into(),
                observed_at: now,
            })
            .await?;
        self.store.set_follow(account.id, entity.id, FollowMode::Cards).await?;
        self.start_watching(address);
        // Who funded it: the start of its trail, and the trader's funding habit.
        self.enqueue("trace_back", address, Some(entity.id), json!({ "hops": 2 }), 20).await;
        // Where its money went: deposit addresses and the wallets that share them.
        if self.settings.scan_on_track {
            let anchor = match batch {
                Some(id) => format!("b:{id}"),
                None => format!("e:{}", entity.id),
            };
            self.store.put_doc(SCAN_QUEUED, address, &json!({ "at": now, "entity": entity.id }), now).await?;
            self.enqueue("walk", address, Some(entity.id), json!({ "scan": true, "chat": account.id, "anchor": anchor }), 60).await;
            if batch.is_none() {
                self.pending_anchor.lock().insert(account.id, anchor);
            }
        }
        log::info!("{} tracked {address} as {}", account.id, entity.tag());
        Ok(Tracked::Started(entity))
    }

    /// Several wallets pasted at once: each is tracked as one would be, and
    /// one audit card lists them all. Their scans redraw it as they land.
    pub(crate) async fn track_batch(self: &Arc<Self>, account: &Account, addresses: &[String]) -> StoreResult<Card> {
        let seq = self.batch_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let id = format!("{}{}", self.now() % 1_000_000, seq % 10);
        let list: Vec<String> = addresses.iter().take(BATCH_MAX).cloned().collect();
        for address in &list {
            self.track(account, address, "", Some(&id)).await?;
        }
        self.store.put_doc(BATCH, &format!("{}:{id}", account.id), &json!({ "addresses": list, "at": self.now() }), self.now()).await?;
        if self.settings.scan_on_track {
            self.pending_anchor.lock().insert(account.id, format!("b:{id}"));
        }
        let mut card = self.batch_page(account, &id).await?;
        if addresses.len() > BATCH_MAX {
            card.text = format!("{}\n{}", card.text, crate::bot::cards::hint(&format!("Only the first {BATCH_MAX} were taken: send the rest in another message.")));
        }
        Ok(card)
    }

    /// Notes the message a card about to be redrawn by a scan went out as.
    pub(crate) async fn settle_anchor(&self, account: AccountId, chat: i64, message_id: Option<i64>) {
        let Some(anchor) = self.pending_anchor.lock().remove(&account) else { return };
        let Some(message_id) = message_id else { return };
        let _ = self.store.put_doc(ANCHOR, &format!("{account}:{anchor}"), &json!({ "chat": chat, "message": message_id }), self.now()).await;
    }

    /// Redraws the card a scan's result was promised to, with what the scan
    /// turned up listed on it (`held`). On an audit's card the list is kept
    /// with the audit, each line under the trader it is about (`entity`),
    /// so later scans add to it. False when there is no card, or it could
    /// not be edited: the caller sends the result instead.
    pub(crate) async fn refresh_anchor(self: &Arc<Self>, account: AccountId, anchor: &str, entity: Option<EntityId>, held: &crate::app::Held) -> bool {
        self.redraw_anchor(account, anchor, entity, held, "✅ <b>Trail scanned.</b>", true).await
    }

    /// `refresh_anchor` with the banner's first words given. `keep` is
    /// whether an audit card keeps the lines for good: a progress redraw
    /// shows them without keeping them, so they are not listed twice.
    pub(crate) async fn redraw_anchor(self: &Arc<Self>, account: AccountId, anchor: &str, entity: Option<EntityId>, held: &crate::app::Held, title: &str, keep: bool) -> bool {
        let Ok(Some(doc)) = self.store.doc(ANCHOR, &format!("{account}:{anchor}")).await else { return false };
        let (Some(chat), Some(message)) = (doc.get("chat").and_then(Value::as_i64), doc.get("message").and_then(Value::as_i64)) else { return false };
        let Ok(Some(owner)) = self.store.account(account).await else { return false };
        let card = match anchor.split_once(':') {
            Some(("e", id)) => {
                let mut banner = title.to_string();
                if held.is_empty() {
                    banner.push_str(" Nothing new beyond what is below.");
                } else {
                    // A question about an address since set aside is not one any more.
                    let mut lines = Vec::new();
                    for line in found_lines(held) {
                        let stale = match (line.starts_with('❓'), subject_of(line).rsplit('/').next()) {
                            (true, Some(address)) => matches!(self.store.doc(HELD, address).await, Ok(None)),
                            _ => false,
                        };
                        if !stale {
                            lines.push(line);
                        }
                    }
                    if lines.is_empty() {
                        banner.push_str(" Nothing new beyond what is below.");
                    } else {
                        banner.push_str(" Found:");
                        for line in lines.iter().take(FOUND_SHOWN) {
                            banner.push_str(&format!("\n• {line}"));
                        }
                        if lines.len() > FOUND_SHOWN {
                            banner.push_str(&format!("\n{}", crate::bot::cards::hint(&format!("and {} more: see 🔗 Wallets and 🟡 To check", lines.len() - FOUND_SHOWN))));
                        }
                    }
                }
                self.trader_page(&owner, id.parse().unwrap_or(0), None, Some(banner)).await
            }
            Some(("b", id)) => {
                if !held.is_empty() && keep {
                    let key = format!("{account}:{id}");
                    let Ok(Some(mut audit)) = self.store.doc(BATCH, &key).await else { return false };
                    let who = entity.map(|e| format!("E#{e}: ")).unwrap_or_default();
                    let mut found: Vec<Value> = audit.get("found").and_then(Value::as_array).cloned().unwrap_or_default();
                    found.extend(held.iter().map(|(line, _)| json!(format!("{who}{line}"))));
                    audit["found"] = json!(found);
                    if self.store.put_doc(BATCH, &key, &audit, self.now()).await.is_err() {
                        return false;
                    }
                }
                self.batch_page(&owner, id).await
            }
            _ => return false,
        };
        match card {
            Ok(card) => edit(self.tg.as_ref(), chat, message, &card).await,
            Err(_) => false,
        }
    }

    // ---- pages ----

    /// Whether a pasted wallet's scan is still to land. A scan that has not
    /// landed in two hours is not waited on: its job gave up, or waits for
    /// tomorrow's allowance, and 🧭 Trail runs one by hand.
    async fn scanning(&self, wallet: &str) -> StoreResult<bool> {
        let queued = self.store.doc(SCAN_QUEUED, wallet).await?.and_then(|d| d.get("at").and_then(Value::as_i64));
        Ok(queued.is_some_and(|at| self.now() - at < SCAN_PATIENCE_S))
    }

    /// "Funded by …" for a wallet, from its traced first funder.
    async fn funder_line(&self, wallet: &str) -> Option<String> {
        let doc = self.store.doc("funder", wallet).await.ok().flatten()?;
        let Some(funder) = doc.get("funder").and_then(Value::as_str) else {
            return Some("First funds: out of reach (a long history)".to_string());
        };
        let raw = doc.get("lamports").and_then(Value::as_u64).unwrap_or(0);
        let paid = if doc.get("mint").and_then(Value::as_str).is_some() { money(0, raw) } else { money(raw, 0) };
        let when = doc.get("at").and_then(Value::as_i64).map(|at| format!(" · {} ago", ago(self.now() - at))).unwrap_or_default();
        let who = if let Some(exchange) = self.exchange_of(funder) {
            format!("<b>{}</b> (a withdrawal)", esc(&exchange_title(&exchange)))
        } else if let Some(label) = self.labels.get(funder) {
            format!("a service, {} ({})", addr_link(funder), esc(&label.name))
        } else if let Some(wallet) = self.store.wallet(funder).await.ok().flatten().filter(|w| w.state == WalletState::Linked) {
            format!("{} (E#{}'s)", addr_link(funder), wallet.entity_id.unwrap_or_default())
        } else {
            addr_link(funder)
        };
        Some(format!("Funded by {who} · {paid}{when}"))
    }

    /// A trader's deposit addresses, grouped by exchange, and how many were
    /// left out for having too many payers.
    pub(crate) async fn cashouts(&self, entity: EntityId) -> StoreResult<(Vec<Cashout>, usize)> {
        let mut groups: Vec<Cashout> = Vec::new();
        let mut shared = 0;
        for deposit in self.store.deposits_of(entity).await? {
            if deposit.status == DepositStatus::Rejected {
                // Addresses set aside as paid a single time are summed up on the Money page.
                shared += usize::from(deposit.exchange != PAID_ONCE);
                continue;
            }
            // One an admin removed is not this trader's: it is on no list.
            if deposit.status == DepositStatus::Removed {
                continue;
            }
            let book = self.payer_book(&deposit.address).await;
            let unnamed = deposit.exchange == UNNAMED;
            let held = if unnamed { self.store.doc(HELD, &deposit.address).await?.and_then(|d| d.get("service").and_then(Value::as_str).map(str::to_string)) } else { None };
            let hub = held.or_else(|| book.as_ref().and_then(|b| b.sweeps_to.clone()));
            let (lamports, usd_raw) = book.as_ref().map(PayerBook::total).unwrap_or((0, 0));
            let payers = book.as_ref().map(|b| b.payers.len()).filter(|n| *n > 0).unwrap_or(deposit.senders.max(0) as usize);
            let row = DepositRow { address: deposit.address.clone(), status: deposit.status, unnamed, payers, lamports, usd_raw };
            let exchange = exchange_title(&deposit.exchange);
            let key_hub = if unnamed { hub.clone() } else { None };
            match groups.iter_mut().find(|g| g.named == !unnamed && g.exchange == exchange && (!unnamed || g.hub == key_hub)) {
                Some(group) => {
                    group.deposits.push(row);
                    if group.hub.is_none() {
                        group.hub = hub;
                    }
                }
                None => groups.push(Cashout { exchange, hub, named: !unnamed, deposits: vec![row] }),
            }
        }
        let rank = |status: DepositStatus| match status {
            DepositStatus::Qualified => 0,
            DepositStatus::Unwatched => 1,
            DepositStatus::Pending => 2,
            DepositStatus::Rejected | DepositStatus::Removed => 3,
        };
        for group in &mut groups {
            group.deposits.sort_by_key(|d| (rank(d.status), std::cmp::Reverse(d.payers)));
        }
        groups.sort_by_key(|g| (!g.named, g.exchange.clone()));
        Ok((groups, shared))
    }

    /// Addresses a trader funded first that have not moved money yet.
    async fn unused_of(&self, entity: EntityId) -> StoreResult<Vec<UnusedRow>> {
        let mut rows = Vec::new();
        for (address, record) in self.store.docs(DORMANT, "", 5_000).await? {
            if record.get("entity").and_then(Value::as_i64) != Some(entity) {
                continue;
            }
            let amount = record.get("amount").and_then(Value::as_u64).unwrap_or(0);
            let dollars = record.get("mint").and_then(Value::as_str).is_some();
            rows.push(UnusedRow { address, lamports: if dollars { 0 } else { amount }, usd_raw: if dollars { amount } else { 0 }, at: record.get("at").and_then(Value::as_i64) });
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.at));
        Ok(rows)
    }

    /// The trader page: the case of one trader, as `account` sees it.
    pub(crate) async fn trader_page(&self, account: &Account, id: EntityId, from: Option<&str>, banner: Option<String>) -> StoreResult<Card> {
        let Some(entity) = self.store.entity(id).await? else { return Ok(Card::text(format!("There is no trader E#{id}."))) };
        let wallets = self.store.wallets_of(id).await?;
        let linked: Vec<&Wallet> = wallets.iter().filter(|w| w.state == WalletState::Linked).collect();
        let root = linked.iter().find(|w| w.linked_by == Some(LinkedBy::Root)).or_else(|| linked.first()).map(|w| w.address.clone());
        let (funder, scanning, scanned) = match &root {
            Some(root) => (self.funder_line(root).await, self.scanning(root).await?, self.store.doc("walk", root).await?.is_some()),
            None => (None, false, false),
        };
        let (cashouts, shared) = self.cashouts(id).await?;
        let reading = self.settings.ledger_max_txs > 0 && self.store.pending_jobs(id, &["history"], self.now() + SCAN_PATIENCE_S).await? > 0;
        let view = TraderView {
            reading,
            money: self.settings.ledger_max_txs > 0,
            follow: self.follow_mode(account.id, id).await?,
            linked: linked.len(),
            root,
            funder,
            cashouts,
            shared,
            scanned,
            scanning,
            to_check: wallets.iter().filter(|w| w.state == WalletState::Candidate).count(),
            unused: self.unused_of(id).await?.len(),
            last_trade: self.store.trades_of_entity(id, 1).await?.into_iter().next(),
            brain: self.brain().is_some(),
            is_admin: account.is_admin,
            banner,
            from: from.map(str::to_string),
            now: self.now(),
            entity,
        };
        Ok(trader_card(&view))
    }

    /// Money in & out: every counterparty of the trader's wallets whose
    /// history was read, with what each one is. Reads nothing from the chain.
    pub(crate) async fn money_page(&self, id: EntityId, banner: Option<String>) -> StoreResult<Card> {
        Ok(match self.money_view(id, banner).await? {
            Some(view) => money_card(&view),
            None => Card::text(format!("There is no trader E#{id}.")),
        })
    }

    /// One list of the Money page in full, a page of it.
    pub(crate) async fn money_list_page(&self, id: EntityId, list: MoneyList, page: usize) -> StoreResult<Card> {
        Ok(match self.money_view(id, None).await? {
            Some(view) if view.enabled && view.wallets_read > 0 => money_list_card(&view, list, page),
            Some(view) => money_card(&view),
            None => Card::text(format!("There is no trader E#{id}.")),
        })
    }

    /// Everyone a trader's wallets paid or were paid by over the history
    /// read so far, with what each one is. The Money page and the brain's
    /// `money` tool both read this.
    pub(crate) async fn money_view(&self, id: EntityId, banner: Option<String>) -> StoreResult<Option<MoneyView>> {
        let Some(entity) = self.store.entity(id).await? else { return Ok(None) };
        let ledgers = self.ledgers_of(id).await;
        let wallets: Vec<Wallet> = self.store.wallets_of(id).await?.into_iter().filter(|w| w.state == WalletState::Linked).collect();
        // The wallet the trader was started from is the page's subject, not a row on it.
        let root = wallets.iter().find(|w| w.linked_by == Some(LinkedBy::Root)).map(|w| w.address.clone());
        let linked: Vec<String> = wallets.into_iter().map(|w| w.address).collect();
        let mut rows = Vec::new();
        for counter in counters(&ledgers) {
            if (counter.sent_txs == 0 && counter.got_txs == 0) || root.as_deref() == Some(counter.who.as_str()) {
                continue;
            }
            let who = counter.who.as_str();
            let standing = if let Some(exchange) = self.exchange_of(who) {
                Party::Exchange(exchange_title(&exchange))
            } else if let Some(label) = self.labels.get(who) {
                Party::Service(label.name)
            } else if let Some(deposit) = self.store.deposit(who).await?.filter(|d| d.exchange != PAID_ONCE && d.status != DepositStatus::Removed) {
                Party::Deposit(exchange_title(&deposit.exchange), deposit.status)
            } else {
                match self.store.wallet(who).await? {
                    Some(w) if w.entity_id == Some(id) => match w.state {
                        WalletState::Linked => Party::Own,
                        WalletState::Candidate => Party::Possible(w.score),
                        WalletState::Rejected => Party::RuledOut,
                        WalletState::Seen => Party::Unknown,
                    },
                    Some(w) if w.state == WalletState::Linked => Party::Other(w.entity_id.unwrap_or_default()),
                    _ => Party::Unknown,
                }
            };
            rows.push(FlowRow {
                who: counter.who.clone(),
                standing,
                sent: (counter.sent.lamports, counter.sent.usd_raw, counter.sent_txs),
                got: (counter.got.lamports, counter.got.usd_raw, counter.got_txs),
                last: counter.last,
            });
        }
        // The trader's own wallets and its possible ones first, then by money moved (as `counters` has them).
        rows.sort_by_key(|row| match row.standing {
            Party::Own => 0,
            Party::Possible(_) => 1,
            _ => 2,
        });
        let one_times = self.one_times_of(id).await.into_iter().map(|o| OneTimeRow { service: o.service, count: o.count, lamports: o.amount.lamports, usd_raw: o.amount.usd_raw }).collect();
        let started: Vec<&crate::trail::history::Ledger> = ledgers.iter().filter(|l| l.read > 0 || l.done).collect();
        // A scan under way reads the history when it ends: nothing to press meanwhile.
        let kinds: &[&str] = if ledgers.is_empty() { &["history", "walk"] } else { &["history"] };
        let view = MoneyView {
            enabled: self.settings.ledger_max_txs > 0,
            wallets_read: started.len(),
            wallets_linked: linked.len(),
            read: ledgers.iter().map(|l| l.read).sum(),
            reading: self.store.pending_jobs(id, kinds, self.now() + SCAN_PATIENCE_S).await? > 0,
            whole: !started.is_empty() && started.iter().all(|l| l.whole),
            wallets_whole: started.iter().filter(|l| l.whole).count(),
            oldest_at: ledgers.iter().filter_map(|l| l.oldest_at).min(),
            rows,
            one_times,
            banner,
            now: self.now(),
            entity,
        };
        Ok(Some(view))
    }

    /// 📖 Read / 🔄 Update on the Money page: reads the history of the
    /// trader's wallets (again, from the top, when already read) and redraws
    /// the page pressed on when everything it set off has run.
    pub(crate) async fn read_money(self: &Arc<Self>, id: EntityId, chat: i64, message_id: i64) -> StoreResult<String> {
        if self.settings.ledger_max_txs == 0 {
            return Ok("Reading whole histories is switched off here.".to_string());
        }
        let mut wallets: Vec<Wallet> = self.store.wallets_of(id).await?.into_iter().filter(|w| w.state == WalletState::Linked).collect();
        wallets.sort_by_key(|w| (w.linked_by != Some(LinkedBy::Root), w.first_seen));
        let mut started = 0;
        for (index, wallet) in wallets.iter().take(self.settings.ledger_wallets).enumerate() {
            // The first wallet's job carries the card to redraw.
            let extra = if index == 0 { json!({ "chat": chat, "anchor": format!("m:{message_id}") }) } else { json!({}) };
            if self.refresh_history(&wallet.address, id, extra).await {
                started += 1;
            }
        }
        Ok(if started > 0 { "Reading: this page updates when it is done.".to_string() } else { "Already reading: this page updates when it is done.".to_string() })
    }

    /// The end of a deep reading: once everything it queued for the trader
    /// has run, the card that promised the result is redrawn with what was
    /// found, and alerts stop being held for it. While work remains, the
    /// card is redrawn now and then with what was found so far.
    pub(crate) async fn job_deep_done(self: &Arc<Self>, job: &Job) -> crate::trail::JobResult {
        use crate::trail::JobEnd;
        let Some(entity) = job.entity_id else { return Ok(JobEnd::Done) };
        let Some(chat) = job.payload.get("chat").and_then(Value::as_i64) else { return Ok(JobEnd::Done) };
        let anchor = job.payload.get("anchor").and_then(Value::as_str).unwrap_or_default().to_string();
        let pending = self.store.pending_jobs(entity, DEEP_KINDS, self.now() + 300).await?;
        let waiting = pending > 0 && job.attempts < HISTORY_ATTEMPTS - 2;
        if let Some(message) = anchor.strip_prefix("m:").and_then(|m| m.parse::<i64>().ok()) {
            // Asked for on the Money page: that page is the result.
            if waiting {
                return Ok(JobEnd::Later(20, job.payload.clone()));
            }
            if let Ok(card) = self.money_page(entity, Some("✅ <b>History read.</b>".to_string())).await {
                edit(self.tg.as_ref(), chat, message, &card).await;
            }
            return Ok(JobEnd::Done);
        }
        if waiting {
            // Show what has turned up since the card was last drawn.
            let found = self.quiet.lock().get(&(chat, entity)).cloned().unwrap_or_default();
            let shown = job.payload.get("shown").and_then(Value::as_u64).unwrap_or(0) as usize;
            let mut payload = job.payload.clone();
            if found.len() > shown && anchor.starts_with("e:") {
                self.redraw_anchor(chat, &anchor, Some(entity), &found, "⏳ <b>Reading its history.</b>", false).await;
                payload["shown"] = json!(found.len());
            }
            return Ok(JobEnd::Later(20, payload));
        }
        let held = self.quiet.lock().remove(&(chat, entity)).unwrap_or_default();
        if anchor.is_empty() || !self.redraw_anchor(chat, &anchor, Some(entity), &held, "✅ <b>History read.</b>", true).await {
            // No card to land on: nothing held is lost, it goes out as it would have.
            for (_, card) in &held {
                self.notifier.alert(chat, card).await;
            }
        }
        Ok(JobEnd::Done)
    }

    pub(crate) async fn cashouts_page(&self, account: &Account, id: EntityId) -> StoreResult<Card> {
        let Some(entity) = self.store.entity(id).await? else { return Ok(Card::text(format!("There is no trader E#{id}."))) };
        let (cashouts, shared) = self.cashouts(id).await?;
        Ok(cashouts_card(&entity, &cashouts, shared, account.is_admin))
    }

    /// A deposit address from its full form or the eight characters a `d` tag keeps.
    async fn resolve_deposit(&self, key: &str) -> StoreResult<Option<String>> {
        if is_solana_address(key) {
            return Ok(Some(key.to_string()));
        }
        if key.chars().count() < PREFIX {
            return Ok(None);
        }
        let found = self.store.docs(PAYERS, key, 2).await?;
        Ok(if found.len() == 1 { found.into_iter().next().map(|(address, _)| address) } else { None })
    }

    /// Where a wallet stands, as a deposit screen shows a payer.
    async fn standing(&self, wallet: &str, owner: Option<EntityId>) -> StoreResult<Standing> {
        if let Some(label) = self.labels.get(wallet) {
            return Ok(Standing::Service(if label.class == LabelClass::CexHot { exchange_title(&label.name) } else { label.name }));
        }
        Ok(match self.store.wallet(wallet).await? {
            Some(w) => match (w.state, w.entity_id) {
                (WalletState::Linked, Some(e)) if Some(e) == owner => Standing::Theirs,
                (WalletState::Linked, Some(e)) => Standing::Other(e),
                (WalletState::Candidate, Some(e)) => Standing::Possible(e, w.score),
                (WalletState::Rejected, Some(e)) => Standing::RuledOut(e),
                (WalletState::Seen, Some(e)) => Standing::Weak(e, w.score),
                _ => Standing::Unknown,
            },
            None => Standing::Unknown,
        })
    }

    /// A deposit address and everyone who pays into it.
    pub(crate) async fn deposit_page(&self, account: &Account, key: &str, newest_first: bool, from: Option<&str>) -> StoreResult<Card> {
        let Some(address) = self.resolve_deposit(key).await? else { return Ok(Card::text("That deposit address is not known to the bot yet.")) };
        let record = self.store.deposit(&address).await?;
        let book = self.payer_book(&address).await;
        let held_for = self.store.doc(HELD, &address).await?.and_then(|d| d.get("service").and_then(Value::as_str).map(str::to_string));
        let exchange_name = record.as_ref().map(|r| r.exchange.clone()).or_else(|| book.as_ref().map(|b| b.exchange.clone())).unwrap_or_default();
        let book = match book {
            Some(book) => book,
            None => {
                // Kept, even empty, so a wallet opened from here can come back by its tag.
                self.record_payers(&address, &exchange_name, held_for.as_deref(), Vec::new()).await;
                PayerBook { exchange: exchange_name.clone(), ..PayerBook::default() }
            }
        };
        let entity = match &record {
            Some(r) => self.store.entity(r.entity_id).await?,
            None => None,
        };
        // The book's payers, and any wallet tied to the address by evidence the book has not seen.
        let mut payers = book.clone();
        if let Some(r) = &record {
            for row in self.store.evidence_of_entity(r.entity_id).await? {
                let here = ["deposit", "sink"].iter().any(|k| row.details.get(k).and_then(Value::as_str) == Some(address.as_str()));
                if here && !row.voided && !payers.payers.iter().any(|p| p.wallet == row.wallet) {
                    payers.payers.push(crate::trail::payers::Payer { wallet: row.wallet.clone(), txs: 1, ..Default::default() });
                }
            }
        }
        let owner = record.as_ref().map(|r| r.entity_id);
        // With a SOL price, SOL and dollars are ranked together in dollars.
        let price = self.sol_usd().await;
        let mut rows = Vec::new();
        for payer in payers.by_volume(price) {
            rows.push(PayerRow { standing: self.standing(&payer.wallet, owner).await?, born: self.born(&payer.wallet).await, payer: payer.clone() });
        }
        if newest_first {
            // The youngest wallet first; a busy one or one of unknown age last,
            // in volume order.
            let first_day = |r: &PayerRow| r.born.filter(|b| !b.full).and_then(|b| b.oldest);
            rows.sort_by(|a, b| match (first_day(a), first_day(b)) {
                (Some(x), Some(y)) => y.cmp(&x),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            });
        }
        let view = DepositView {
            exchange: exchange_title(&exchange_name),
            hub: held_for.clone().or(book.sweeps_to.clone()),
            record,
            entity,
            held_for,
            rows,
            newest_first,
            is_admin: account.is_admin,
            from: from.map(str::to_string),
            now: self.now(),
            address,
        };
        Ok(deposit_card(&view))
    }

    /// The question before a trader is removed: what goes with it.
    pub(crate) async fn remove_trader_page(&self, id: EntityId, from: Option<&str>) -> StoreResult<Card> {
        Ok(match self.removal_of(id).await? {
            Some(removal) => remove_trader_card(&removal, from),
            None => Card::text(format!("There is no trader E#{id}.")),
        })
    }

    /// Removes a trader in the background and rewrites the card it was
    /// confirmed on with what went.
    pub(crate) fn remove_trader(self: &Arc<Self>, id: EntityId, chat: i64, message_id: i64) {
        let app = self.clone();
        tokio::spawn(async move {
            let card = match app.remove_entity(id).await {
                Ok(Removed::Gone(removal)) => removed_trader_card(&removal),
                // A live copy opened since the question was asked.
                Ok(Removed::LiveOpen(removal)) => remove_trader_card(&removal, None),
                Ok(Removed::Missing) => Card::text(format!("There is no trader E#{id}.")),
                Err(error) => Card::text(format!("⚠️ E#{id} could not be removed: {}", esc(&error.to_string()))),
            };
            edit(app.tg.as_ref(), chat, message_id, &card).await;
        });
    }

    /// Reads a deposit address again (about 26 calls): who pays in now, and
    /// how much. In the background; the card it was asked from is redrawn.
    pub(crate) fn reread_deposit(self: &Arc<Self>, account: &Account, address: &str, chat: i64, message_id: i64) {
        let (app, account, address) = (self.clone(), account.clone(), address.to_string());
        tokio::spawn(async move {
            let problem = match app.sample_wallet(&address, 40, 25, None, Lane::Forensics).await {
                Ok(sample) => {
                    let known = app.store.deposit(&address).await.ok().flatten().map(|d| d.exchange).or(app.payer_book(&address).await.map(|b| b.exchange)).filter(|e| !e.is_empty());
                    let (exchange, sweeps_to) = match (known, app.sweep_target(&sample).await) {
                        (_, Some(Sweep::Unnamed(service))) => (UNNAMED.to_string(), Some(service)),
                        (Some(known), _) => (known, sweep_address(&sample)),
                        (None, Some(Sweep::Named(name))) => (name, sweep_address(&sample)),
                        (None, None) => (String::new(), sweep_address(&sample)),
                    };
                    let payers = payers_of(&sample);
                    let wallets: Vec<String> = payers.iter().map(|p| p.wallet.clone()).collect();
                    app.record_payers(&address, &exchange, sweeps_to.as_deref(), payers).await;
                    app.fill_born(&wallets, app.settings.deposit_max_senders + 2).await;
                    None
                }
                Err(error) => Some(error.to_string()),
            };
            if let Ok(mut card) = app.deposit_page(&account, &address, false, None).await {
                if let Some(problem) = problem {
                    card.text = format!("⚠️ Could not read it: {}\n\n{}", esc(&problem), card.text);
                }
                edit(app.tg.as_ref(), chat, message_id, &card).await;
            }
        });
    }

    /// Short names for addresses a screen mentions: an exchange, a deposit
    /// address, a trader's wallet.
    pub(crate) async fn names_for(&self, addresses: Vec<String>) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for address in addresses {
            if out.contains_key(&address) {
                continue;
            }
            let name = if let Some(label) = self.labels.get(&address) {
                if label.class == LabelClass::CexHot { exchange_title(&label.name) } else { label.name }
            } else if let Ok(Some(deposit)) = self.store.deposit(&address).await {
                format!("deposit at {}", exchange_title(&deposit.exchange))
            } else if let Ok(Some(wallet)) = self.store.wallet(&address).await
                && wallet.state == WalletState::Linked
            {
                format!("E#{}", wallet.entity_id.unwrap_or_default())
            } else {
                continue;
            };
            out.insert(address, name);
        }
        out
    }

    /// One wallet's card.
    pub(crate) async fn wallet_page(&self, account: &Account, address: &str, from: Option<&str>, banner: Option<String>) -> StoreResult<Card> {
        let wallet = self.store.wallet(address).await?;
        let owner = wallet.as_ref().and_then(|w| w.entity_id);
        let entity = match owner {
            Some(id) => self.store.entity(id).await?,
            None => None,
        };
        let deposit = self.store.deposit(address).await?.map(|d| {
            let exchange = exchange_title(&d.exchange);
            (d, exchange)
        });
        let mut evidence: Vec<Evidence> = self.store.evidence_of_wallet(address).await?.into_iter().filter(|e| !e.voided && Some(e.entity_id) == owner).collect();
        evidence.sort_by_key(|e| std::cmp::Reverse(e.points));
        let mut paid_into: Vec<(String, String)> = Vec::new();
        for row in &evidence {
            let Some(target) = ["deposit", "sink"].iter().find_map(|k| row.details.get(*k).and_then(Value::as_str)) else { continue };
            if paid_into.iter().any(|(d, _)| d == target) {
                continue;
            }
            let exchange = match row.details.get("exchange").and_then(Value::as_str) {
                Some(name) => exchange_title(name),
                None => match self.store.deposit(target).await? {
                    Some(d) => exchange_title(&d.exchange),
                    None => "a plain wallet".to_string(),
                },
            };
            paid_into.push((target.to_string(), exchange));
        }
        let profile = self.profile(address).await;
        let mentioned: Vec<String> = profile.iter().flat_map(|p| p.sends_to.iter().chain(p.paid_by.iter())).map(|(a, ..)| a.clone()).collect();
        let names = self.names_for(mentioned).await;
        let review = self.store.doc("casenote", address).await?.map(|note| {
            let verdict = note.get("verdict").and_then(Value::as_str).unwrap_or("?").to_string();
            let sure = note.get("confidence").and_then(Value::as_f64).unwrap_or(0.0) * 100.0;
            let first = note.get("reasons").and_then(Value::as_array).and_then(|r| r.first()).and_then(Value::as_str).map(|r| format!(" · {r}")).unwrap_or_default();
            format!("AI reviewer: {verdict}, {sure:.0}% sure{first}")
        });
        let view = WalletCardView {
            address: address.to_string(),
            wallet,
            entity,
            label: self.labels.get(address),
            deposit,
            evidence,
            paid_into,
            born: self.born(address).await,
            profile,
            names,
            review,
            is_admin: account.is_admin,
            reviewer: self.reviewer().is_some(),
            banner,
            from: from.map(str::to_string),
            now: self.now(),
        };
        Ok(wallet_card(&view))
    }

    /// Reads a wallet's latest transactions (about 16 calls) in the
    /// background, then redraws its card with what they say.
    pub(crate) fn read_behaviour(self: &Arc<Self>, account: &Account, address: &str, from: Option<&str>, chat: i64, message_id: i64) {
        let (app, account, address, from) = (self.clone(), account.clone(), address.to_string(), from.map(str::to_string));
        tokio::spawn(async move {
            let banner = match app.read_profile(&address).await {
                Ok(_) => None,
                Err(error) => Some(format!("⚠️ Could not read it: {}", esc(&error))),
            };
            if let Ok(card) = app.wallet_page(&account, &address, from.as_deref(), banner).await {
                edit(app.tg.as_ref(), chat, message_id, &card).await;
            }
        });
    }

    pub(crate) async fn history_page(&self, address: &str, from: Option<&str>) -> StoreResult<Card> {
        let trades = self.store.trades_of_wallet(address, 6).await?;
        let transfers: Vec<(Transfer, Option<Label>)> = self.store.transfers_of_wallet(address, 8).await?.into_iter().map(|t| (t.clone(), self.labels.get(&t.counterparty))).collect();
        Ok(history_card(address, &trades, &transfers, from, self.now()))
    }

    /// Possible wallets: one trader's, or everyone's.
    pub(crate) async fn to_check_page(&self, entity: Option<EntityId>, page: usize) -> StoreResult<Card> {
        let mut wallets: Vec<Wallet> = match entity {
            Some(id) => self.store.wallets_of(id).await?.into_iter().filter(|w| w.state == WalletState::Candidate).collect(),
            None => self.store.wallets_in_state(WalletState::Candidate).await?,
        };
        wallets.sort_by_key(|w| (std::cmp::Reverse(w.score), w.address.clone()));
        let mut owners: BTreeMap<EntityId, Option<Entity>> = BTreeMap::new();
        let mut rows = Vec::new();
        for wallet in wallets.into_iter().take(200) {
            let owner = match wallet.entity_id {
                Some(id) => {
                    if let std::collections::btree_map::Entry::Vacant(slot) = owners.entry(id) {
                        slot.insert(self.store.entity(id).await?);
                    }
                    owners.get(&id).cloned().flatten()
                }
                None => None,
            };
            let strongest = self.store.evidence_of_wallet(&wallet.address).await?.into_iter().filter(|e| !e.voided && Some(e.entity_id) == wallet.entity_id).max_by_key(|e| e.points);
            rows.push(CheckRow { why: strongest.map(|e| reason(&e.kind)), entity: owner, wallet });
        }
        let (title, unused) = match entity {
            Some(id) => (self.store.entity(id).await?, self.unused_of(id).await?),
            None => (None, Vec::new()),
        };
        if entity.is_some() && title.is_none() {
            return Ok(Card::text("There is no such trader."));
        }
        Ok(to_check_card(title.as_ref(), &rows, &unused, page, self.now()))
    }

    pub(crate) async fn wallets_page(&self, id: EntityId) -> StoreResult<Card> {
        let Some(entity) = self.store.entity(id).await? else { return Ok(Card::text(format!("There is no trader E#{id}."))) };
        Ok(wallets_list_card(&entity, &self.store.wallets_of(id).await?))
    }

    pub(crate) async fn trades_page(&self, id: EntityId) -> StoreResult<Card> {
        let Some(entity) = self.store.entity(id).await? else { return Ok(Card::text(format!("There is no trader E#{id}."))) };
        Ok(trades_card(&entity, &self.store.trades_of_entity(id, 8).await?, self.now()))
    }

    /// Busy addresses waiting for an exchange name, with their deposit addresses.
    pub(crate) async fn unnamed_page(&self) -> StoreResult<Card> {
        let mut rows: Vec<UnnamedRow> = Vec::new();
        for (_, record) in self.store.docs(HELD, "", 5_000).await? {
            let Some(service) = record.get("service").and_then(Value::as_str) else { continue };
            let entity = record.get("entity").and_then(Value::as_i64).unwrap_or_default();
            match rows.iter_mut().find(|r| r.service == service) {
                Some(row) => {
                    row.deposits += 1;
                    if !row.entities.contains(&entity) {
                        row.entities.push(entity);
                    }
                }
                None => rows.push(UnnamedRow { service: service.to_string(), deposits: 1, entities: vec![entity] }),
            }
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.deposits));
        Ok(unnamed_card(&rows))
    }

    /// The question "which exchange?" for a busy address, drawn in place.
    pub(crate) async fn name_page(&self, service: &str, from: Option<&str>) -> StoreResult<Card> {
        let asked = self.store.doc("labelask", service).await?;
        let held = self.store.docs(HELD, "", 5_000).await?.into_iter().find(|(_, r)| r.get("service").and_then(Value::as_str) == Some(service)).map(|(_, r)| r);
        let Some(record) = held.or(asked) else { return Ok(Card::text("Nothing is waiting on a name for that address any more.")) };
        let deposit = record.get("deposit").and_then(Value::as_str).unwrap_or_default().to_string();
        let entity = record.get("entity").and_then(Value::as_i64).unwrap_or_default();
        let label = self.store.entity(entity).await?.map(|e| e.label).unwrap_or_default();
        Ok(name_exchange_card(service, &deposit, entity, &label, from))
    }

    /// An audit card, from its wallets as the store has them now.
    pub(crate) async fn batch_page(&self, account: &Account, id: &str) -> StoreResult<Card> {
        let Some(doc) = self.store.doc(BATCH, &format!("{}:{id}", account.id)).await? else { return Ok(Card::text("That audit is gone. Paste the wallets again.")) };
        let started = doc.get("at").and_then(Value::as_i64).unwrap_or(0);
        let addresses: Vec<String> = doc.get("addresses").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
        let mut rows = Vec::new();
        for address in addresses {
            if let Some(label) = self.labels.get(&address) {
                let name = if label.class == LabelClass::CexHot { format!("{} hot wallet", exchange_title(&label.name)) } else { label.name };
                rows.push(BatchRow::Service { address, name });
                continue;
            }
            let Some(wallet) = self.store.wallet(&address).await? else {
                rows.push(BatchRow::Unknown { address });
                continue;
            };
            match (wallet.state, wallet.entity_id) {
                (WalletState::Linked, Some(id)) => {
                    let Some(entity) = self.store.entity(id).await? else { continue };
                    let (cashouts, _) = self.cashouts(id).await?;
                    let exchanges = cashouts
                        .iter()
                        .map(|c| {
                            let watched = c.deposits.iter().any(|d| d.status == DepositStatus::Qualified);
                            if c.named { format!("{}{}", c.exchange, if watched { " 👁" } else { "" }) } else { "❓".to_string() }
                        })
                        .collect();
                    let wallets = self.store.wallets_of(id).await?;
                    let to_check = wallets.iter().filter(|w| w.state == WalletState::Candidate).count();
                    rows.push(BatchRow::Trader {
                        root: wallet.linked_by == Some(LinkedBy::Root),
                        new: entity.created_at >= started && entity.created_by == account.id && wallet.linked_by == Some(LinkedBy::Root),
                        scanning: self.scanning(&address).await?,
                        linked: wallets.iter().filter(|w| w.state == WalletState::Linked).count(),
                        scanned: self.store.doc("walk", &address).await?.is_some(),
                        exchanges,
                        to_check,
                        entity,
                        address,
                    });
                }
                _ => rows.push(BatchRow::Wallet { address, wallet }),
            }
        }
        let found: Vec<String> = doc.get("found").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
        Ok(batch_card(id, &rows, &found))
    }

    // ---- buttons ----

    /// The forensics screens' buttons. `None` for data that is not theirs.
    /// Returns the toast, a card, and whether it replaces the message pressed on.
    pub(crate) async fn case_callback(self: &Arc<Self>, account: &Account, parts: &[&str], chat: Option<i64>, message_id: Option<i64>) -> Option<(String, Option<Card>, bool)> {
        let shown = |result: StoreResult<Card>| match result {
            Ok(card) => (String::new(), Some(card), true),
            Err(error) => (format!("Something went wrong: {error}"), None, false),
        };
        let id_of = |text: &str| text.trim_start_matches(['E', 'e']).trim_start_matches('#').parse::<EntityId>().ok().filter(|id| *id > 0);
        // A list's page, written counted from 1; none is the first.
        let page_of = |rest: &[&str]| rest.first().and_then(|number| number.parse::<usize>().ok()).unwrap_or(1).saturating_sub(1);
        Some(match parts {
            ["ev", id, rest @ ..] => match id_of(id) {
                Some(id) => shown(self.trader_page(account, id, rest.first().copied(), None).await),
                None => ("Unknown trader.".to_string(), None, false),
            },
            ["xc", id] => match id_of(id) {
                Some(id) => shown(self.cashouts_page(account, id).await),
                None => ("Unknown trader.".to_string(), None, false),
            },
            ["dp", key, sort, rest @ ..] => shown(self.deposit_page(account, key, *sort == "n", rest.first().copied()).await),
            // 🗑 Remove on a deposit address asks first: it undoes links.
            ["ua", address, rest @ ..] if is_solana_address(address) => {
                if !account.is_admin {
                    return Some(("🔒 Only an admin can change what is watched.".to_string(), None, false));
                }
                match self.store.deposit(address).await {
                    Ok(Some(deposit)) => match self.proofs_of_deposit(&deposit).await {
                        Ok(proofs) => (String::new(), Some(remove_deposit_card(address, deposit.entity_id, proofs.len(), rest.first().copied())), true),
                        Err(error) => (format!("Something went wrong: {error}"), None, false),
                    },
                    Ok(None) => ("That deposit address is not known to the bot.".to_string(), None, false),
                    Err(error) => (format!("Something went wrong: {error}"), None, false),
                }
            }
            // 🚫 Stop watching, 👁 Watch again / ↩️ Put back, and 🗑 Yes, remove it.
            ["uw" | "rw" | "ud", address, rest @ ..] if is_solana_address(address) => {
                if !account.is_admin {
                    return Some(("🔒 Only an admin can change what is watched.".to_string(), None, false));
                }
                let done = if parts[0] == "ud" { self.remove_deposit(address).await } else { self.set_watch(address, parts[0] == "rw").await };
                match done {
                    Ok(said) => {
                        let card = self.deposit_page(account, address, false, rest.first().copied()).await.ok().map(|mut card| {
                            card.text = format!("{}\n\n{}", esc(&said), card.text);
                            card
                        });
                        (said, card, true)
                    }
                    Err(error) => (format!("Something went wrong: {error}"), None, false),
                }
            }
            // 🗑 Remove on a trader asks first: nothing of it is kept.
            ["rq", id, rest @ ..] => {
                if !account.is_admin {
                    return Some(("🔒 Only an admin can remove a trader.".to_string(), None, false));
                }
                match id_of(id) {
                    Some(id) => shown(self.remove_trader_page(id, rest.first().copied()).await),
                    None => ("Unknown trader.".to_string(), None, false),
                }
            }
            // 🗑 Yes, remove it: in the background, since it waits for a job
            // that is running. The card says so, then says what went.
            ["rd", id] => {
                if !account.is_admin {
                    return Some(("🔒 Only an admin can remove a trader.".to_string(), None, false));
                }
                match (id_of(id), chat, message_id) {
                    (Some(id), Some(chat), Some(message_id)) => {
                        self.remove_trader(id, chat, message_id);
                        ("Removing it now.".to_string(), Some(Card::text(format!("⏳ Removing E#{id}. This card says when it is gone."))), true)
                    }
                    _ => ("Unknown trader.".to_string(), None, false),
                }
            }
            ["dr", address] if is_solana_address(address) => match (chat, message_id) {
                (Some(chat), Some(message_id)) => {
                    self.reread_deposit(account, address, chat, message_id);
                    ("Reading it now: this card updates in a moment.".to_string(), None, false)
                }
                _ => ("Unknown button.".to_string(), None, false),
            },
            ["tc", id, rest @ ..] => match id_of(id) {
                Some(id) => shown(self.to_check_page(Some(id), page_of(rest)).await),
                None => ("Unknown trader.".to_string(), None, false),
            },
            ["lw", id] => match id_of(id) {
                Some(id) => shown(self.wallets_page(id).await),
                None => ("Unknown trader.".to_string(), None, false),
            },
            ["tr", id] => match id_of(id) {
                Some(id) => shown(self.trades_page(id).await),
                None => ("Unknown trader.".to_string(), None, false),
            },
            ["mt", id] => match id_of(id) {
                Some(id) => shown(self.money_page(id, None).await),
                None => ("Unknown trader.".to_string(), None, false),
            },
            // One list of the Money page, and its page.
            ["mt", id, list, rest @ ..] => match (id_of(id), MoneyList::from_tag(list)) {
                (Some(id), Some(list)) => shown(self.money_list_page(id, list, page_of(rest)).await),
                _ => ("Unknown button.".to_string(), None, false),
            },
            ["mu", id] => match (id_of(id), chat, message_id) {
                (Some(id), Some(chat), Some(message_id)) => match self.read_money(id, chat, message_id).await {
                    Ok(said) => (said, self.money_page(id, Some("⏳ <b>Reading its history.</b> This page updates when it is done.".to_string())).await.ok(), true),
                    Err(error) => (format!("Something went wrong: {error}"), None, false),
                },
                _ => ("Unknown trader.".to_string(), None, false),
            },
            ["wc", address, rest @ ..] if is_solana_address(address) => shown(self.wallet_page(account, address, rest.first().copied(), None).await),
            ["wh", address, rest @ ..] if is_solana_address(address) => shown(self.history_page(address, rest.first().copied()).await),
            ["pf", address, rest @ ..] if is_solana_address(address) => match (chat, message_id) {
                (Some(chat), Some(message_id)) => {
                    let from = rest.first().copied();
                    self.read_behaviour(account, address, from, chat, message_id);
                    let banner = Some("⏳ Reading its latest transactions…".to_string());
                    shown(self.wallet_page(account, address, from, banner).await)
                }
                _ => ("Unknown button.".to_string(), None, false),
            },
            ["ok" | "no", address, rest @ ..] if is_solana_address(address) => {
                let from = rest.first().copied();
                let result = if parts[0] == "ok" { self.do_confirm(account, address).await } else { self.do_reject(account, address).await };
                match result {
                    Ok(said) if account.is_admin => {
                        let banner = Some(format!("{} {}", if parts[0] == "ok" { "✅" } else { "❌" }, esc(&said)));
                        (said, self.wallet_page(account, address, from, banner).await.ok(), true)
                    }
                    Ok(said) => (said, None, false),
                    Err(error) => (format!("Something went wrong: {error}"), None, false),
                }
            }
            ["la", service, rest @ ..] if is_solana_address(service) => shown(self.name_page(service, rest.first().copied()).await),
            ["bt", id] => shown(self.batch_page(account, id).await),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::wallet_list;

    #[test]
    fn a_list_is_only_wallets_and_a_question_is_not_a_list() {
        let a = "FwySUYJVsjuaRpPTEgqmDXnSQgTNFEnQxcxF42oaMcb4";
        let b = "ULwVZmCfFXz4AhuiPmwJgBt873EuSHNE3VjpmVoPsaa";
        assert_eq!(wallet_list(&format!("{a}\n{b}")), Some(vec![a.to_string(), b.to_string()]));
        assert_eq!(wallet_list(&format!("1. {a}\n2) {b},\n- {a}")), Some(vec![a.to_string(), b.to_string()]), "numbers, bullets and repeats aside");
        assert_eq!(wallet_list(&format!("is {a} the same trader as {b}?")), None);
        assert_eq!(wallet_list(a), None, "one wallet is a paste, not a list");
    }
}
