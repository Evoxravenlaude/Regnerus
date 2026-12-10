//! The service gate: is an address a person, or a service such as an
//! exchange hot wallet? A service is never anyone's wallet, so no funding
//! evidence is written for one.
//!
//! Two looks, the second only when the first says busy. Busy: a full page
//! of signatures, a thousand or more. Breadth: many distinct transfer
//! counterparties in a sample of the latest. A trading bot is busy but
//! narrow (its swaps are not transfers), so it stays a person.
//!
//! The first look used to ask for the full page inside two days. Traced
//! by hand in December 2026, two services that collect from one-time
//! payment addresses did a thousand transactions over a longer stretch
//! than that and passed as people, so the page being full is now enough
//! to take the second look. It costs 26 calls more, once a week, for a
//! wallet with a long history.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::app::App;
use crate::obs::budget::Lane;

/// Signatures listed for the density look.
pub const SERVICE_PAGE: usize = 1_000;
/// How long an answer is kept.
pub const SERVICE_CACHE_S: i64 = 7 * 86_400;
/// The rules an answer was given under. An answer kept from older rules is
/// asked again: the one a changed rule would now give differently is
/// exactly the one that must not be trusted.
pub const SERVICE_RULES: i64 = 2;
/// More distinct transfer counterparties than this in the sample is a service.
const BROAD: usize = 20;
const SAMPLE_SIGNATURES: usize = 40;
const SAMPLE_TXS: usize = 25;

impl App {
    /// `Some(true)` for a service, `Some(false)` for a person, `None` when
    /// the node could not be asked. Only real answers are kept.
    pub async fn service_check(&self, address: &str) -> Option<bool> {
        if self.labels.get(address).is_some() {
            return Some(true);
        }
        let now = self.now();
        if let Ok(Some(doc)) = self.store.doc("service", address).await
            && let (Some(service), Some(at)) = (doc.get("service").and_then(Value::as_bool), doc.get("at").and_then(Value::as_i64))
            && now - at < SERVICE_CACHE_S
            && doc.get("rules").and_then(Value::as_i64) == Some(SERVICE_RULES)
        {
            return Some(service);
        }
        let rows = self.rpc.get_signatures(address, None, SERVICE_PAGE, Lane::Forensics).await.ok()?;
        // The same listing says how old the wallet is: kept for the screens.
        self.note_born(address, &rows, SERVICE_PAGE).await;
        let busy = rows.len() >= SERVICE_PAGE;
        let service = if busy {
            let sample = self.sample_wallet(address, SAMPLE_SIGNATURES, SAMPLE_TXS, None, Lane::Forensics).await.ok()?;
            let counterparties: BTreeSet<&str> = sample.flows.iter().map(|f| f.counterparty.as_str()).collect();
            if counterparties.len() > BROAD {
                self.learn_hub(address, counterparties.len()).await;
                true
            } else {
                false
            }
        } else {
            false
        };
        let _ = self.store.put_doc("service", address, &json!({ "service": service, "at": now, "rules": SERVICE_RULES }), now).await;
        Some(service)
    }
}
