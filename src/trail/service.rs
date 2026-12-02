//! The service gate: is an address a person, or a service such as an
//! exchange hot wallet? A service is never anyone's wallet, so no funding
//! evidence is written for one.
//!
//! Two looks, the second only when the first says busy. Density: a full
//! page of signatures inside a few hours. Breadth: many distinct transfer
//! counterparties in a sample. A trading bot is busy but narrow (its
//! swaps are not transfers), so it stays a person.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::app::App;
use crate::obs::budget::Lane;

/// Signatures listed for the density look.
pub const SERVICE_PAGE: usize = 1_000;
/// A full page inside this span is busy. Two days, not hours: a smaller
/// exchange's withdrawal wallet does about a thousand a day (measured on
/// one in December 2026), and breadth still tells a trading bot from it.
pub const SERVICE_SPAN_S: i64 = 48 * 3_600;
/// How long an answer is kept.
pub const SERVICE_CACHE_S: i64 = 7 * 86_400;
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
        {
            return Some(service);
        }
        let rows = self.rpc.get_signatures(address, None, SERVICE_PAGE, Lane::Forensics).await.ok()?;
        // The same listing says how old the wallet is: kept for the screens.
        self.note_born(address, &rows, SERVICE_PAGE).await;
        let times: Vec<i64> = rows.iter().filter_map(|r| r.block_time).collect();
        let busy = rows.len() >= SERVICE_PAGE && times.iter().max().zip(times.iter().min()).is_some_and(|(newest, oldest)| newest - oldest <= SERVICE_SPAN_S);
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
        let _ = self.store.put_doc("service", address, &json!({ "service": service, "at": now }), now).await;
        Some(service)
    }
}
