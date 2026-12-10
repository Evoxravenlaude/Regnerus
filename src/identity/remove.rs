//! Removing a trader for good. Retiring one keeps everything and only
//! stops the watch; this takes every row, note and cache kept about the
//! trader, so the same wallet can be tracked again from nothing.

use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::Value;

use crate::app::App;
use crate::model::*;
use crate::store::StoreResult;
use crate::trail::dormant::DORMANT;
use crate::trail::history::{DEPOSIT_LEDGER, LEDGER, ONE_TIME};
use crate::trail::payers::PAYERS;
use crate::trail::unnamed::{ASKED, HELD};
use crate::trail::walk::SCAN_QUEUED;

/// What a trader has, and so what goes with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removal {
    pub entity: Entity,
    pub linked: usize,
    pub possible: usize,
    pub deposits: usize,
    pub followers: usize,
    /// Copies of it still open: on paper, and with real money.
    pub paper_open: usize,
    pub live_open: usize,
}

pub enum Removed {
    Gone(Removal),
    /// Real money is still in copies of this trader. They are closed first:
    /// a copy with no trader left to follow would never hear its sells.
    LiveOpen(Removal),
    Missing,
}

/// Notes kept under a wallet's or a deposit address's own address. These
/// are what a second tracking of the same wallet would trip over (a history
/// "already read", a trail "already walked"), so each is deleted by name.
const BY_ADDRESS: &[&str] = &[LEDGER, DEPOSIT_LEDGER, PAYERS, HELD, "depcursor", DORMANT, SCAN_QUEUED, "funder", "walk", "snapshot", "casenote"];

/// Notes that name the trader inside, or in their key next to something
/// else: found by reading the kind through.
const BY_READING: &[&str] = &[DORMANT, SCAN_QUEUED, HELD, ASKED, "snapshot", "sink", "cexflow", "cexfund", "review", "mergehint", "follow_size", "copytask", "cobuy", "crowd", "anchor"];

/// Notes of one kind read in one go.
const READ_LIMIT: i64 = 100_000;

/// Whether a note is about this trader: named in it, or in its key.
fn about(kind: &str, key: &str, value: &Value, id: EntityId, addresses: &BTreeSet<String>) -> bool {
    let named = value.get("entity").and_then(Value::as_i64) == Some(id);
    let id = id.to_string();
    let mut parts = key.split(':');
    match kind {
        // `{exchange}:{wallet}`: what an exchange paid one of its wallets.
        "cexfund" => parts.nth(1).is_some_and(|wallet| addresses.contains(wallet)),
        // `{wallet}:{time}`
        "review" => named || parts.next().is_some_and(|wallet| addresses.contains(wallet)),
        // `{one trader}:{another}`
        "mergehint" => parts.any(|part| part == id),
        // `{account}:{trader}`, `{mint}:{trader}`, `{buyer}:{trader}:{mint}`
        "follow_size" | "copytask" | "crowd" | "cobuy" => parts.nth(1) == Some(id.as_str()),
        // `{account}:e:{trader}`: the card a scan of it redraws.
        "anchor" => key.ends_with(&format!(":e:{id}")),
        _ => named,
    }
}

impl App {
    /// What removing a trader would take with it. `None`: no such trader.
    pub async fn removal_of(&self, id: EntityId) -> StoreResult<Option<Removal>> {
        let Some(entity) = self.store.entity(id).await? else { return Ok(None) };
        let wallets = self.store.wallets_of(id).await?;
        let open: Vec<Position> = self.store.open_positions().await?.into_iter().filter(|p| p.entity_id == id && p.account != SHADOW_ACCOUNT).collect();
        Ok(Some(Removal {
            entity,
            linked: wallets.iter().filter(|w| w.state == WalletState::Linked).count(),
            possible: wallets.iter().filter(|w| w.state == WalletState::Candidate).count(),
            deposits: self.store.deposits_of(id).await?.iter().filter(|d| !matches!(d.status, DepositStatus::Rejected | DepositStatus::Removed)).count(),
            followers: self.store.follows_of_entity(id).await?.iter().filter(|f| f.mode != FollowMode::Off).count(),
            paper_open: open.iter().filter(|p| p.mode != PositionMode::Live).count(),
            live_open: open.iter().filter(|p| p.mode == PositionMode::Live).count(),
        }))
    }

    /// Removes a trader and everything kept about it. Its wallets are
    /// unknown to the bot afterwards: pasting one starts a new case.
    pub async fn remove_entity(self: &Arc<Self>, id: EntityId) -> StoreResult<Removed> {
        // No job runs meanwhile: one in the middle of this trader's history
        // would write its notes back after they were deleted.
        let _idle = self.job_gate.lock().await;
        let Some(removal) = self.removal_of(id).await? else { return Ok(Removed::Missing) };
        if removal.live_open > 0 {
            return Ok(Removed::LiveOpen(removal));
        }
        // Paper copies are sold at what the market gives now. One that
        // cannot be sold stays open under its owner's own exit rules.
        for position in self.store.open_positions().await? {
            if position.entity_id == id && position.account != SHADOW_ACCOUNT && position.status == PositionStatus::Open {
                self.close_copy(position.id, 1.0, "trader_removed").await;
            }
        }
        let wallets: Vec<String> = self.store.wallets_of(id).await?.into_iter().map(|w| w.address).collect();
        let deposits: Vec<String> = self.store.deposits_of(id).await?.into_iter().map(|d| d.address).collect();
        if !self.store.delete_entity(id).await? {
            return Ok(Removed::Missing);
        }
        self.refresh.notify_one();
        let addresses: BTreeSet<String> = wallets.iter().chain(&deposits).cloned().collect();
        let notes = self.forget_notes(id, &addresses).await?;
        // What this process remembers of it.
        {
            let mut processed = self.processed.lock();
            for wallet in &wallets {
                processed.forget_wallet(wallet);
            }
        }
        self.portfolios.lock().remove(&id);
        *self.blocs_cache.lock() = None;
        self.quiet.lock().retain(|(_, trader), _| *trader != id);
        let anchor = format!("e:{id}");
        self.pending_anchor.lock().retain(|_, waiting| *waiting != anchor);
        log::info!("{} removed: {} wallets, {} deposit addresses, {notes} notes", removal.entity.tag(), wallets.len(), deposits.len());
        Ok(Removed::Gone(removal))
    }

    /// Deletes every note about a removed trader. Returns how many.
    async fn forget_notes(&self, id: EntityId, addresses: &BTreeSet<String>) -> StoreResult<usize> {
        let mut gone = 0;
        for address in addresses {
            for kind in BY_ADDRESS {
                gone += self.store.delete_doc(kind, address).await? as usize;
            }
        }
        for kind in BY_READING {
            for (key, value) in self.store.docs(kind, "", READ_LIMIT).await? {
                if about(kind, &key, &value, id, addresses) {
                    gone += self.store.delete_doc(kind, &key).await? as usize;
                }
            }
        }
        // Keyed by the trader itself.
        let key = id.to_string();
        for kind in ["lost", "copygate"] {
            gone += self.store.delete_doc(kind, &key).await? as usize;
        }
        for (key, _) in self.store.docs(ONE_TIME, &format!("{id}:"), READ_LIMIT).await? {
            gone += self.store.delete_doc(ONE_TIME, &key).await? as usize;
        }
        Ok(gone)
    }
}
