//! Deposit addresses that sweep to a service nobody has named yet.
//!
//! The deposit test needs to know where an address sweeps. When that is a
//! labelled exchange, paying into the address is proof. When it is only an
//! address the service gate calls a service, it may be an exchange, or a
//! payment processor, or a casino: its personal deposit addresses are held
//! as leads, their senders get evidence and not links, and the admins are
//! asked once to name the service. Naming it as an exchange settles every
//! held address at once.

use std::sync::Arc;

use serde_json::{Value, json};

use super::UNNAMED;
use crate::app::App;
use crate::identity::Unique;
use crate::identity::score::kind;
use crate::model::*;
use crate::store::StoreResult;

/// `docs` kind of a held deposit address, keyed by the address.
pub const HELD: &str = "pendingdep";
/// `docs` kind recording that the admins were asked about a service.
pub(crate) const ASKED: &str = "labelask";

impl App {
    /// Holds a personal deposit address of an unnamed service: its senders
    /// (except `target`, whose walk or watch found it) get lead evidence,
    /// and the admins are asked to name the service, once per service.
    /// `direct` is whether the entity's own wallet paid in.
    pub(crate) async fn hold_unnamed(self: &Arc<Self>, deposit: &DepositAddr, service: &str, direct: bool, senders: &[String], target: &str) -> StoreResult<()> {
        let now = self.now();
        let record = json!({ "deposit": deposit.address, "entity": deposit.entity_id, "service": service, "direct": direct, "senders": senders });
        self.store.put_doc(HELD, &deposit.address, &record, now).await?;
        for sender in senders.iter().filter(|s| s.as_str() != target) {
            if self.store.wallet(sender).await?.is_some_and(|w| w.state == WalletState::Linked && w.entity_id == Some(deposit.entity_id)) {
                continue;
            }
            let details = json!({ "sink": deposit.address, "exchange": UNNAMED, "service": service });
            self.add_evidence(sender, deposit.entity_id, kind::SHARED_SINK, None, Vec::new(), details, Unique::Key(deposit.address.clone())).await?;
        }
        if self.store.doc(ASKED, service).await?.is_none() {
            self.store.put_doc(ASKED, service, &json!({ "deposit": deposit.address, "entity": deposit.entity_id, "at": now }), now).await?;
            let label = self.store.entity(deposit.entity_id).await?.map(|e| e.label).unwrap_or_default();
            let card = crate::bot::case::name_exchange_card(service, &deposit.address, deposit.entity_id, &label, None);
            let summary = format!("❓ {} needs its exchange named", crate::bot::cards::addr_link(&deposit.address));
            for admin in &self.settings.admin_ids {
                if !self.hold_for_case(*admin, deposit.entity_id, &summary, &card) {
                    self.notifier.alert(*admin, &card).await;
                }
            }
        }
        log::info!("{} held as a deposit address of unnamed service {service} for E#{}", deposit.address, deposit.entity_id);
        Ok(())
    }

    /// An admin named `service` as `exchange`: every deposit address held
    /// for it takes the name, and the ones an entity paid into itself become
    /// tripwires, which links their senders by proof. Returns how many did.
    pub async fn promote_unnamed(self: &Arc<Self>, service: &str, exchange: &str) -> StoreResult<usize> {
        let mut promoted = 0;
        for (key, record) in self.store.docs(HELD, "", 5_000).await? {
            if record.get("service").and_then(Value::as_str) != Some(service) {
                continue;
            }
            self.store.delete_doc(HELD, &key).await?;
            self.rename_book(&key, exchange).await;
            let Some(mut deposit) = self.store.deposit(&key).await? else { continue };
            deposit.exchange = exchange.to_string();
            if record.get("direct").and_then(Value::as_bool) == Some(true) && deposit.status == DepositStatus::Pending {
                deposit.status = DepositStatus::Qualified;
            }
            self.store.put_deposit(&deposit).await?;
            if deposit.status != DepositStatus::Qualified {
                continue;
            }
            promoted += 1;
            self.enqueue("payers", &deposit.address, Some(deposit.entity_id), json!({}), 0).await;
            let senders = record.get("senders").and_then(Value::as_array).cloned().unwrap_or_default();
            for sender in senders.iter().filter_map(Value::as_str) {
                let own = self.store.wallet(sender).await?.is_some_and(|w| w.state == WalletState::Linked && w.entity_id == Some(deposit.entity_id));
                if !own {
                    self.deposit_proof(sender, &deposit, "").await?;
                }
            }
            log::info!("{} is a {exchange} deposit address of E#{}: a tripwire now", deposit.address, deposit.entity_id);
        }
        if promoted > 0 {
            self.refresh.notify_one();
        }
        Ok(promoted)
    }

    /// Deposit addresses held for a service the label book has a name for
    /// by now (the built-in exchange list grew in an upgrade, or the labels
    /// file did) take that name, as if an admin had given it, and nobody is
    /// left waiting on the question. Run at startup. Returns how many
    /// became tripwires.
    pub async fn name_held(self: &Arc<Self>) -> StoreResult<usize> {
        let mut services = std::collections::BTreeSet::new();
        for (_, record) in self.store.docs(HELD, "", 5_000).await? {
            if let Some(service) = record.get("service").and_then(Value::as_str) {
                services.insert(service.to_string());
            }
        }
        let mut promoted = 0;
        for service in services {
            let Some(exchange) = self.exchange_of(&service) else { continue };
            promoted += self.promote_unnamed(&service, &exchange).await?;
            self.store.delete_doc(ASKED, &service).await?;
            log::info!("{service} is known as {exchange} now: the deposit addresses held for it are named");
        }
        Ok(promoted)
    }

    /// An admin says `service` is not an exchange. It stays a service (a hub,
    /// never anyone's wallet), and the deposit addresses held for it are set
    /// aside: no tripwire. The lead evidence their senders got stays a lead.
    pub async fn dismiss_unnamed(self: &Arc<Self>, service: &str) -> StoreResult<usize> {
        let label = Label { address: service.to_string(), class: LabelClass::Hub, name: "not an exchange (admin)".to_string(), source: "admin".to_string() };
        self.store.put_label(&label).await?;
        self.labels.set(label);
        let mut set_aside = 0;
        for (key, record) in self.store.docs(HELD, "", 5_000).await? {
            if record.get("service").and_then(Value::as_str) != Some(service) {
                continue;
            }
            self.store.delete_doc(HELD, &key).await?;
            self.rename_book(&key, "not an exchange").await;
            if let Some(deposit) = self.store.deposit(&key).await? {
                self.store.put_deposit(&DepositAddr { status: DepositStatus::Rejected, ..deposit }).await?;
                set_aside += 1;
            }
        }
        Ok(set_aside)
    }
}
