//! What the forensics screens need beyond the evidence: who paid into each
//! deposit address and how much, how old a wallet is, and what a wallet
//! does. Kept as `docs`, written where the trail engine already has the
//! data in hand, so drawing a screen never waits on the chain:
//!
//! - `payers`, keyed by deposit address: every wallet seen paying in, with
//!   the SOL and dollars it paid. Written by the walk, the exit watch and
//!   the tripwire.
//! - `born`, keyed by wallet: its oldest transaction, from one listing of up
//!   to 1,000 signatures. The service gate makes that listing anyway, so
//!   most wallets the bot looks at get it for free.
//! - `profile`, keyed by wallet: a short read of its latest transactions
//!   (which apps it trades on, where its money goes), made only when someone
//!   taps Behaviour.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::Sample;
use super::walk::shares;
use crate::app::App;
use crate::chain::solana::rpc::SignatureInfo;
use crate::chain::solana::tx::{USDC_MINT, USDT_MINT};
use crate::model::{Direction, Venue};
use crate::obs::budget::Lane;

pub const PAYERS: &str = "payers";
pub const BORN: &str = "born";
pub const PROFILE: &str = "profile";
/// One listing of a wallet's signatures tells its age: this many at most.
pub const BORN_PAGE: usize = 1_000;
/// A busy wallet (a full listing) is listed again after a week; a wallet
/// whose whole history fit keeps its answer, since its first day never moves.
const BORN_STALE_S: i64 = 7 * 86_400;
/// A profile older than this is read again when asked for.
pub const PROFILE_FRESH_S: i64 = 6 * 3_600;
const PROFILE_SIGNATURES: usize = 40;
const PROFILE_TXS: usize = 15;
/// Payers kept per deposit address, the largest first.
const MAX_PAYERS: usize = 60;

/// One wallet that paid into a deposit address, and what it paid.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Payer {
    pub wallet: String,
    /// SOL paid in, in lamports.
    pub lamports: u64,
    /// USDC and USDT paid in, in 6-decimal units.
    pub usd_raw: u64,
    /// Payments seen.
    pub txs: u32,
    /// The first and last payment seen, in unix seconds.
    pub first: Option<i64>,
    pub last: Option<i64>,
}

/// Everything seen paid into one deposit address.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PayerBook {
    /// The exchange's name, or `unnamed` until an admin names it.
    pub exchange: String,
    /// Where it empties: the exchange's hot wallet, or the unnamed service.
    pub sweeps_to: Option<String>,
    pub payers: Vec<Payer>,
    pub at: i64,
}

impl PayerBook {
    /// SOL and dollars paid in, all payers together.
    pub fn total(&self) -> (u64, u64) {
        self.payers.iter().fold((0, 0), |(sol, usd), p| (sol + p.lamports, usd + p.usd_raw))
    }

    /// A fresh look at the address, laid over what was seen before. Looks
    /// overlap, so for a wallet in both the larger reading is kept rather
    /// than the two added up.
    pub fn merge(&mut self, fresh: Vec<Payer>) {
        for payer in fresh {
            match self.payers.iter_mut().find(|p| p.wallet == payer.wallet) {
                Some(known) => {
                    if (payer.txs, payer.lamports, payer.usd_raw) > (known.txs, known.lamports, known.usd_raw) {
                        known.lamports = payer.lamports;
                        known.usd_raw = payer.usd_raw;
                        known.txs = payer.txs;
                    }
                    known.first = min_time(known.first, payer.first);
                    known.last = known.last.max(payer.last);
                }
                None => self.payers.push(payer),
            }
        }
        self.trim();
    }

    /// One payment seen live, as the tripwire sees it.
    pub fn add_payment(&mut self, wallet: &str, mint: Option<&str>, raw: u64, at: Option<i64>) {
        if !self.payers.iter().any(|p| p.wallet == wallet) {
            self.payers.push(Payer { wallet: wallet.to_string(), ..Payer::default() });
        }
        if let Some(payer) = self.payers.iter_mut().find(|p| p.wallet == wallet) {
            match mint {
                None => payer.lamports += raw,
                Some(USDC_MINT | USDT_MINT) => payer.usd_raw += raw,
                Some(_) => {}
            }
            payer.txs += 1;
            payer.first = min_time(payer.first, at);
            payer.last = payer.last.max(at);
        }
        self.trim();
    }

    /// Payers by what each brought, largest first. With a SOL price (dollars
    /// per SOL) SOL and dollars are added up in dollars. Without one they are
    /// measured apart, each against its own total, and a payer counts by the
    /// larger share.
    pub fn by_volume(&self, usd_per_sol: Option<f64>) -> Vec<&Payer> {
        let (sol, usd) = self.total();
        let worth = |p: &Payer| match usd_per_sol.filter(|price| *price > 0.0) {
            Some(price) => p.lamports as f64 / 1e9 * price + p.usd_raw as f64 / 1e6,
            None => {
                let part = |x: u64, whole: u64| if whole == 0 { 0.0 } else { x as f64 / whole as f64 };
                part(p.lamports, sol).max(part(p.usd_raw, usd))
            }
        };
        let mut out: Vec<&Payer> = self.payers.iter().collect();
        out.sort_by(|a, b| worth(b).total_cmp(&worth(a)).then_with(|| b.txs.cmp(&a.txs)).then_with(|| a.wallet.cmp(&b.wallet)));
        out
    }

    fn trim(&mut self) {
        if self.payers.len() > MAX_PAYERS {
            let keep: Vec<String> = self.by_volume(None).into_iter().take(MAX_PAYERS).map(|p| p.wallet.clone()).collect();
            self.payers.retain(|p| keep.contains(&p.wallet));
        }
    }
}

fn min_time(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// The wallets that paid into a sampled address, and what each paid.
/// Only SOL and dollars carry an amount; any other token counts as a payment.
pub fn payers_of(sample: &Sample) -> Vec<Payer> {
    let mut book = PayerBook::default();
    for flow in sample.flows.iter().filter(|f| f.direction == Direction::In) {
        book.add_payment(&flow.counterparty, flow.mint.as_deref(), flow.amount_raw, flow.at);
    }
    book.payers
}

/// Where a sampled address sends most of what leaves it: for a deposit
/// address, the exchange's hot wallet.
pub fn sweep_address(sample: &Sample) -> Option<String> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for flow in sample.outs() {
        *counts.entry(flow.counterparty.as_str()).or_insert(0) += 1;
    }
    counts.into_iter().max_by_key(|(_, n)| *n).map(|(address, _)| address.to_string())
}

/// How old a wallet is, from one listing of its signatures.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Born {
    /// The oldest transaction listed, in unix seconds.
    pub oldest: Option<i64>,
    /// The listing was full: the wallet is busier than one page and older than `oldest`.
    pub full: bool,
    /// Signatures listed.
    pub count: usize,
    /// When it was listed.
    pub at: i64,
}

impl Born {
    /// Seconds since the wallet's first transaction, when the whole history fit.
    pub fn age(&self, now: i64) -> Option<i64> {
        if self.full { None } else { self.oldest.map(|oldest| (now - oldest).max(0)) }
    }
}

/// A short read of what a wallet does: where it trades, where its money goes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub at: i64,
    /// Transactions read.
    pub read: usize,
    /// Signatures listed, and whether that was its whole history.
    pub listed: usize,
    pub complete: bool,
    pub buys: usize,
    pub sells: usize,
    /// Trading venues and apps it used, the most used first: `("pump.fun", 6)`.
    pub used: Vec<(String, usize)>,
    /// Where most of its SOL and dollars went: `(address, lamports, usd_raw)`.
    pub sends_to: Vec<(String, u64, u64)>,
    /// Where most of its SOL and dollars came from.
    pub paid_by: Vec<(String, u64, u64)>,
}

/// An app's name as people write it.
pub fn app_title(app: &str) -> String {
    match app.to_ascii_lowercase().as_str() {
        "fomo" => "FOMO".to_string(),
        "jito" => "Jito".to_string(),
        other => {
            let mut chars = other.chars();
            chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
        }
    }
}

impl App {
    /// What has been seen paid into a deposit address, if anything.
    pub async fn payer_book(&self, deposit: &str) -> Option<PayerBook> {
        self.store.doc(PAYERS, deposit).await.ok().flatten().and_then(|v| serde_json::from_value(v).ok())
    }

    async fn keep_book(&self, deposit: &str, book: &PayerBook) {
        if let Err(error) = self.store.put_doc(PAYERS, deposit, &json!(book), self.now()).await {
            log::warn!("could not keep the payers of {deposit}: {error}");
        }
    }

    /// Records a fresh look at a deposit address: its exchange, where it
    /// empties, and every wallet seen paying in.
    pub async fn record_payers(&self, deposit: &str, exchange: &str, sweeps_to: Option<&str>, payers: Vec<Payer>) {
        let mut book = self.payer_book(deposit).await.unwrap_or_default();
        book.exchange = exchange.to_string();
        if let Some(to) = sweeps_to {
            book.sweeps_to = Some(to.to_string());
        }
        book.merge(payers);
        book.at = self.now();
        self.keep_book(deposit, &book).await;
    }

    /// Records one payment into a deposit address, seen live.
    pub async fn record_payment(&self, deposit: &str, exchange: &str, wallet: &str, mint: Option<&str>, raw: u64, at: Option<i64>) {
        let mut book = self.payer_book(deposit).await.unwrap_or_default();
        if book.exchange.is_empty() {
            book.exchange = exchange.to_string();
        }
        book.add_payment(wallet, mint, raw, at);
        book.at = self.now();
        self.keep_book(deposit, &book).await;
    }

    /// Renames the exchange of a deposit address's book, when an admin names it.
    pub async fn rename_book(&self, deposit: &str, exchange: &str) {
        if let Some(mut book) = self.payer_book(deposit).await {
            book.exchange = exchange.to_string();
            self.keep_book(deposit, &book).await;
        }
    }

    /// Keeps a wallet's age from a listing made for another reason. `rows`
    /// are newest first; `limit` is what the listing asked for.
    pub async fn note_born(&self, address: &str, rows: &[SignatureInfo], limit: usize) {
        if rows.is_empty() {
            return;
        }
        let born = Born { oldest: rows.iter().rev().find_map(|r| r.block_time), full: rows.len() >= limit, count: rows.len(), at: self.now() };
        let _ = self.store.put_doc(BORN, address, &json!(born), self.now()).await;
    }

    /// A wallet's age as last listed, without reading the chain.
    pub async fn born(&self, address: &str) -> Option<Born> {
        self.store.doc(BORN, address).await.ok().flatten().and_then(|v| serde_json::from_value(v).ok())
    }

    /// A wallet's age, listing its signatures once when it is not known yet.
    pub async fn wallet_born(&self, address: &str) -> Option<Born> {
        if let Some(born) = self.born(address).await
            && (!born.full || self.now() - born.at < BORN_STALE_S)
        {
            return Some(born);
        }
        let rows = self.rpc.get_signatures(address, None, BORN_PAGE, Lane::Forensics).await.ok()?;
        self.note_born(address, &rows, BORN_PAGE).await;
        self.born(address).await
    }

    /// Learns the age of up to `max` wallets not known yet: one listing each.
    pub async fn fill_born(&self, addresses: &[String], max: usize) {
        let mut asked = 0;
        for address in addresses {
            if asked >= max {
                break;
            }
            if self.labels.get(address).is_some() || self.born(address).await.is_some() {
                continue;
            }
            asked += 1;
            if self.wallet_born(address).await.is_none() {
                // The node is down or the allowance is spent: try another time.
                break;
            }
        }
    }

    /// A wallet's profile as last read, without reading the chain.
    pub async fn profile(&self, address: &str) -> Option<Profile> {
        self.store.doc(PROFILE, address).await.ok().flatten().and_then(|v| serde_json::from_value(v).ok())
    }

    /// Reads a wallet's latest transactions and keeps what they say about
    /// it: about 16 calls, and its age if not known yet.
    pub async fn read_profile(&self, address: &str) -> Result<Profile, String> {
        if let Some(profile) = self.profile(address).await
            && self.now() - profile.at < PROFILE_FRESH_S
        {
            return Ok(profile);
        }
        self.wallet_born(address).await;
        let sample = self.sample_wallet(address, PROFILE_SIGNATURES, PROFILE_TXS, None, Lane::Forensics).await.map_err(|e| e.to_string())?;
        let mut used: BTreeMap<String, usize> = BTreeMap::new();
        for trade in sample.trades.iter().filter(|t| t.venue != Venue::Other) {
            *used.entry(trade.venue.title().to_string()).or_insert(0) += 1;
        }
        for (app, n) in &sample.apps {
            *used.entry(app_title(app)).or_insert(0) += n;
        }
        let mut used: Vec<(String, usize)> = used.into_iter().collect();
        used.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let flows = shares(&sample);
        let sends_to = flows.iter().filter(|s| !s.outflow.is_zero()).take(3).map(|s| (s.who.clone(), s.outflow.lamports, s.outflow.usd_raw)).collect();
        let paid_by = flows.iter().filter(|s| !s.inflow.is_zero()).take(3).map(|s| (s.who.clone(), s.inflow.lamports, s.inflow.usd_raw)).collect();
        let profile = Profile {
            at: self.now(),
            read: sample.credits.saturating_sub(1) as usize,
            listed: sample.signatures,
            complete: sample.complete,
            buys: sample.trades.iter().filter(|t| t.side == crate::model::Side::Buy).count(),
            sells: sample.trades.iter().filter(|t| t.side == crate::model::Side::Sell).count(),
            used,
            sends_to,
            paid_by,
        };
        let _ = self.store.put_doc(PROFILE, address, &json!(profile), self.now()).await;
        Ok(profile)
    }
}
