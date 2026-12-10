//! Exit watch: where a watched wallet's money goes. Three things can be at
//! the other end: an exchange deposit address (proof for everyone who pays
//! into it), a fresh wallet (a successor), or a shared sink.

use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::{Value, json};

use super::payers::{payers_of, sweep_address};
use super::{JobEnd, JobResult, PAID_ONCE, Sweep, UNNAMED};
use crate::app::App;
use crate::chain::solana::tx::{ParsedTx, USDC_MINT, USDT_MINT, WSOL_MINT, extract_transfers};
use crate::identity::Unique;
use crate::identity::score::kind;
use crate::model::*;
use crate::obs::budget::Lane;
use crate::store::StoreResult;

/// More counterparties than this in one sample of 25 transactions is a service, not a person.
const HUB_COUNTERPARTIES: usize = 20;
const SAMPLE_SIGNATURES: usize = 40;
const SAMPLE_TXS: usize = 25;
/// Signatures listed to tell a test send to a fresh address from small change.
const TEST_SEND_LISTING: usize = 10;

fn is_quote_mint(mint: &str) -> bool {
    matches!(mint, WSOL_MINT | USDC_MINT | USDT_MINT)
}

impl App {
    /// Called for every new transfer of a watched wallet. Cheap checks run
    /// here; anything that needs the chain is queued.
    pub(crate) async fn on_transfer(self: &Arc<Self>, wallet: &Wallet, transfer: &Transfer) -> StoreResult<()> {
        let Some(entity) = wallet.entity_id else { return Ok(()) };
        if transfer.direction != Direction::Out || !matches!(wallet.state, WalletState::Linked | WalletState::Candidate) {
            return Ok(());
        }
        let dest = transfer.counterparty.as_str();
        let at = transfer.block_time.unwrap_or_else(|| self.now());
        let linked = wallet.state == WalletState::Linked;

        // A known deposit address: the cheapest and strongest case.
        if let Some(deposit) = self.store.deposit(dest).await? {
            if deposit.status != DepositStatus::Qualified {
                return Ok(());
            }
            if deposit.entity_id == entity && linked {
                if transfer.mint.is_none() {
                    let _ = self.record_cex_deposit(entity, &deposit.exchange, &wallet.address, transfer.amount_raw, at, &transfer.signature).await;
                }
            } else {
                self.deposit_proof(&wallet.address, &deposit, &transfer.signature).await?;
            }
            return Ok(());
        }
        let big_enough = match transfer.mint.as_deref() {
            None => transfer.amount_raw >= self.settings.exit_min_lamports,
            Some(USDC_MINT | USDT_MINT) => transfer.amount_raw >= self.settings.exit_min_usd_raw,
            Some(_) => true,
        };
        // Under the floor it may still be a test send: a trader seeding a new
        // wallet with a little first. Those are looked at, cheaply, below.
        if super::is_dust(transfer.mint.as_deref(), transfer.amount_raw) || self.labels.get(dest).is_some() || self.store.wallet(dest).await?.is_some_and(|w| w.entity_id == Some(entity)) {
            return Ok(());
        }
        let payload = json!({ "from": wallet.address, "linked": linked, "mint": transfer.mint, "amount": transfer.amount_raw, "signature": transfer.signature, "at": at, "small": !big_enough });
        // A moment's wait, so a deposit has time to be swept on.
        self.enqueue("inspect", dest, Some(entity), payload, 90).await;
        Ok(())
    }

    /// A wallet paid into an entity's qualified deposit address: proof.
    pub(crate) async fn deposit_proof(self: &Arc<Self>, sender: &str, deposit: &DepositAddr, signature: &str) -> StoreResult<()> {
        if self.labels.get(sender).is_some() {
            return Ok(());
        }
        // An exchange tops its deposit addresses up with gas from a wallet of
        // its own. That wallet pays into everyone's address: a service, and
        // proof of nothing.
        if !self.store.wallet(sender).await?.is_some_and(|w| w.state == WalletState::Linked) && self.service_check(sender).await == Some(true) {
            log::info!("{sender} pays into {} but is a service: no proof", deposit.address);
            return Ok(());
        }
        let details = json!({ "deposit": deposit.address, "exchange": deposit.exchange });
        let change = self.add_evidence(sender, deposit.entity_id, kind::DEPOSIT_PROOF, Some(100), vec![signature.to_string()], details, Unique::Key(deposit.address.clone())).await?;
        if change.is_some() {
            self.bump_proofs().await;
        }
        Ok(())
    }

    /// A transaction touched a deposit address the stream watches: whoever
    /// paid in belongs to the address's entity.
    pub(crate) async fn on_tripwire(self: &Arc<Self>, deposit: &DepositAddr, tx: &ParsedTx, signature: &str) -> StoreResult<usize> {
        let mut proofs = 0;
        for transfer in extract_transfers(tx, &deposit.address) {
            // Dust into a tripwire is a poisoner's calling card, not a deposit.
            if transfer.direction != Direction::In || super::is_dust(transfer.mint.as_deref(), transfer.amount_raw) {
                continue;
            }
            self.record_payment(&deposit.address, &deposit.exchange, &transfer.counterparty, transfer.mint.as_deref(), transfer.amount_raw, tx.block_time).await;
            let known = self.store.wallet(&transfer.counterparty).await?.is_some_and(|w| w.state == WalletState::Linked && w.entity_id == Some(deposit.entity_id));
            if !known {
                self.deposit_proof(&transfer.counterparty, deposit, signature).await?;
                // How new the wallet is, for the deposit screen: looked up off the stream.
                self.enqueue("born", &transfer.counterparty, Some(deposit.entity_id), json!({}), 0).await;
                proofs += 1;
            }
        }
        Ok(proofs)
    }

    /// An admin switches the watch on an address off (`on` false) or back
    /// on, and gets told what happened. A watched deposit address (a
    /// tripwire) leaves the stream: new payers are no longer linked, and
    /// what was found before stands. Watched again, everyone who paid in
    /// meanwhile is read. An address funded and not used yet, watched until
    /// it moves, is simply dropped.
    pub async fn set_watch(self: &Arc<Self>, address: &str, on: bool) -> StoreResult<String> {
        let name = crate::util::short(address);
        let Some(deposit) = self.store.deposit(address).await? else {
            if !on && self.store.doc(super::dormant::DORMANT, address).await?.is_some() {
                self.store.delete_doc(super::dormant::DORMANT, address).await?;
                return Ok(format!("Stopped watching {name}. It was funded and not used yet; its first move will go unnoticed."));
            }
            return Ok(format!("{name} is not an address the bot watches."));
        };
        let said = match (deposit.status, on) {
            (DepositStatus::Qualified, false) => {
                self.store.put_deposit(&DepositAddr { status: DepositStatus::Unwatched, ..deposit.clone() }).await?;
                format!("Stopped watching {name}. New payers are no longer linked to E#{}; what was found before stands.", deposit.entity_id)
            }
            (DepositStatus::Unwatched | DepositStatus::Removed, true) => {
                self.store.put_deposit(&DepositAddr { status: DepositStatus::Qualified, ..deposit.clone() }).await?;
                // Whoever paid in while it was off is read from its history,
                // and everyone who ever did is proven again where a removal
                // had taken that back.
                self.enqueue("payers", address, Some(deposit.entity_id), json!({ "again": true }), 0).await;
                if deposit.status == DepositStatus::Removed {
                    format!("Put {name} back on E#{}, watched. Everyone who paid into it is being read again.", deposit.entity_id)
                } else {
                    format!("Watching {name} again. Anyone who paid in meanwhile is being read.")
                }
            }
            (DepositStatus::Qualified, true) => return Ok(format!("{name} is watched already.")),
            (DepositStatus::Unwatched, false) => return Ok(format!("{name} is not watched.")),
            (DepositStatus::Removed, false) => return Ok(format!("{name} was removed: it is not watched.")),
            (DepositStatus::Pending | DepositStatus::Rejected, _) => return Ok(format!("{name} was never watched: only a trader's own deposit address at a named exchange is.")),
        };
        // The stream takes its addresses afresh.
        self.refresh.notify_one();
        log::info!("{address} of E#{}: watch {}", deposit.entity_id, if on { "on" } else { "off" });
        Ok(said)
    }

    /// The proofs a deposit address gave that still stand: one for each
    /// wallet tied to its trader for paying into it.
    pub(crate) async fn proofs_of_deposit(&self, deposit: &DepositAddr) -> StoreResult<Vec<Evidence>> {
        let rows = self.store.evidence_of_entity(deposit.entity_id).await?;
        Ok(rows.into_iter().filter(|row| row.kind == kind::DEPOSIT_PROOF && !row.voided && row.details.get("deposit").and_then(Value::as_str) == Some(deposit.address.as_str())).collect())
    }

    /// An admin takes a watched deposit address off its trader: it was not
    /// the trader's after all. It leaves the stream and the trader's pages,
    /// the proofs it gave are taken back and each wallet is judged again
    /// without them, and the record stays, marked, so nothing picks the
    /// address up again. `set_watch(address, true)` puts it back.
    pub async fn remove_deposit(self: &Arc<Self>, address: &str) -> StoreResult<String> {
        let name = crate::util::short(address);
        let Some(deposit) = self.store.deposit(address).await? else {
            if self.store.doc(super::dormant::DORMANT, address).await?.is_some() {
                self.store.delete_doc(super::dormant::DORMANT, address).await?;
                return Ok(format!("Removed {name}: it was funded and not used yet, and is no longer waited on."));
            }
            return Ok(format!("{name} is not an address the bot watches."));
        };
        let entity = deposit.entity_id;
        match deposit.status {
            DepositStatus::Qualified | DepositStatus::Unwatched => {}
            DepositStatus::Removed => return Ok(format!("{name} is removed already.")),
            DepositStatus::Pending | DepositStatus::Rejected => return Ok(format!("{name} was never watched, so there is nothing to remove: it proves nothing as it is.")),
        }
        let proofs = self.proofs_of_deposit(&deposit).await?;
        self.store.put_deposit(&DepositAddr { status: DepositStatus::Removed, ..deposit }).await?;
        let mut unlinked = 0;
        for row in &proofs {
            self.store.void_evidence_row(row.id).await?;
        }
        for row in &proofs {
            let was_linked = self.store.wallet(&row.wallet).await?.is_some_and(|w| w.state == WalletState::Linked);
            self.rejudge(&row.wallet, entity).await?;
            let still_linked = self.store.wallet(&row.wallet).await?.is_some_and(|w| w.state == WalletState::Linked && w.entity_id == Some(entity));
            unlinked += usize::from(was_linked && !still_linked);
        }
        self.refresh.notify_one();
        log::info!("{address} removed from E#{entity} by an admin: {} proofs taken back, {unlinked} wallets unlinked", proofs.len());
        Ok(match (proofs.len(), unlinked) {
            (0, _) => format!("Removed {name} from E#{entity}. No wallet was linked for paying into it."),
            (n, 0) => format!("Removed {name} from E#{entity}. {} judged again without it; all stay linked on other evidence.", crate::util::count(n, "wallet was", "wallets were")),
            (n, gone) => format!("Removed {name} from E#{entity}. {} judged again without it; {gone} no longer linked.", crate::util::count(n, "wallet was", "wallets were")),
        })
    }

    /// Looks at the far end of an outgoing transfer and decides what it is.
    pub(crate) async fn job_inspect(self: &Arc<Self>, job: &Job) -> JobResult {
        let dest = job.subject.as_str();
        let Some(entity) = job.entity_id else { return Ok(JobEnd::Done) };
        let from = App::payload_str(job, "from").to_string();
        let linked = job.payload.get("linked").and_then(Value::as_bool).unwrap_or(false);
        let mint = job.payload.get("mint").and_then(Value::as_str).map(str::to_string);
        let amount = App::payload_u64(job, "amount");
        let signature = App::payload_str(job, "signature").to_string();
        let at = job.payload.get("at").and_then(Value::as_i64).unwrap_or_else(|| self.now());
        // Queued from a wallet's whole history, not from a transfer seen live.
        let deep = job.payload.get("deep").and_then(Value::as_bool).unwrap_or(false);
        if self.labels.get(dest).is_some() {
            return Ok(JobEnd::Done);
        }
        if let Some(known) = self.store.deposit(dest).await? {
            // Settled already. One exception: an address set aside because
            // the trader had paid it a single time, and is paying again now.
            if !(known.exchange == PAID_ONCE && !deep) {
                return Ok(JobEnd::Done);
            }
        }
        // A small send is only worth reading when it was the first money the
        // address ever got. One short listing says so; nothing else is read.
        if job.payload.get("small").and_then(Value::as_bool) == Some(true) {
            let rows = self.rpc.get_signatures(dest, None, TEST_SEND_LISTING, Lane::Forensics).await?;
            let first_ever = rows.len() < TEST_SEND_LISTING && rows.last().is_some_and(|r| r.signature == signature);
            if !first_ever {
                return Ok(JobEnd::Done);
            }
        }
        // Later looks are not small any more: the listing has spoken.
        let mut later = job.payload.clone();
        later["small"] = json!(false);

        let sample = self.sample_wallet(dest, SAMPLE_SIGNATURES, SAMPLE_TXS, None, Lane::Forensics).await?;
        let senders: BTreeSet<String> = sample.senders().into_iter().map(str::to_string).collect();
        let counterparties: BTreeSet<&str> = sample.flows.iter().map(|f| f.counterparty.as_str()).collect();
        if counterparties.len() > HUB_COUNTERPARTIES {
            self.learn_hub(dest, counterparties.len()).await;
            return Ok(JobEnd::Done);
        }

        if let Some(sweep) = self.sweep_target(&sample).await {
            let personal = senders.len() <= self.settings.deposit_max_senders;
            // Who pays in, and how much, for the deposit screen; and how new they are.
            let (exchange_name, sweeps_to) = match &sweep {
                Sweep::Named(exchange) => (exchange.clone(), sweep_address(&sample)),
                Sweep::Unnamed(service) => (UNNAMED.to_string(), Some(service.clone())),
            };
            self.record_payers(dest, &exchange_name, sweeps_to.as_deref(), payers_of(&sample)).await;
            if personal {
                let payers: Vec<String> = senders.iter().cloned().collect();
                self.fill_born(&payers, self.settings.deposit_max_senders).await;
            }
            let exchange = match &sweep {
                Sweep::Named(exchange) => exchange.clone(),
                Sweep::Unnamed(service) => {
                    // How often the trader's wallets paid it, over the
                    // histories read; a payment seen live is one more.
                    let times = if linked { self.times_paid(entity, dest).await.map(|n| n + u32::from(!deep)) } else { None };
                    let once = times.map_or(senders.len() <= 1, |n| n <= 1);
                    let mut paid = super::walk::Amount::default();
                    paid.add(mint.as_deref(), amount);
                    let relay = super::history::Relay { address: dest.to_string(), to: service.clone(), amount: paid, at: Some(at) };
                    // A service known to hand this trader a new address per
                    // payment: one more of those, not a deposit address.
                    if linked && once && self.is_one_time_service(entity, service).await {
                        self.add_one_time(entity, service, &[relay]).await?;
                        return Ok(JobEnd::Done);
                    }
                    // Paid in by a linked wallet, but swept to a service with
                    // no name: held until an admin names the service.
                    if linked {
                        let status = if personal { DepositStatus::Pending } else { DepositStatus::Rejected };
                        let deposit = DepositAddr { address: dest.to_string(), entity_id: entity, exchange: UNNAMED.to_string(), status, senders: senders.len() as i32, first_seen: self.now() };
                        self.store.put_deposit(&deposit).await?;
                        if personal {
                            let senders: Vec<String> = senders.iter().cloned().collect();
                            self.hold_unnamed(&deposit, service, true, &senders, &from).await?;
                            // Its own address at an exchange is paid again and
                            // again. Several here, paid a single time each, are
                            // the service's or other people's.
                            let live = (!deep && once).then_some(relay);
                            self.set_aside_paid_once(entity, service, live).await?;
                        }
                    }
                    return Ok(JobEnd::Done);
                }
            };
            if !linked {
                // A candidate with its own deposit address at an exchange
                // where the entity has another: weak evidence against.
                let theirs = self.store.deposits_of(entity).await?.into_iter().any(|d| d.exchange == exchange && d.status == DepositStatus::Qualified && d.address != dest);
                if personal && theirs {
                    self.add_evidence(&from, entity, kind::OTHER_DEPOSIT, None, vec![signature], json!({ "deposit": dest, "exchange": exchange }), Unique::Key(dest.to_string())).await?;
                }
                return Ok(JobEnd::Done);
            }
            let status = if personal { DepositStatus::Qualified } else { DepositStatus::Rejected };
            let deposit = DepositAddr { address: dest.to_string(), entity_id: entity, exchange: exchange.clone(), status, senders: senders.len() as i32, first_seen: self.now() };
            self.store.put_deposit(&deposit).await?;
            log::info!("{dest} is a {exchange} deposit address of E#{entity}: {} senders, {status}", senders.len());
            if personal {
                // From now on the stream watches it, and everyone who already paid in is settled.
                self.refresh.notify_one();
                for sender in &senders {
                    let own = self.store.wallet(sender).await?.is_some_and(|w| w.state == WalletState::Linked && w.entity_id == Some(entity));
                    if !own {
                        let paid = sample.flows.iter().find(|f| f.direction == Direction::In && &f.counterparty == sender).map(|f| f.signature.clone()).unwrap_or_default();
                        self.deposit_proof(sender, &deposit, &paid).await?;
                    }
                }
                if mint.is_none() && !deep {
                    self.record_cex_deposit(entity, &exchange, &from, amount, at, &signature).await?;
                }
                // The sample holds its latest payments only: everyone who
                // ever paid in is read next.
                self.enqueue("payers", dest, Some(entity), json!({}), 0).await;
            }
            return Ok(JobEnd::Done);
        }
        if sample.outs().next().is_none() && sample.trades.is_empty() && sample.signatures <= 3 {
            // Nothing has left it: a wallet not used yet, or a deposit address
            // its exchange has not swept (many sweep only when a trade or a
            // withdrawal needs the funds). Nothing is concluded; it is watched
            // cheaply until it moves, and the movement decides. A payment
            // found in an old history that has sat for longer than the whole
            // watch lasts is not waited on: it would have moved by now.
            let since = job.payload.get("last").and_then(Value::as_i64).unwrap_or(at);
            let sat_out = deep && self.now() - since > super::dormant::WATCH_S;
            if linked && !sat_out {
                self.watch_dormant(dest, entity, later, sample.signatures).await;
            }
            return Ok(JobEnd::Done);
        }
        if !linked {
            return Ok(JobEnd::Done);
        }

        match mint.as_deref().filter(|m| !is_quote_mint(m)) {
            Some(token) => {
                // Hand-off: the entity bought the token, sent it here, and this wallet sold it.
                let bought = self.store.trades_of_mint(token, 0, 500).await?.iter().any(|t| t.side == Side::Buy && t.entity_id == Some(entity));
                let sold = sample.trades.iter().any(|t| t.side == Side::Sell && t.mint == token);
                if bought && sold {
                    self.add_evidence(dest, entity, kind::TOKEN_HANDOFF, None, vec![signature.clone()], json!({ "mint": token, "from": from }), Unique::Key(signature)).await?;
                } else if bought {
                    return Ok(JobEnd::Later(1_800, later));
                }
            }
            None => {
                // SOL or dollars. A fresh wallet whose first funds came from
                // the entity is a successor, whichever it was sent.
                let first_in = sample.flows.iter().rev().find(|f| f.direction == Direction::In && matches!(f.mint.as_deref(), None | Some(USDC_MINT | USDT_MINT)));
                let fresh = sample.complete && first_in.is_some_and(|f| f.counterparty == from);
                if fresh {
                    self.add_evidence(dest, entity, kind::DIRECT_FUNDING, None, vec![signature.clone()], json!({ "funder": from, "lamports": amount, "mint": mint }), Unique::Key(signature)).await?;
                } else if deep {
                    // An established wallet the trader paid at some point in
                    // its history. Who first funded it says whether it is the
                    // trader's own: that is looked up, and nothing is read
                    // into who else happens to pay it.
                    self.enqueue("trace_back", dest, Some(entity), json!({ "hops": 0 }), 0).await;
                } else if mint.is_none() && senders.len() <= self.settings.deposit_max_senders {
                    // Its first funds may still have come from the trader, long ago.
                    self.enqueue("trace_back", dest, Some(entity), json!({ "hops": 0 }), 0).await;
                    // An established plain wallet that few others pay: a shared exit sink.
                    self.store.put_doc("sink", dest, &json!({ "entity": entity, "from": from }), self.now()).await?;
                    for sender in senders.iter().filter(|s| **s != from) {
                        if self.labels.get(sender).is_some() || self.store.wallet(sender).await?.is_some_and(|w| w.entity_id == Some(entity) && w.state == WalletState::Linked) {
                            continue;
                        }
                        let paid = sample.flows.iter().find(|f| f.direction == Direction::In && &f.counterparty == sender).map(|f| f.signature.clone()).unwrap_or_default();
                        self.add_evidence(sender, entity, kind::SHARED_SINK, None, vec![paid], json!({ "sink": dest }), Unique::Key(dest.to_string())).await?;
                    }
                }
                // Dollars to an established plain wallet: a payment, not a trail.
            }
        }
        Ok(JobEnd::Done)
    }
}
