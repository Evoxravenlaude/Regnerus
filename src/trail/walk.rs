//! The grandfunder walk. From a target wallet, inside a time range, total
//! the inflow and outflow of every counterparty, follow the ones that carry
//! the largest share of each wallet's own volume hop by hop, and stop where
//! the money reaches an exchange.
//!
//! Shares, not fixed amounts: a wallet that only ever moved a few dollars
//! of USDC is followed as readily as a whale. SOL and dollars are measured
//! apart, each against the wallet's own total, so no price is needed.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use serde_json::{Value, json};

use super::{JobEnd, JobResult, Sample, Sweep, UNNAMED};
use crate::app::App;
use crate::bot::cards;
use crate::chain::solana::tx::{USDC_MINT, USDT_MINT};
use crate::config::Settings;
use crate::identity::Unique;
use crate::identity::score::kind;
use crate::model::*;
use crate::obs::budget::Lane;

const SAMPLE_SIGNATURES: usize = 60;
const SAMPLE_TXS: usize = 30;
/// Counterparties followed from the target, largest share first...
const BRANCH_TARGET: usize = 12;
/// ...and from every wallet further out.
const BRANCH: usize = 6;
/// The share of a wallet's volume a counterparty needs to be followed, by
/// how far out that wallet is: 0 (the target), 1, 2, 3 and beyond. It rises
/// so the walk narrows instead of fanning out.
const SHARE_BY_HOP: [f64; 4] = [0.02, 0.10, 0.25, 0.40];
/// Below both of these a counterparty is not followed, whatever its share.
const FLOOR_LAMPORTS: u64 = 10_000_000;
const FLOOR_USD_RAW: u64 = 1_000_000;
/// More counterparties than this in one sample of 30 transactions is a service.
const HUB_COUNTERPARTIES: usize = 20;

/// SOL and dollars (USDC and USDT, both 6 decimals) moved, kept apart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Amount {
    pub lamports: u64,
    pub usd_raw: u64,
}

impl Amount {
    /// Counts a transfer. False for a token that is neither SOL nor dollars.
    fn add(&mut self, mint: Option<&str>, raw: u64) -> bool {
        match mint {
            None => self.lamports += raw,
            Some(USDC_MINT | USDT_MINT) => self.usd_raw += raw,
            Some(_) => return false,
        }
        true
    }

    pub fn plus(self, other: Amount) -> Amount {
        Amount { lamports: self.lamports + other.lamports, usd_raw: self.usd_raw + other.usd_raw }
    }

    pub fn is_zero(&self) -> bool {
        self.lamports == 0 && self.usd_raw == 0
    }
}

/// One counterparty of a sampled wallet and the share of that wallet's
/// volume it carries: the larger of its SOL share and its dollar share.
#[derive(Clone, Debug, PartialEq)]
pub struct Share {
    pub who: String,
    pub inflow: Amount,
    pub outflow: Amount,
    pub share: f64,
}

/// Every SOL or dollar counterparty of a sample, largest share first.
pub fn shares(sample: &Sample) -> Vec<Share> {
    let mut by: BTreeMap<String, (Amount, Amount)> = BTreeMap::new();
    let mut total = Amount::default();
    for flow in &sample.flows {
        let entry = by.entry(flow.counterparty.clone()).or_default();
        let side = if flow.direction == Direction::In { &mut entry.0 } else { &mut entry.1 };
        if side.add(flow.mint.as_deref(), flow.amount_raw) {
            total.add(flow.mint.as_deref(), flow.amount_raw);
        }
    }
    let part = |part: u64, whole: u64| if whole == 0 { 0.0 } else { part as f64 / whole as f64 };
    let mut out: Vec<Share> = by
        .into_iter()
        .filter(|(_, (inflow, outflow))| !inflow.plus(*outflow).is_zero())
        .map(|(who, (inflow, outflow))| {
            let volume = inflow.plus(outflow);
            let share = part(volume.lamports, total.lamports).max(part(volume.usd_raw, total.usd_raw));
            Share { who, inflow, outflow, share }
        })
        .collect();
    out.sort_by(|a, b| b.share.total_cmp(&a.share).then_with(|| a.who.cmp(&b.who)));
    out
}

/// How far and how wide one walk may go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WalkSpec {
    pub days: i64,
    /// A typed minimum: counterparties also need this much SOL. Zero is volume-weighted.
    pub min_lamports: u64,
    pub hops: u32,
    pub wallets: usize,
    pub credits: u64,
}

impl Settings {
    /// A `/trail` walk: the walk limits, with the user's days and minimum.
    pub fn walk_spec(&self, days: i64, min_lamports: u64) -> WalkSpec {
        WalkSpec { days, min_lamports, hops: self.walk_hops, wallets: self.walk_wallets, credits: self.walk_credits }
    }

    /// The scan run when a wallet is tracked: shorter and cheaper than `/trail`.
    pub fn scan_spec(&self) -> WalkSpec {
        WalkSpec { days: self.scan_days, min_lamports: 0, hops: self.scan_hops, wallets: self.scan_wallets, credits: self.scan_credits }
    }
}

/// A deposit address the walk reached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundDeposit {
    pub address: String,
    pub exchange: String,
    pub hops: u32,
    pub senders: Vec<String>,
    /// Passed the sender limit of the deposit test.
    pub personal: bool,
    /// The service it sweeps to, when that service has no name yet.
    pub unnamed: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WalkReport {
    pub target: String,
    pub days: i64,
    pub min_lamports: u64,
    pub visited: usize,
    pub credits: u64,
    /// The walk stopped at a limit, not because it ran out of trail.
    pub cut_short: Option<String>,
    pub deposits: Vec<FoundDeposit>,
    /// `(wallet, exchange, amount)`: withdrawals that funded a wallet on the trail.
    pub withdrawals: Vec<(String, String, Amount)>,
    /// `(from, to, amount, hops)`: the flows that were followed.
    pub edges: Vec<(String, String, Amount, u32)>,
    /// Started by tracking a wallet, not asked for with `/trail`.
    pub scan: bool,
    /// `(wallet, signature, amount)`: wallets one hop out whose first funds
    /// ever came from the target, and that have moved money since.
    /// Successors, or the trader's other wallets.
    pub successors: Vec<(String, String, Amount)>,
    /// `(address, signature, amount, signatures)`: addresses one hop out the
    /// target funded first that have done nothing since. A wallet not used
    /// yet, or a deposit address not swept yet: watched until they move.
    pub untouched: Vec<(String, String, Amount, usize)>,
}

/// The first SOL or dollars a sampled wallet ever received, when the
/// sample holds its whole history.
fn first_funding(sample: &Sample) -> Option<&super::Flow> {
    let first = sample.flows.iter().rev().find(|f| f.direction == Direction::In && matches!(f.mint.as_deref(), None | Some(USDC_MINT | USDT_MINT)))?;
    (sample.complete && sample.oldest.as_deref() == Some(first.signature.as_str())).then_some(first)
}

impl App {
    pub async fn walk(self: &Arc<Self>, target: &str, spec: WalkSpec) -> Result<WalkReport, super::JobError> {
        let since = self.now() - spec.days * 86_400;
        let mut report = WalkReport { target: target.to_string(), days: spec.days, min_lamports: spec.min_lamports, ..WalkReport::default() };
        let mut seen: BTreeSet<String> = BTreeSet::from([target.to_string()]);
        let mut queue: VecDeque<(String, u32)> = VecDeque::from([(target.to_string(), 0)]);

        while let Some((address, hops)) = queue.pop_front() {
            if report.visited >= spec.wallets {
                report.cut_short = Some(format!("the wallet limit of {}", spec.wallets));
                break;
            }
            if report.credits >= spec.credits {
                report.cut_short = Some(format!("the credit cap of {}", spec.credits));
                break;
            }
            let sample = self.sample_wallet(&address, SAMPLE_SIGNATURES, SAMPLE_TXS, Some(since), Lane::Forensics).await?;
            report.visited += 1;
            report.credits += sample.credits;

            // Is this wallet itself a deposit address? Then the trail ends here.
            if hops > 0
                && let Some(sweep) = self.sweep_target(&sample).await
            {
                let senders: Vec<String> = sample.senders().into_iter().map(str::to_string).collect();
                let personal = senders.len() <= self.settings.deposit_max_senders;
                let (exchange, unnamed) = match sweep {
                    Sweep::Named(exchange) => (exchange, None),
                    Sweep::Unnamed(service) => (UNNAMED.to_string(), Some(service)),
                };
                report.deposits.push(FoundDeposit { address, exchange, hops, senders, personal, unnamed });
                continue;
            }
            // One hop out: an address whose very first funds came from the target.
            // Once it has moved money it is a wallet; until then it may be a
            // deposit address its exchange has not swept yet.
            if hops == 1
                && let Some(first) = first_funding(&sample)
                && first.counterparty == target
            {
                let mut amount = Amount::default();
                amount.add(first.mint.as_deref(), first.amount_raw);
                if sample.outs().next().is_some() || !sample.trades.is_empty() {
                    report.successors.push((address.clone(), first.signature.clone(), amount));
                } else {
                    report.untouched.push((address.clone(), first.signature.clone(), amount, sample.signatures));
                }
            }
            let flows = shares(&sample);
            if flows.len() > HUB_COUNTERPARTIES {
                // Pays or collects from a crowd: a service. Not followed, and remembered.
                self.learn_hub(&address, flows.len()).await;
                continue;
            }
            let (needed, branch) = (SHARE_BY_HOP[(hops as usize).min(SHARE_BY_HOP.len() - 1)], if hops == 0 { BRANCH_TARGET } else { BRANCH });
            let mut followed = 0;
            for Share { who, inflow, outflow, share } in flows {
                let volume = inflow.plus(outflow);
                let floor = volume.lamports >= FLOOR_LAMPORTS || volume.usd_raw >= FLOOR_USD_RAW;
                if !floor || volume.lamports < spec.min_lamports {
                    continue;
                }
                if let Some(exchange) = self.exchange_of(&who) {
                    if !inflow.is_zero() {
                        report.withdrawals.push((address.clone(), exchange, inflow));
                    }
                    continue;
                }
                if self.labels.get(&who).is_some() || share < needed {
                    continue;
                }
                if !inflow.is_zero() {
                    report.edges.push((who.clone(), address.clone(), inflow, hops + 1));
                }
                if !outflow.is_zero() {
                    report.edges.push((address.clone(), who.clone(), outflow, hops + 1));
                }
                if hops < spec.hops && followed < branch && seen.insert(who.clone()) {
                    queue.push_back((who, hops + 1));
                    followed += 1;
                }
            }
        }
        Ok(report)
    }

    /// Runs a walk for whoever asked, tags what it found and reports back.
    pub(crate) async fn job_walk(self: &Arc<Self>, job: &Job) -> JobResult {
        let target = job.subject.as_str();
        let days = job.payload.get("days").and_then(Value::as_i64).unwrap_or(self.settings.walk_days);
        let min_lamports = job.payload.get("min_lamports").and_then(Value::as_u64).unwrap_or(self.settings.walk_min_lamports);
        let scan = job.payload.get("scan").and_then(Value::as_bool).unwrap_or(false);
        let spec = if scan { self.settings.scan_spec() } else { self.settings.walk_spec(days, min_lamports) };
        let mut report = self.walk(target, spec).await?;
        report.scan = scan;

        // Tag what was found, when the target belongs to an entity.
        let entity = self.store.wallet(target).await?.filter(|w| w.state == WalletState::Linked).and_then(|w| w.entity_id);
        let (mut tagged, mut proposed) = (0, 0);
        if let Some(entity) = entity {
            for found in &report.deposits {
                if self.store.deposit(&found.address).await?.is_some() {
                    continue;
                }
                // One hop out, the target paid in itself: the full deposit
                // test applies and the address becomes a tripwire. Further
                // out, the address is someone's on the trail, not provably
                // the target's, so its senders are leads and not proof.
                // An unnamed service could be anything that collects from many
                // addresses, so its deposit addresses wait for a name.
                let direct = found.hops == 1 && found.senders.iter().any(|s| s == target);
                let status = match (direct, found.personal, found.unnamed.is_some()) {
                    (_, false, _) => DepositStatus::Rejected,
                    (true, true, false) => DepositStatus::Qualified,
                    _ => DepositStatus::Pending,
                };
                let deposit = DepositAddr { address: found.address.clone(), entity_id: entity, exchange: found.exchange.clone(), status, senders: found.senders.len() as i32, first_seen: self.now() };
                self.store.put_deposit(&deposit).await?;
                tagged += 1;
                if let Some(service) = found.unnamed.as_deref().filter(|_| found.personal) {
                    self.hold_unnamed(&deposit, service, direct, &found.senders, target).await?;
                    continue;
                }
                for sender in found.senders.iter().filter(|s| s.as_str() != target) {
                    match status {
                        DepositStatus::Qualified => self.deposit_proof(sender, &deposit, "").await?,
                        DepositStatus::Pending => {
                            self.add_evidence(
                                sender,
                                entity,
                                kind::SHARED_SINK,
                                None,
                                Vec::new(),
                                json!({ "sink": found.address, "exchange": found.exchange, "via": "walk" }),
                                Unique::Key(found.address.clone()),
                            )
                            .await?;
                        }
                        DepositStatus::Rejected => {}
                    }
                }
            }
            for (address, signature, amount, seen) in &report.untouched {
                let (mint, raw) = if amount.usd_raw > 0 { (Some(USDC_MINT), amount.usd_raw) } else { (None, amount.lamports) };
                let payload = json!({ "from": target, "linked": true, "mint": mint, "amount": raw, "signature": signature, "at": self.now() });
                self.watch_dormant(address, entity, payload, *seen).await;
            }
            for (wallet, signature, amount) in &report.successors {
                if self.store.wallet(wallet).await?.is_some_and(|w| w.state == WalletState::Linked && w.entity_id == Some(entity)) {
                    continue;
                }
                let details = json!({ "funder": target, "lamports": amount.lamports, "usd_raw": amount.usd_raw, "via": "walk" });
                if self.add_evidence(wallet, entity, kind::DIRECT_FUNDING, None, vec![signature.clone()], details, Unique::Key(signature.clone())).await?.is_some() {
                    proposed += 1;
                }
            }
            if tagged > 0 {
                self.refresh.notify_one();
            }
        }
        if let Some(chat) = job.payload.get("chat").and_then(Value::as_i64) {
            self.notifier.notify(chat, &cards::walk_card(&report, entity, tagged, proposed)).await;
        }
        self.store.put_doc("walk", target, &json!({ "at": self.now(), "visited": report.visited, "credits": report.credits, "deposits": report.deposits.iter().map(|d| json!({ "address": d.address, "exchange": d.exchange, "hops": d.hops, "senders": d.senders.len() })).collect::<Vec<_>>() }), self.now()).await?;
        Ok(JobEnd::Done)
    }
}
