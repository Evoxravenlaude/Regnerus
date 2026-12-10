//! A wallet's whole history, not a sample of it.
//!
//! The scan made when a wallet is tracked looks at its last month. A
//! trader's other wallets are often older than that: funded a year ago,
//! paid back and forth since. So a tracked wallet's history is read in
//! full, a hundred transactions at a time, and every address it sent
//! money to or got money from is kept in a ledger with the totals each
//! way. Only plain sends are counted: a swap or a program call says
//! nothing about who owns the far end.
//!
//! When the reading is done the ledger is settled:
//!
//! - an address paid once that passed the money straight on is a one-time
//!   payment address. Three or more passing to the same place means that
//!   place hands out a new address per payment (a swap or payment service):
//!   they are summed up under it and never taken for wallets or exchange
//!   deposit addresses;
//! - the addresses the wallet paid get a closer look (`inspect`), the ones
//!   it paid most often first: a deposit address at a known exchange, a
//!   wallet whose first funds came from this trader, or neither;
//! - the wallets that paid it are traced back to their own first funder;
//! - money both ways between an address and the trader's wallets is
//!   evidence (`two_way`), measured over every wallet of the trader read
//!   so far, so a wallet funded by one of them that pays another counts.
//!
//! A wallet linked on what this finds is read the same way, so the family
//! grows a generation at a time, up to `LEDGER_WALLETS` wallets a trader.
//!
//! The same reader lists everyone who ever paid into a deposit address
//! (`payers`): the sample that found it holds only its latest payments.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures_util::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::payers::Payer;
use super::unnamed::{ASKED, HELD};
use super::walk::Amount;
use super::{JobEnd, JobError, JobResult, PAID_ONCE, is_dust};
use crate::app::App;
use crate::chain::solana::labels::LabelBook;
use crate::chain::solana::query::signatures_before;
use crate::chain::solana::rpc::{RpcError, SignatureInfo};
use crate::chain::solana::tx::{ParsedTx, USDC_MINT, USDT_MINT, extract_transfers, programs_of};
use crate::identity::Unique;
use crate::identity::score::kind;
use crate::model::*;
use crate::obs::budget::Lane;

/// `docs` kind of a wallet's ledger, keyed by the wallet.
pub const LEDGER: &str = "ledger";
/// `docs` kind of a deposit address's full payer reading, keyed by the address.
pub const DEPOSIT_LEDGER: &str = "depledger";
/// `docs` kind of a service that hands out one-time addresses: `{entity}:{service}`.
pub const ONE_TIME: &str = "onetime";
/// Signatures listed, and transactions read, per run.
pub const CHUNK: usize = 100;
/// Transactions of a chunk fetched at the same time. The RPC budget still
/// sets the pace; this only stops each one waiting for the one before.
const FETCH_AT_ONCE: usize = 6;
/// Runs one reading may take: enough for the largest history allowed, and waits.
pub const HISTORY_ATTEMPTS: i32 = 400;
/// One-off recipients checked per run for passing the money on...
const RELAY_CHUNK: usize = 20;
/// ...and per ledger, the newest first.
const RELAY_MAX: usize = 150;
/// One-time addresses passing to one place before that place is a
/// one-time-address service.
pub const ONE_TIME_MIN: usize = 3;
/// A one-time address has at most this many transactions: funded, emptied,
/// and perhaps closed.
const ONE_TIME_SIGNATURES: usize = 3;
/// Money both ways counts from this much each way: 0.01 SOL or $1.
const TWO_WAY_LAMPORTS: u64 = 10_000_000;
const TWO_WAY_USD_RAW: u64 = 1_000_000;
/// Senders traced back per ledger.
const TRACE_SENDERS: usize = 20;
/// A deposit address's history is read this far back for its payers.
const PAYERS_MAX_TXS: usize = 300;
/// One-time addresses listed under a service.
const ONE_TIME_LISTED: usize = 40;
/// Memo v1, which exchanges still attach to withdrawals, and Lighthouse,
/// the assertion some wallet apps wrap a send in. Neither moves money.
const WRAPPERS: &[&str] = &["Memo1UhkJRfHyvLMcVucJwxXeuD728EqVDDwQDxFMNo", "L2TExMFKdjpN9kozasaurPirfHy9P8sbXoAN1qA3S95"];

/// Whether a transaction is a plain send: transfers, and nothing else.
pub fn is_plain_send(tx: &ParsedTx) -> bool {
    programs_of(tx).iter().all(|program| WRAPPERS.contains(&program.as_str()))
}

fn is_money(mint: Option<&str>) -> bool {
    matches!(mint, None | Some(USDC_MINT | USDT_MINT))
}

/// Enough to count as money moved, not a test or a poisoner's dust.
pub fn is_real(amount: Amount) -> bool {
    amount.lamports >= TWO_WAY_LAMPORTS || amount.usd_raw >= TWO_WAY_USD_RAW
}

/// How one run of a reading ended.
enum Step {
    Finished,
    More,
    /// A failure: try again after this many seconds.
    Retry(i64),
}

/// One payment, kept as the place a closer look starts from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Payment {
    pub signature: String,
    pub at: Option<i64>,
    /// `None` is SOL.
    pub mint: Option<String>,
    pub raw: u64,
}

/// One counterparty of a wallet, over the history read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Party {
    pub who: String,
    /// SOL and dollars the wallet sent it, and in how many transactions.
    pub sent: Amount,
    pub sent_txs: u32,
    /// SOL and dollars it sent the wallet.
    pub got: Amount,
    pub got_txs: u32,
    /// Other tokens moved, counted: they have no common price.
    pub tokens_sent: u32,
    pub tokens_got: u32,
    pub first: Option<i64>,
    pub last: Option<i64>,
    /// The earliest payment the wallet made to it.
    pub first_sent: Option<Payment>,
    /// The earliest payment it made to the wallet.
    pub first_got: Option<Payment>,
    /// A closer look was queued, or it was settled another way.
    pub checked: bool,
    /// A one-time address of a service: summed up under the service, and
    /// not a counterparty in its own right.
    pub one_time: bool,
}

impl Party {
    /// Paid once, never paid back: what a one-time address looks like from here.
    pub fn one_off(&self) -> bool {
        self.sent_txs == 1 && self.got_txs == 0 && self.tokens_got == 0 && !self.sent.is_zero()
    }

    pub fn two_way(&self) -> bool {
        is_real(self.sent) && is_real(self.got)
    }
}

/// An address the wallet paid once that passed the money straight on.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Relay {
    pub address: String,
    /// Where it passed the money.
    pub to: String,
    pub amount: Amount,
    pub at: Option<i64>,
}

/// Everything read of one address's history.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ledger {
    pub wallet: String,
    pub entity: EntityId,
    pub started: i64,
    pub at: i64,
    /// Signatures listed and transactions read, all passes together.
    pub listed: usize,
    pub read: usize,
    /// Transactions read in this pass, against the limit.
    pub pass: usize,
    /// Reading goes on before this signature.
    pub cursor: Option<String>,
    /// The newest signature of the pass under way, and of the last pass
    /// finished: a later pass reads down to that one and stops.
    pub top: Option<String>,
    pub newest: Option<String>,
    pub until: Option<String>,
    pub oldest_at: Option<i64>,
    /// The reading is finished.
    pub done: bool,
    /// It reached the address's first transaction: nothing is older.
    pub whole: bool,
    /// What it found was acted on.
    pub settled: bool,
    /// Failed runs in a row.
    pub errors: u32,
    pub parties: Vec<Party>,
    pub relays: Vec<Relay>,
}

impl Ledger {
    pub fn start(wallet: &str, entity: EntityId, now: i64) -> Ledger {
        Ledger { wallet: wallet.to_string(), entity, started: now, at: now, ..Ledger::default() }
    }

    fn party(&mut self, who: &str) -> &mut Party {
        if let Some(index) = self.parties.iter().position(|p| p.who == who) {
            return &mut self.parties[index];
        }
        self.parties.push(Party { who: who.to_string(), ..Party::default() });
        self.parties.last_mut().expect("just pushed")
    }

    /// Counts what one transaction moved between the wallet and others.
    pub fn note(&mut self, tx: &ParsedTx, row: &SignatureInfo, labels: &LabelBook) {
        if !is_plain_send(tx) {
            return;
        }
        let at = tx.block_time.or(row.block_time);
        let wallet = self.wallet.clone();
        for transfer in extract_transfers(tx, &wallet) {
            let mint = transfer.mint.as_deref();
            if is_dust(mint, transfer.amount_raw) || labels.is_class(&transfer.counterparty, LabelClass::Tip) {
                continue;
            }
            let party = self.party(&transfer.counterparty);
            party.first = earlier(party.first, at);
            party.last = party.last.max(at);
            let payment = Payment { signature: row.signature.clone(), at, mint: transfer.mint.clone(), raw: transfer.amount_raw };
            match transfer.direction {
                Direction::Out if is_money(mint) => {
                    party.sent.add(mint, transfer.amount_raw);
                    party.sent_txs += 1;
                    if party.first_sent.as_ref().is_none_or(|known| at <= known.at) {
                        party.first_sent = Some(payment);
                    }
                }
                Direction::In if is_money(mint) => {
                    party.got.add(mint, transfer.amount_raw);
                    party.got_txs += 1;
                    if party.first_got.as_ref().is_none_or(|known| at <= known.at) {
                        party.first_got = Some(payment);
                    }
                }
                Direction::Out => party.tokens_sent += 1,
                Direction::In => party.tokens_got += 1,
            }
        }
    }

    /// Starts another pass from the top, down to where the last one began.
    pub fn top_up(&mut self) {
        self.until = self.newest.clone();
        self.cursor = None;
        self.top = None;
        self.pass = 0;
        self.done = false;
        self.settled = false;
        self.errors = 0;
    }

    fn finish(&mut self, whole: bool) {
        self.done = true;
        // A pass that stops where an earlier one began adds nothing older.
        if self.until.is_none() {
            self.whole = whole;
        }
        if let Some(top) = self.top.take() {
            self.newest = Some(top);
        }
        self.until = None;
    }
}

fn earlier(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// One counterparty of a trader: its ledgers added up, wallet by wallet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counter {
    pub who: String,
    /// What the trader's wallets sent it, and what it sent them.
    pub sent: Amount,
    pub sent_txs: u32,
    pub got: Amount,
    pub got_txs: u32,
    pub tokens_sent: u32,
    pub first: Option<i64>,
    pub last: Option<i64>,
    /// The trader's wallets it dealt with.
    pub with: Vec<String>,
    pub first_sent: Option<Payment>,
    pub first_got: Option<Payment>,
}

impl Counter {
    pub fn two_way(&self) -> bool {
        is_real(self.sent) && is_real(self.got)
    }
}

/// Every counterparty of the wallets read, added up: the most money first.
pub fn counters(ledgers: &[Ledger]) -> Vec<Counter> {
    let mut by: BTreeMap<&str, Counter> = BTreeMap::new();
    for ledger in ledgers {
        for party in ledger.parties.iter().filter(|p| !p.one_time) {
            let counter = by.entry(party.who.as_str()).or_insert_with(|| Counter { who: party.who.clone(), ..Counter::default() });
            counter.sent = counter.sent.plus(party.sent);
            counter.got = counter.got.plus(party.got);
            counter.sent_txs += party.sent_txs;
            counter.got_txs += party.got_txs;
            counter.tokens_sent += party.tokens_sent;
            counter.first = earlier(counter.first, party.first);
            counter.last = counter.last.max(party.last);
            if !counter.with.contains(&ledger.wallet) {
                counter.with.push(ledger.wallet.clone());
            }
            for (known, fresh) in [(&mut counter.first_sent, &party.first_sent), (&mut counter.first_got, &party.first_got)] {
                if let Some(fresh) = fresh
                    && known.as_ref().is_none_or(|k| fresh.at <= k.at)
                {
                    *known = Some(fresh.clone());
                }
            }
        }
    }
    let mut out: Vec<Counter> = by.into_values().collect();
    let weight = |c: &Counter| {
        let all = c.sent.plus(c.got);
        (all.lamports as u128) + (all.usd_raw as u128) * 5_000
    };
    out.sort_by(|a, b| weight(b).cmp(&weight(a)).then_with(|| a.who.cmp(&b.who)));
    out
}

/// A service that hands out a new address for every payment, and what one
/// trader paid through such addresses.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OneTime {
    pub service: String,
    pub entity: EntityId,
    pub count: usize,
    pub amount: Amount,
    pub first: Option<i64>,
    pub last: Option<i64>,
    /// The addresses paid, the newest first, up to a few dozen.
    pub addresses: Vec<String>,
}

impl App {
    /// A wallet's ledger as last kept, without reading the chain.
    pub async fn ledger(&self, wallet: &str) -> Option<Ledger> {
        self.store.doc(LEDGER, wallet).await.ok().flatten().and_then(|v| serde_json::from_value(v).ok())
    }

    async fn keep_ledger(&self, kind: &str, ledger: &Ledger) -> Result<(), JobError> {
        self.store.put_doc(kind, &ledger.wallet, &json!(ledger), self.now()).await?;
        Ok(())
    }

    /// The ledgers of a trader's linked wallets, the wallet it started from first.
    pub async fn ledgers_of(&self, entity: EntityId) -> Vec<Ledger> {
        let mut wallets: Vec<Wallet> = self.store.wallets_of(entity).await.unwrap_or_default().into_iter().filter(|w| w.state == WalletState::Linked).collect();
        wallets.sort_by_key(|w| (w.linked_by != Some(LinkedBy::Root), w.first_seen, w.address.clone()));
        let mut out = Vec::new();
        for wallet in wallets {
            if let Some(ledger) = self.ledger(&wallet.address).await.filter(|l| l.entity == entity) {
                out.push(ledger);
            }
        }
        out
    }

    /// The one-time-address services a trader paid through.
    pub async fn one_times_of(&self, entity: EntityId) -> Vec<OneTime> {
        let rows = self.store.docs(ONE_TIME, &format!("{entity}:"), 200).await.unwrap_or_default();
        let mut out: Vec<OneTime> = rows.into_iter().filter_map(|(_, v)| serde_json::from_value(v).ok()).collect();
        out.sort_by(|a: &OneTime, b: &OneTime| b.count.cmp(&a.count).then_with(|| a.service.cmp(&b.service)));
        out
    }

    async fn one_time(&self, entity: EntityId, service: &str) -> Option<OneTime> {
        self.store.doc(ONE_TIME, &format!("{entity}:{service}")).await.ok().flatten().and_then(|v| serde_json::from_value(v).ok())
    }

    /// Whether `service` is known to hand this trader one-time addresses.
    pub async fn is_one_time_service(&self, entity: EntityId, service: &str) -> bool {
        self.one_time(entity, service).await.is_some()
    }

    /// Adds one-time addresses to what a trader paid through a service.
    pub(crate) async fn add_one_time(&self, entity: EntityId, service: &str, relays: &[Relay]) -> Result<(), JobError> {
        let mut record = self.one_time(entity, service).await.unwrap_or_else(|| OneTime { service: service.to_string(), entity, ..OneTime::default() });
        for relay in relays {
            if record.addresses.contains(&relay.address) {
                continue;
            }
            record.count += 1;
            record.amount = record.amount.plus(relay.amount);
            record.first = earlier(record.first, relay.at);
            record.last = record.last.max(relay.at);
            if record.addresses.len() < ONE_TIME_LISTED {
                record.addresses.push(relay.address.clone());
            }
        }
        self.store.put_doc(ONE_TIME, &format!("{entity}:{service}"), &json!(record), self.now()).await?;
        Ok(())
    }

    /// How many payments the trader's wallets made to `address`, over the
    /// histories read. `None` while none has been read to its end.
    pub(crate) async fn times_paid(&self, entity: EntityId, address: &str) -> Option<u32> {
        let ledgers = self.ledgers_of(entity).await;
        if !ledgers.iter().any(|l| l.done) {
            return None;
        }
        Some(ledgers.iter().flat_map(|l| l.parties.iter()).filter(|p| p.who == address).map(|p| p.sent_txs).sum())
    }

    /// Several addresses at one unnamed service, each paid by the trader a
    /// single time, are not its deposit addresses: one's own address at an
    /// exchange is paid again and again. Three or more are set aside under
    /// the service, as one-time addresses are: the lead evidence their
    /// other payers got is taken back, and nobody is asked to name the
    /// service on their account. `live` is a payment seen just now, which
    /// no history holds yet. Returns how many were set aside.
    pub(crate) async fn set_aside_paid_once(self: &Arc<Self>, entity: EntityId, service: &str, live: Option<Relay>) -> Result<usize, JobError> {
        let mut ledgers = self.ledgers_of(entity).await;
        if !ledgers.iter().any(|l| l.done) {
            return Ok(0);
        }
        let paid: BTreeMap<String, Counter> = counters(&ledgers).into_iter().map(|c| (c.who.clone(), c)).collect();
        let mut once: Vec<Relay> = Vec::new();
        let mut others = 0;
        for (address, record) in self.store.docs(HELD, "", 5_000).await? {
            if record.get("service").and_then(Value::as_str) != Some(service) {
                continue;
            }
            let own = record.get("entity").and_then(Value::as_i64) == Some(entity) && record.get("direct").and_then(Value::as_bool) == Some(true);
            match (own, live.as_ref().filter(|l| l.address == address), paid.get(&address)) {
                (true, Some(live), None) => once.push(live.clone()),
                (true, None, Some(counter)) if counter.sent_txs == 1 && counter.got_txs == 0 => once.push(Relay { address, to: service.to_string(), amount: counter.sent, at: counter.last }),
                _ => others += 1,
            }
        }
        let known = self.is_one_time_service(entity, service).await;
        if once.is_empty() || (once.len() < ONE_TIME_MIN && !known) {
            return Ok(0);
        }
        self.add_one_time(entity, service, &once).await?;
        let set_aside = |address: &str| once.iter().any(|r| r.address == address);
        for relay in &once {
            self.store.delete_doc(HELD, &relay.address).await?;
            if let Some(deposit) = self.store.deposit(&relay.address).await? {
                self.store.put_deposit(&DepositAddr { exchange: PAID_ONCE.to_string(), status: DepositStatus::Rejected, ..deposit }).await?;
            }
        }
        // What their other payers got came from taking them for the trader's own.
        let mut undone = Vec::new();
        for row in self.store.evidence_of_entity(entity).await? {
            if row.kind == kind::SHARED_SINK && !row.voided && row.details.get("sink").and_then(Value::as_str).is_some_and(set_aside) {
                self.store.void_evidence_row(row.id).await?;
                undone.push(row.wallet);
            }
        }
        for wallet in &undone {
            self.rejudge(wallet, entity).await?;
        }
        for ledger in &mut ledgers {
            let mut changed = false;
            for party in ledger.parties.iter_mut().filter(|p| !p.one_time && set_aside(&p.who)) {
                party.one_time = true;
                changed = true;
            }
            if changed {
                self.keep_ledger(LEDGER, ledger).await?;
            }
        }
        if others == 0 {
            // Nothing is held for the service any more: the question about it has no subject.
            self.store.delete_doc(ASKED, service).await?;
        }
        log::info!("{} addresses at {service} were paid by E#{entity} a single time each: set aside, not its deposit addresses", once.len());
        Ok(once.len())
    }

    /// Queues the reading of a linked wallet's whole history, unless it was
    /// read already or the trader has as many wallets read as allowed.
    /// `extra` rides in the job: the chat and card to report to, if any.
    pub async fn queue_history(self: &Arc<Self>, wallet: &str, entity: EntityId, extra: Value, delay_s: i64) -> bool {
        if self.settings.ledger_max_txs == 0 || self.ledger(wallet).await.is_some() {
            return false;
        }
        if self.ledgers_of(entity).await.len() >= self.settings.ledger_wallets {
            log::info!("{wallet} of E#{entity} is not read in full: {} wallets of it already are", self.settings.ledger_wallets);
            return false;
        }
        // Kept at once, so the limit counts wallets queued as well as read.
        let ledger = Ledger::start(wallet, entity, self.now());
        if self.keep_ledger(LEDGER, &ledger).await.is_err() {
            return false;
        }
        self.enqueue("history", wallet, Some(entity), extra, delay_s).await;
        true
    }

    /// Reads a wallet's history again from the top, down to what was read
    /// before. False when there is nothing to top up, or a reading is under way.
    pub async fn refresh_history(self: &Arc<Self>, wallet: &str, entity: EntityId, extra: Value) -> bool {
        let Some(mut ledger) = self.ledger(wallet).await else { return self.queue_history(wallet, entity, extra, 0).await };
        if !ledger.done || !ledger.settled {
            // Under way, or stuck: make sure a job is there to carry it on.
            self.enqueue("history", wallet, Some(entity), extra, 0).await;
            return false;
        }
        ledger.top_up();
        if self.keep_ledger(LEDGER, &ledger).await.is_err() {
            return false;
        }
        self.enqueue("history", wallet, Some(entity), extra, 0).await;
        true
    }

    /// Reads the next hundred transactions into a ledger. The ledger keeps
    /// its place after every transaction, so a failure loses nothing.
    async fn read_chunk(&self, ledger: &mut Ledger, max: usize) -> Result<(), RpcError> {
        let rows = signatures_before(self.rpc.as_ref(), &ledger.wallet, ledger.cursor.as_deref(), CHUNK, Lane::Forensics).await?;
        if ledger.cursor.is_none() {
            ledger.top = rows.first().map(|r| r.signature.clone());
        }
        // The rows this run reads: down to where an earlier pass began, and
        // no further than the limit.
        let until = rows.iter().position(|r| ledger.until.as_deref() == Some(r.signature.as_str()));
        let mut room = max.saturating_sub(ledger.pass);
        let mut take = 0;
        for row in &rows[..until.unwrap_or(rows.len())] {
            if room == 0 {
                break;
            }
            take += 1;
            room -= usize::from(!row.failed);
        }
        let todo = &rows[..take];
        // A few at once, in order: one at a time a long history takes hours.
        let fetches: Vec<_> = todo
            .iter()
            .map(|row| {
                let (rpc, signature, failed) = (self.rpc.clone(), row.signature.clone(), row.failed);
                async move { if failed { Ok(None) } else { rpc.get_transaction(&signature, Lane::Forensics).await } }
            })
            .collect();
        let mut fetched = stream::iter(fetches).buffered(FETCH_AT_ONCE);
        for row in todo {
            let got = fetched.next().await.unwrap_or(Ok(None))?;
            if !row.failed {
                if let Some(raw) = got
                    && let Some(tx) = ParsedTx::from_value(&raw)
                {
                    ledger.note(&tx, row, &self.labels);
                }
                ledger.read += 1;
                ledger.pass += 1;
            }
            ledger.listed += 1;
            ledger.cursor = Some(row.signature.clone());
            ledger.oldest_at = earlier(ledger.oldest_at, row.block_time);
        }
        if until == Some(take) || ledger.pass >= max {
            ledger.finish(false);
        } else if rows.len() < CHUNK {
            ledger.finish(true);
        }
        Ok(())
    }

    /// One run of a reading. A failure is counted and tried again a few
    /// times before the reading settles for what it has.
    async fn advance(&self, kind: &str, ledger: &mut Ledger, max: usize, last_run: bool) -> Result<Step, JobError> {
        if ledger.done {
            return Ok(Step::Finished);
        }
        let read = self.read_chunk(ledger, max).await;
        ledger.at = self.now();
        match read {
            Ok(()) => ledger.errors = 0,
            Err(RpcError::Budget(why)) => {
                self.keep_ledger(kind, ledger).await?;
                return Err(JobError::Wait(why));
            }
            Err(error) => {
                ledger.errors += 1;
                log::warn!("reading the history of {} failed ({} in a row): {error}", ledger.wallet, ledger.errors);
                if ledger.errors < 4 && !last_run {
                    self.keep_ledger(kind, ledger).await?;
                    return Ok(Step::Retry(120 * ledger.errors as i64));
                }
                ledger.finish(false);
            }
        }
        if last_run && !ledger.done {
            ledger.finish(false);
        }
        self.keep_ledger(kind, ledger).await?;
        Ok(if ledger.done { Step::Finished } else { Step::More })
    }

    /// Reads a linked wallet's history, a chunk a run, then settles it.
    pub(crate) async fn job_history(self: &Arc<Self>, job: &Job) -> JobResult {
        let wallet = job.subject.as_str();
        let Some(entity) = job.entity_id else { return Ok(JobEnd::Done) };
        let own = self.store.wallet(wallet).await?.is_some_and(|w| w.state == WalletState::Linked && w.entity_id == Some(entity));
        if !own {
            // Unlinked or moved since it was queued: its ledger is nobody's.
            self.store.delete_doc(LEDGER, wallet).await?;
            return Ok(JobEnd::Done);
        }
        let mut ledger = self.ledger(wallet).await.filter(|l| l.entity == entity).unwrap_or_else(|| Ledger::start(wallet, entity, self.now()));
        let last_run = job.attempts >= HISTORY_ATTEMPTS - 2;
        match self.advance(LEDGER, &mut ledger, self.settings.ledger_max_txs, last_run).await? {
            Step::Finished => {}
            Step::More => return Ok(JobEnd::Later(0, job.payload.clone())),
            Step::Retry(wait) => return Ok(JobEnd::Later(wait, job.payload.clone())),
        }
        if !ledger.settled {
            if !last_run && self.check_one_offs(&mut ledger).await? {
                self.keep_ledger(LEDGER, &ledger).await?;
                return Ok(JobEnd::Later(0, job.payload.clone()));
            }
            self.settle_ledger(&mut ledger).await?;
            ledger.settled = true;
            ledger.at = self.now();
            self.keep_ledger(LEDGER, &ledger).await?;
            log::info!("history of {wallet} (E#{entity}) read: {} transactions, {} counterparties, {}", ledger.read, ledger.parties.len(), if ledger.whole { "all of it" } else { "its newest part" });
        }
        // The card that promised the result is redrawn once everything this
        // reading queued has run.
        if let Some(chat) = job.payload.get("chat").and_then(Value::as_i64) {
            let anchor = job.payload.get("anchor").cloned().unwrap_or(Value::Null);
            self.enqueue("deepdone", wallet, Some(entity), json!({ "chat": chat, "anchor": anchor, "since": self.now() }), 5).await;
        }
        Ok(JobEnd::Done)
    }

    /// Looks at a few of the addresses the wallet paid exactly once: one
    /// that passed the money straight on is a one-time address. True while
    /// more remain to look at.
    async fn check_one_offs(self: &Arc<Self>, ledger: &mut Ledger) -> Result<bool, JobError> {
        let entity = ledger.entity;
        let wallet = ledger.wallet.clone();
        let looked = ledger.parties.iter().filter(|p| p.checked && p.one_off()).count();
        let mut todo: Vec<usize> = (0..ledger.parties.len()).filter(|i| !ledger.parties[*i].checked && ledger.parties[*i].one_off()).collect();
        todo.sort_by_key(|i| std::cmp::Reverse(ledger.parties[*i].last));
        let room = RELAY_MAX.saturating_sub(looked);
        let batch: Vec<usize> = todo.iter().copied().take(RELAY_CHUNK.min(room)).collect();
        if batch.is_empty() {
            return Ok(false);
        }
        for index in &batch {
            let party = ledger.parties[*index].clone();
            ledger.parties[*index].checked = true;
            if self.labels.get(&party.who).is_some()
                || self.store.deposit(&party.who).await?.is_some()
                || self.store.wallet(&party.who).await?.is_some_and(|w| w.entity_id == Some(entity) && w.state != WalletState::Seen)
            {
                continue;
            }
            match self.passed_on(&party.who, &wallet).await? {
                Some(to) => ledger.relays.push(Relay { address: party.who.clone(), to, amount: party.sent, at: party.last }),
                // Not a one-time address: it gets the closer look every other recipient gets.
                None => self.queue_inspect(&wallet, entity, &party).await,
            }
        }
        Ok(todo.len() > batch.len() && room > batch.len())
    }

    /// Where an address passed on what `payer` sent it, when that is all it
    /// ever did: at most three transactions, money in from `payer` alone,
    /// all of it out to one place.
    async fn passed_on(&self, address: &str, payer: &str) -> Result<Option<String>, JobError> {
        let rows = self.rpc.get_signatures(address, None, ONE_TIME_SIGNATURES + 1, Lane::Forensics).await?;
        if rows.is_empty() || rows.len() > ONE_TIME_SIGNATURES {
            return Ok(None);
        }
        let mut to: Option<String> = None;
        for row in rows.iter().filter(|r| !r.failed) {
            let Some(raw) = self.rpc.get_transaction(&row.signature, Lane::Forensics).await? else { continue };
            let Some(tx) = ParsedTx::from_value(&raw) else { continue };
            for transfer in extract_transfers(&tx, address) {
                if is_dust(transfer.mint.as_deref(), transfer.amount_raw) || self.labels.is_class(&transfer.counterparty, LabelClass::Tip) {
                    continue;
                }
                match transfer.direction {
                    Direction::In if transfer.counterparty != payer => return Ok(None),
                    Direction::In => {}
                    Direction::Out => match &to {
                        Some(known) if *known != transfer.counterparty => return Ok(None),
                        _ => to = Some(transfer.counterparty),
                    },
                }
            }
        }
        Ok(to.filter(|to| to != payer))
    }

    /// Queues the closer look at an address the wallet paid.
    async fn queue_inspect(self: &Arc<Self>, wallet: &str, entity: EntityId, party: &Party) {
        let Some(first) = &party.first_sent else { return };
        let at = first.at.unwrap_or_else(|| self.now());
        // `last` is when money last moved between the two: how long it has sat, if it has.
        let payload = json!({ "from": wallet, "linked": true, "mint": first.mint, "amount": first.raw, "signature": first.signature, "at": at, "last": party.last.unwrap_or(at), "deep": true });
        self.enqueue("inspect", &party.who, Some(entity), payload, 0).await;
    }

    /// Acts on a ledger that has been read: one-time addresses, closer
    /// looks at who the wallet paid, the first funders of who paid it, and
    /// money both ways.
    async fn settle_ledger(self: &Arc<Self>, ledger: &mut Ledger) -> Result<(), JobError> {
        let entity = ledger.entity;
        let wallet = ledger.wallet.clone();

        // One-time addresses, by where they passed the money.
        let mut by_place: BTreeMap<String, Vec<Relay>> = BTreeMap::new();
        for relay in ledger.relays.drain(..) {
            by_place.entry(relay.to.clone()).or_default().push(relay);
        }
        for (place, relays) in by_place {
            // Swept to a named exchange: deposit addresses, however few times
            // each was used. The deposit test takes them one by one.
            let named = self.exchange_of(&place).is_some();
            if !named && (relays.len() >= ONE_TIME_MIN || self.is_one_time_service(entity, &place).await) {
                self.add_one_time(entity, &place, &relays).await?;
                for party in ledger.parties.iter_mut().filter(|p| relays.iter().any(|r| r.address == p.who)) {
                    party.one_time = true;
                }
                log::info!("{place} hands out one-time addresses: E#{entity} paid {} of them", relays.len());
                continue;
            }
            for relay in &relays {
                if let Some(party) = ledger.parties.iter().find(|p| p.who == relay.address).cloned() {
                    self.queue_inspect(&wallet, entity, &party).await;
                }
            }
        }

        // The addresses it paid: both ways and often first, then by how much.
        let mut paid: Vec<usize> = (0..ledger.parties.len()).filter(|i| !ledger.parties[*i].checked && !ledger.parties[*i].sent.is_zero()).collect();
        paid.sort_by_key(|i| {
            let p = &ledger.parties[*i];
            (!p.two_way(), std::cmp::Reverse(p.sent_txs.min(50)), std::cmp::Reverse(p.sent.lamports as u128 + p.sent.usd_raw as u128 * 5_000))
        });
        let mut looks = 0;
        for index in paid {
            if looks >= self.settings.ledger_inspects {
                break;
            }
            let party = ledger.parties[index].clone();
            // One-off recipients past the limit of the pass above are left alone.
            if party.one_off() {
                continue;
            }
            ledger.parties[index].checked = true;
            if self.labels.get(&party.who).is_some()
                || self.store.deposit(&party.who).await?.is_some()
                || self.store.wallet(&party.who).await?.is_some_and(|w| w.entity_id == Some(entity) && w.state == WalletState::Linked)
            {
                continue;
            }
            self.queue_inspect(&wallet, entity, &party).await;
            looks += 1;
        }

        // The wallets that paid it: who first funded each. A funder that is
        // one of this trader's wallets makes the sender a possible wallet.
        let mut senders: Vec<&Party> = ledger.parties.iter().filter(|p| is_real(p.got) && p.sent.is_zero()).collect();
        senders.sort_by_key(|p| (std::cmp::Reverse(p.got_txs.min(50)), std::cmp::Reverse(p.got.lamports as u128 + p.got.usd_raw as u128 * 5_000)));
        let mut traced = 0;
        for party in senders {
            if traced >= TRACE_SENDERS {
                break;
            }
            if self.labels.get(&party.who).is_some() || self.store.wallet(&party.who).await?.is_some_and(|w| w.entity_id == Some(entity) && w.state == WalletState::Linked) {
                continue;
            }
            self.enqueue("trace_back", &party.who, Some(entity), json!({ "hops": 0 }), 0).await;
            traced += 1;
        }

        self.settle_two_way(entity).await
    }

    /// Money both ways between an address and a trader's wallets, over
    /// every ledger of the trader. Also looks again at senders whose first
    /// funder has since become one of the trader's wallets.
    pub(crate) async fn settle_two_way(self: &Arc<Self>, entity: EntityId) -> Result<(), JobError> {
        let ledgers = self.ledgers_of(entity).await;
        for counter in counters(&ledgers) {
            if self.labels.get(&counter.who).is_some() || self.store.deposit(&counter.who).await?.is_some() {
                continue;
            }
            let known = self.store.wallet(&counter.who).await?;
            if known.as_ref().is_some_and(|w| w.entity_id == Some(entity) && matches!(w.state, WalletState::Linked | WalletState::Rejected)) {
                continue;
            }
            if counter.two_way() {
                let signatures: Vec<String> = [&counter.first_sent, &counter.first_got].into_iter().flatten().map(|p| p.signature.clone()).collect();
                let details = json!({
                    "sent": { "lamports": counter.sent.lamports, "usd_raw": counter.sent.usd_raw, "txs": counter.sent_txs },
                    "got": { "lamports": counter.got.lamports, "usd_raw": counter.got.usd_raw, "txs": counter.got_txs },
                    "with": counter.with,
                });
                self.add_evidence(&counter.who, entity, kind::TWO_WAY, None, signatures, details, Unique::Replace).await?;
            }
            // Its first funder was looked up when it was not one of the
            // trader's wallets yet, and is now: the cached answer is read again.
            if is_real(counter.got)
                && let Some(doc) = self.store.doc("funder", &counter.who).await?
                && let Some(funder) = doc.get("funder").and_then(Value::as_str)
                && self.store.wallet(funder).await?.is_some_and(|w| w.entity_id == Some(entity) && w.state == WalletState::Linked)
            {
                self.enqueue("trace_back", &counter.who, Some(entity), json!({ "hops": 0 }), 0).await;
            }
        }
        Ok(())
    }

    /// Reads a deposit address's history for everyone who ever paid in.
    /// Each is settled by proof, unless the full list shows the address is
    /// not one person's after all.
    pub(crate) async fn job_payers(self: &Arc<Self>, job: &Job) -> JobResult {
        let address = job.subject.as_str();
        let Some(mut deposit) = self.store.deposit(address).await? else { return Ok(JobEnd::Done) };
        if deposit.status != DepositStatus::Qualified {
            return Ok(JobEnd::Done);
        }
        let stored: Option<Ledger> = self.store.doc(DEPOSIT_LEDGER, address).await?.and_then(|v| serde_json::from_value(v).ok());
        let mut ledger = stored.unwrap_or_else(|| Ledger::start(address, deposit.entity_id, self.now()));
        if ledger.done && job.payload.get("again").and_then(Value::as_bool) == Some(true) {
            ledger.top_up();
        }
        let last_run = job.attempts >= HISTORY_ATTEMPTS - 2;
        match self.advance(DEPOSIT_LEDGER, &mut ledger, PAYERS_MAX_TXS, last_run).await? {
            Step::Finished => {}
            Step::More => return Ok(JobEnd::Later(0, json!({}))),
            Step::Retry(wait) => return Ok(JobEnd::Later(wait, json!({}))),
        }
        let sweeps_to = self.payer_book(address).await.and_then(|b| b.sweeps_to);
        // The exchange's own wallets pay gas in and sweep out: not payers.
        let payers: Vec<(Payer, String)> = ledger
            .parties
            .iter()
            .filter(|p| p.got_txs > 0 || p.tokens_got > 0)
            .filter(|p| self.labels.get(&p.who).is_none() && sweeps_to.as_deref() != Some(p.who.as_str()))
            .map(|p| {
                let payer = Payer { wallet: p.who.clone(), lamports: p.got.lamports, usd_raw: p.got.usd_raw, txs: p.got_txs + p.tokens_got, first: p.first, last: p.last };
                (payer, p.first_got.as_ref().map(|f| f.signature.clone()).unwrap_or_default())
            })
            .collect();
        let entity = deposit.entity_id;
        if payers.len() > self.settings.deposit_max_senders * 3 {
            // Too many wallets over its whole history to be one person's.
            // What the latest payments alone suggested is taken back.
            deposit.status = DepositStatus::Rejected;
            deposit.senders = payers.len() as i32;
            self.store.put_deposit(&deposit).await?;
            let mut undone = Vec::new();
            for row in self.store.evidence_of_entity(entity).await? {
                if row.kind == kind::DEPOSIT_PROOF && !row.voided && row.details.get("deposit").and_then(Value::as_str) == Some(address) {
                    self.store.void_evidence_row(row.id).await?;
                    undone.push(row.wallet);
                }
            }
            for wallet in &undone {
                self.rejudge(wallet, entity).await?;
            }
            self.refresh.notify_one();
            log::info!("{address} has {} payers over its history: not E#{entity}'s own deposit address, {} proofs taken back", payers.len(), undone.len());
            return Ok(JobEnd::Done);
        }
        deposit.senders = deposit.senders.max(payers.len() as i32);
        self.store.put_deposit(&deposit).await?;
        self.record_payers(address, &deposit.exchange, None, payers.iter().map(|(p, _)| p.clone()).collect()).await;
        for (payer, signature) in &payers {
            let own = self.store.wallet(&payer.wallet).await?.is_some_and(|w| w.state == WalletState::Linked && w.entity_id == Some(entity));
            if !own {
                self.deposit_proof(&payer.wallet, &deposit, signature).await?;
            }
        }
        let wallets: Vec<String> = payers.iter().map(|(p, _)| p.wallet.clone()).collect();
        self.fill_born(&wallets, self.settings.deposit_max_senders * 3).await;
        Ok(JobEnd::Done)
    }
}
