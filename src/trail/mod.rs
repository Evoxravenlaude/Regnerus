//! The trail engine: where a wallet's money came from and where it went.
//!
//! Work is queued as jobs so it runs on the forensics lane at its own
//! pace, waits when the day's allowance is spent, and survives a restart.

pub mod back;
pub mod dormant;
pub mod exit;
pub mod history;
pub mod payers;
pub mod service;
pub mod unnamed;
pub mod walk;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::Value;

use crate::app::App;
use crate::chain::solana::rpc::{RpcError, SignatureInfo};
use crate::chain::solana::tx::{Classified, ParsedTx, TradeCore, USDC_MINT, USDT_MINT, classify, fingerprint};
use crate::model::*;
use crate::obs::budget::Lane;
use crate::store::StoreError;

/// One movement of SOL or a token seen in a sampled wallet's history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Flow {
    pub signature: String,
    pub at: Option<i64>,
    pub direction: Direction,
    pub counterparty: String,
    /// `None` is native SOL.
    pub mint: Option<String>,
    pub amount_raw: u64,
}

/// A bounded look at a wallet's recent activity.
#[derive(Clone, Debug, Default)]
pub struct Sample {
    pub flows: Vec<Flow>,
    pub trades: Vec<TradeCore>,
    /// Signatures the node listed.
    pub signatures: usize,
    /// The listing was shorter than the limit: this is the wallet's whole history.
    pub complete: bool,
    /// Calls spent: one for the listing and one per transaction read.
    pub credits: u64,
    /// The oldest signature listed: the wallet's first ever when `complete`.
    pub oldest: Option<String>,
    /// Trading apps its trades were made with (FOMO, say), and how often.
    pub apps: BTreeMap<String, usize>,
}

impl Sample {
    pub fn senders(&self) -> BTreeSet<&str> {
        self.flows.iter().filter(|f| f.direction == Direction::In).map(|f| f.counterparty.as_str()).collect()
    }

    pub fn outs(&self) -> impl Iterator<Item = &Flow> {
        self.flows.iter().filter(|f| f.direction == Direction::Out)
    }
}

/// Where a deposit address sends what it receives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sweep {
    /// A labelled exchange, by name.
    Named(String),
    /// An address that behaves like a service but has no label: an exchange
    /// until an admin says which, or a payment processor, or a casino.
    Unnamed(String),
}

/// What a deposit address sweeping to an unnamed service is called until
/// an admin names the service.
pub const UNNAMED: &str = "unnamed";
/// What an address is filed under once it is set aside as one of several
/// at one unnamed service that a trader paid a single time each: the
/// service's or someone else's, not the trader's own deposit address.
pub const PAID_ONCE: &str = "paid-once";

#[derive(Debug)]
pub enum JobError {
    /// The forensics allowance for today is spent, or the node is unreachable.
    Wait(String),
    Failed(String),
}

impl From<RpcError> for JobError {
    fn from(error: RpcError) -> Self {
        match error {
            RpcError::Budget(text) => JobError::Wait(text),
            other => JobError::Failed(other.to_string()),
        }
    }
}

impl From<StoreError> for JobError {
    fn from(error: StoreError) -> Self {
        JobError::Failed(error.to_string())
    }
}

pub enum JobEnd {
    Done,
    /// Run again after this many seconds, with this payload.
    Later(i64, Value),
}

pub type JobResult = Result<JobEnd, JobError>;

pub(crate) const MAX_ATTEMPTS: i32 = 4;

/// Runs a job may take. The dormant watch keeps looking on its own
/// schedule; a history is read a chunk a run, and the card it reports to
/// waits for what it queued.
fn max_attempts(kind: &str) -> i32 {
    match kind {
        "dormant" => dormant::SCHEDULE_S.len() as i32 + 1,
        "history" | "payers" | "deepdone" => history::HISTORY_ATTEMPTS,
        _ => MAX_ATTEMPTS,
    }
}

/// Failures a job may have before it is given up. A chunked job's runs are
/// mostly not failures, so it is not held to the small limit.
fn max_failures(kind: &str) -> i32 {
    match kind {
        "history" | "payers" | "deepdone" => history::HISTORY_ATTEMPTS,
        _ => MAX_ATTEMPTS,
    }
}

/// Below this much SOL a transfer is dust (0.001 SOL).
pub const DUST_LAMPORTS: u64 = 1_000_000;
/// Below this much USDC or USDT a transfer is dust ($0.01).
pub const DUST_STABLE_RAW: u64 = 10_000;

/// Whether a transfer is too small to say anything about its sender: what
/// address poisoners send so a lookalike shows up in a wallet's history.
/// Other tokens are never dust here: a token hand-off can be any size.
pub fn is_dust(mint: Option<&str>, amount_raw: u64) -> bool {
    match mint {
        None => amount_raw < DUST_LAMPORTS,
        Some(USDC_MINT | USDT_MINT) => amount_raw < DUST_STABLE_RAW,
        Some(_) => false,
    }
}

impl App {
    /// Queues forensics work. Quietly does nothing when the same job is already waiting.
    pub async fn enqueue(&self, kind: &str, subject: &str, entity: Option<EntityId>, payload: Value, delay_s: i64) {
        let now = self.now();
        let job = NewJob { kind: kind.to_string(), subject: subject.to_string(), entity_id: entity, payload, run_after: now + delay_s };
        if let Err(error) = self.store.enqueue_job(&job, now).await {
            log::warn!("could not queue {kind} for {subject}: {error}");
        }
    }

    /// Runs the oldest due job. False when nothing was due.
    pub async fn run_next_job(self: &Arc<Self>) -> bool {
        // A trader is never removed under a running job. See `identity::remove`.
        let _running = self.job_gate.lock().await;
        let job = match self.store.claim_job(self.now()).await {
            Ok(Some(job)) => job,
            Ok(None) => return false,
            Err(error) => {
                log::warn!("could not read the job queue: {error}");
                return false;
            }
        };
        let result = match job.kind.as_str() {
            "trace_back" => self.job_trace_back(&job).await,
            "inspect" => self.job_inspect(&job).await,
            "walk" => self.job_walk(&job).await,
            "cobuy" => self.job_cobuy(&job).await,
            "map" => self.job_map(&job).await,
            "review" => self.job_review(&job).await,
            "dormant" => self.job_dormant(&job).await,
            "history" => self.job_history(&job).await,
            "payers" => self.job_payers(&job).await,
            "deepdone" => self.job_deep_done(&job).await,
            "born" => {
                self.wallet_born(&job.subject).await;
                Ok(JobEnd::Done)
            }
            other => Err(JobError::Failed(format!("unknown job kind {other}"))),
        };
        let outcome = match result {
            Ok(JobEnd::Done) => self.store.finish_job(job.id, true).await,
            Ok(JobEnd::Later(seconds, payload)) if job.attempts < max_attempts(&job.kind) => self.store.retry_job(job.id, self.now() + seconds, &payload).await,
            Ok(JobEnd::Later(..)) => self.store.finish_job(job.id, true).await,
            // Out of allowance: the job keeps its place and waits an hour.
            Err(JobError::Wait(why)) => {
                log::info!("{} for {} waits: {why}", job.kind, job.subject);
                self.store.retry_job(job.id, self.now() + 3_600, &job.payload).await
            }
            Err(JobError::Failed(why)) if job.attempts < max_failures(&job.kind) => {
                log::warn!("{} for {} failed (attempt {}): {why}", job.kind, job.subject, job.attempts);
                self.store.retry_job(job.id, self.now() + 300 * job.attempts as i64, &job.payload).await
            }
            Err(JobError::Failed(why)) => {
                log::warn!("{} for {} gave up: {why}", job.kind, job.subject);
                self.store.finish_job(job.id, false).await
            }
        };
        if let Err(error) = outcome {
            log::warn!("could not record the end of job {}: {error}", job.id);
        }
        true
    }

    /// Runs due jobs until none are left or `max` have run. Returns how many ran.
    pub async fn drain_jobs(self: &Arc<Self>, max: usize) -> usize {
        let mut ran = 0;
        while ran < max && self.run_next_job().await {
            ran += 1;
        }
        ran
    }

    /// Reads up to `tx_limit` of a wallet's newest transactions and lists
    /// what moved. Transactions older than `since` are not read.
    pub async fn sample_wallet(&self, address: &str, sig_limit: usize, tx_limit: usize, since: Option<i64>, lane: Lane) -> Result<Sample, RpcError> {
        let rows = self.rpc.get_signatures(address, None, sig_limit, lane).await?;
        let mut sample = Sample { signatures: rows.len(), complete: rows.len() < sig_limit, credits: 1, oldest: rows.last().map(|r| r.signature.clone()), ..Sample::default() };
        for row in rows.iter().filter(|r| !r.failed).take(tx_limit) {
            if let (Some(since), Some(at)) = (since, row.block_time)
                && at < since
            {
                break;
            }
            self.read_into(&mut sample, address, row, lane).await?;
        }
        Ok(sample)
    }

    async fn read_into(&self, sample: &mut Sample, address: &str, row: &SignatureInfo, lane: Lane) -> Result<(), RpcError> {
        sample.credits += 1;
        let Some(raw) = self.rpc.get_transaction(&row.signature, lane).await? else { return Ok(()) };
        let Some(tx) = ParsedTx::from_value(&raw) else { return Ok(()) };
        match classify(&tx, address) {
            Classified::Trade(trade) => {
                if let Some(app) = fingerprint(&tx, address, &|a| self.labels.get(a)).app {
                    *sample.apps.entry(app).or_insert(0) += 1;
                }
                sample.trades.push(trade);
            }
            Classified::Transfers(found) => {
                for core in found {
                    if self.labels.is_class(&core.counterparty, LabelClass::Tip) || is_dust(core.mint.as_deref(), core.amount_raw) {
                        continue;
                    }
                    sample.flows.push(Flow {
                        signature: row.signature.clone(),
                        at: tx.block_time.or(row.block_time),
                        direction: core.direction,
                        counterparty: core.counterparty,
                        mint: core.mint,
                        amount_raw: core.amount_raw,
                    });
                }
            }
            Classified::Other => {}
        }
        Ok(())
    }

    /// The exchange a labelled hot wallet belongs to: the first word of its
    /// label, so "Binance 2" and "Binance 3" are one exchange. In lower
    /// case, as an admin's label is kept, so a seeded "Bybit 2" and an
    /// admin's "bybit" are one exchange too; the screens write it properly.
    pub fn exchange_of(&self, address: &str) -> Option<String> {
        self.labels.get(address).filter(|l| l.class == LabelClass::CexHot).map(|l| l.name.split_whitespace().next().unwrap_or("exchange").to_ascii_lowercase())
    }

    /// The deposit test, on a sample of an address's history: its outflows
    /// are swept to one exchange's hot wallets. Returns the exchange.
    pub fn swept_to_exchange(&self, sample: &Sample) -> Option<String> {
        let outs: Vec<&Flow> = sample.outs().collect();
        let to_exchange: Vec<String> = outs.iter().filter_map(|f| self.exchange_of(&f.counterparty)).collect();
        if to_exchange.is_empty() || to_exchange.len() * 10 < outs.len() * 9 {
            return None;
        }
        let mut names = to_exchange.clone();
        names.sort();
        names.dedup();
        names.into_iter().max_by_key(|name| to_exchange.iter().filter(|n| *n == name).count())
    }

    /// Where a sampled address sweeps its money: a labelled exchange by
    /// name, or an unlabelled address that the service gate calls a service.
    /// `None` when its outflows are not (almost all) to one such place.
    pub async fn sweep_target(&self, sample: &Sample) -> Option<Sweep> {
        if let Some(exchange) = self.swept_to_exchange(sample) {
            return Some(Sweep::Named(exchange));
        }
        let outs: Vec<&Flow> = sample.outs().collect();
        let mut counts: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
        for flow in &outs {
            *counts.entry(flow.counterparty.as_str()).or_insert(0) += 1;
        }
        let (top, n) = counts.into_iter().max_by_key(|(_, n)| *n)?;
        if n * 10 < outs.len() * 9 {
            return None;
        }
        // Labelled as something other than a learned hub (a tip account, a
        // program, an on-ramp): not where an exchange sweeps.
        if self.labels.get(top).is_some_and(|l| l.class != LabelClass::Hub) {
            return None;
        }
        (self.service_check(top).await == Some(true)).then(|| Sweep::Unnamed(top.to_string()))
    }

    /// Marks an address that pays or collects from far too many wallets as a
    /// service, so it is never followed or linked again.
    pub async fn learn_hub(&self, address: &str, counterparties: usize) {
        // Already named, by the seed or an admin: a guess adds nothing.
        if self.labels.get(address).is_some_and(|l| l.source != crate::chain::solana::labels::LEARNED) {
            return;
        }
        let label =
            Label { address: address.to_string(), class: LabelClass::Hub, name: format!("learned hub ({counterparties}+ counterparties)"), source: crate::chain::solana::labels::LEARNED.to_string() };
        if self.store.put_label(&label).await.is_ok() {
            self.labels.set(label);
            log::info!("{address} learned as a hub ({counterparties} counterparties in one sample)");
        }
    }

    pub(crate) fn payload_str<'a>(job: &'a Job, key: &str) -> &'a str {
        job.payload.get(key).and_then(Value::as_str).unwrap_or("")
    }

    pub(crate) fn payload_u64(job: &Job, key: &str) -> u64 {
        job.payload.get(key).and_then(Value::as_u64).unwrap_or(0)
    }

    pub(crate) async fn bump_proofs(&self) {
        let proofs = self.proof_count().await + 1;
        let _ = self.store.set_state("proofs", &proofs.to_string()).await;
    }
}
