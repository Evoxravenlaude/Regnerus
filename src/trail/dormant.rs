//! Addresses that received money and never moved it.
//!
//! An untouched address is two things at once: a wallet nobody has used
//! yet, or an exchange deposit address the exchange has not swept. Many
//! exchanges sweep a deposit address only when a trade or a withdrawal needs
//! the funds, which can be weeks. So nothing is concluded while it sits:
//! no evidence, only a cheap listing of its signatures now and then. When
//! it moves, the exit watch looks at it again and the movement decides:
//! swept to an exchange, it was a deposit address; spent or traded, it was a
//! wallet.

use std::sync::Arc;

use serde_json::{Value, json};

use super::{JobEnd, JobResult};
use crate::app::App;
use crate::model::*;
use crate::obs::budget::Lane;

/// When an untouched address is listed again: an hour after it was found,
/// then six hours, a day, two, four, a week, two weeks and a month later.
/// Eight listings over about two months.
pub const SCHEDULE_S: [i64; 8] = [3_600, 6 * 3_600, 86_400, 2 * 86_400, 4 * 86_400, 7 * 86_400, 14 * 86_400, 30 * 86_400];
/// How long the watch lasts, first look to last.
pub const WATCH_S: i64 = 3_600 + 6 * 3_600 + 86_400 + 2 * 86_400 + 4 * 86_400 + 7 * 86_400 + 14 * 86_400 + 30 * 86_400;
/// Signatures listed per look: enough to see that something new happened.
const LISTING: usize = 10;
/// `docs` kind of an address being watched, keyed by the address: what the
/// screens list as "funded, not used yet".
pub const DORMANT: &str = "dormant";

impl App {
    /// Starts watching an untouched address. `payload` is the exit watch's:
    /// who paid it (`from`), with what (`mint`, `amount`) and in which
    /// transaction (`signature`). `seen` is how many signatures it had.
    pub(crate) async fn watch_dormant(&self, address: &str, entity: EntityId, mut payload: Value, seen: usize) {
        payload["seen"] = json!(seen);
        payload["small"] = json!(false);
        let record =
            json!({ "entity": entity, "from": payload.get("from"), "mint": payload.get("mint"), "amount": payload.get("amount"), "at": payload.get("at").cloned().unwrap_or(json!(self.now())) });
        let _ = self.store.put_doc(DORMANT, address, &record, self.now()).await;
        self.enqueue("dormant", address, Some(entity), payload, SCHEDULE_S[0]).await;
    }

    /// One look at a dormant address: has anything happened since?
    pub(crate) async fn job_dormant(self: &Arc<Self>, job: &Job) -> JobResult {
        let address = job.subject.as_str();
        if self.labels.get(address).is_some() || self.store.deposit(address).await?.is_some() {
            self.store.delete_doc(DORMANT, address).await?;
            return Ok(JobEnd::Done);
        }
        // Its record is gone: an admin stopped the watch.
        if self.store.doc(DORMANT, address).await?.is_none() {
            return Ok(JobEnd::Done);
        }
        let seen = App::payload_u64(job, "seen") as usize;
        let rows = self.rpc.get_signatures(address, None, LISTING, Lane::Forensics).await?;
        if rows.len() > seen {
            // It moved: the exit watch decides what it was, from the movement.
            let mut payload = job.payload.clone();
            payload["moved"] = json!(true);
            self.store.delete_doc(DORMANT, address).await?;
            self.enqueue("inspect", address, job.entity_id, payload, 0).await;
            return Ok(JobEnd::Done);
        }
        // `attempts` counts this look; the first wait was taken when queued.
        match SCHEDULE_S.get(job.attempts.max(1) as usize) {
            Some(wait) => Ok(JobEnd::Later(*wait, job.payload.clone())),
            None => {
                // Two months untouched: no longer worth listing.
                self.store.delete_doc(DORMANT, address).await?;
                Ok(JobEnd::Done)
            }
        }
    }
}
