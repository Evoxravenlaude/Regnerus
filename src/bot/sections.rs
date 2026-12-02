//! The two sections behind the home screen (forensics, copy trading), the
//! "Follow a trader" wizard and a copy task's page, after Dawn's copy suite.
//! These arrange what exists; the rules live in `trade` and `trail`.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::app::App;
use crate::bot::cards;
use crate::bot::telegram::Card;
use crate::model::*;
use crate::store::StoreResult;

/// A "Follow a trader" in progress. Stored as `docs` kind `copydraft`, key the account.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CopyDraft {
    pub entity: Option<EntityId>,
    /// `fixed`, `pct` or `weight`, chosen at step 2.
    pub kind: Option<String>,
    pub sizing: Option<Sizing>,
    pub mode: Option<CopyMode>,
    pub min_mc_usd: Option<u64>,
}

fn lamports_of(text: &str) -> Option<u64> {
    text.trim().parse::<f64>().ok().filter(|sol| sol.is_finite() && *sol > 0.0 && *sol <= 100.0).map(|sol| (sol * 1e9).round() as u64)
}

/// A size of the given kind from its typed or preset value.
fn sizing_of(kind: &str, value: &str) -> Option<Sizing> {
    let value = value.trim().trim_end_matches(['%', 'x', 'X']);
    match kind {
        "fixed" => lamports_of(value).map(|lamports| Sizing::Fixed { lamports }),
        "pct" => value.parse::<f64>().ok().filter(|p| *p > 0.0 && *p <= 1_000.0).map(|p| Sizing::Percent { bps: (p * 100.0).round() as u32 }),
        "weight" => value.parse::<f64>().ok().filter(|w| (0.1..=10.0).contains(w)).map(|w| Sizing::Weighted { multiplier_pct: (w * 100.0).round() as u32 }),
        _ => None,
    }
}

impl App {
    /// Forensics: who is who.
    pub(crate) async fn forensics_section(&self) -> StoreResult<Card> {
        let entities = self.store.entities().await?.into_iter().filter(|e| e.status != EntityStatus::Retired).count();
        let candidates = self.store.wallets_in_state(WalletState::Candidate).await?.len();
        let tripwires = self.store.watched_deposits().await?.len();
        let unnamed = self.store.docs("pendingdep", "", 5_000).await?.len();
        Ok(cards::forensics_card(&cards::ForensicsView { entities, candidates, tripwires, unnamed, brain: self.brain().is_some() }))
    }

    /// The account's copy tasks: entities on auto, and paused ones that keep settings.
    async fn task_rows(&self, account: &Account) -> StoreResult<Vec<cards::TaskRow>> {
        let settings = self.trade_settings(account.id).await;
        let mut rows = Vec::new();
        for follow in self.store.follows_of_account(account.id).await? {
            let stored = self.store.doc("copytask", &format!("{}:{}", account.id, follow.entity_id)).await?.is_some();
            if follow.mode != FollowMode::Auto && !(follow.mode == FollowMode::Cards && stored) {
                continue;
            }
            let Some(entity) = self.store.entity(follow.entity_id).await? else { continue };
            let task = self.copy_task(account.id, entity.id).await;
            let fixed = self.store.doc("follow_size", &format!("{}:{}", account.id, entity.id)).await?.and_then(|v| v.as_u64()).unwrap_or(settings.size_lamports);
            rows.push(cards::TaskRow { entity, follow: follow.mode, task, fixed });
        }
        rows.sort_by_key(|r| (r.follow != FollowMode::Auto, r.entity.id));
        Ok(rows)
    }

    /// Copy trading: Dawn's Copytrade home.
    pub(crate) async fn copy_section(&self, account: &Account) -> StoreResult<Card> {
        let rows = self.task_rows(account).await?;
        let settings = self.trade_settings(account.id).await;
        let open = self.store.open_positions().await?.iter().filter(|p| p.account == account.id).count();
        Ok(cards::copy_home_card(&rows, settings.live && self.settings.is_live(), open))
    }

    async fn draft(&self, account: AccountId) -> CopyDraft {
        self.store.doc("copydraft", &account.to_string()).await.ok().flatten().and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
    }

    async fn save_draft(&self, account: AccountId, draft: &CopyDraft) -> StoreResult<()> {
        self.store.put_doc("copydraft", &account.to_string(), &json!(draft), self.now()).await
    }

    /// One step of the wizard, drawn from the draft: 1 trader, 2 kind of
    /// size, 3 amount, 4 what to copy, 5 minimum market cap, 6 review.
    async fn wizard_step(&self, account: &Account, step: u8, problem: Option<&str>) -> StoreResult<Card> {
        let draft = self.draft(account.id).await;
        Ok(match step {
            1 => {
                let entities: Vec<Entity> = self.store.entities().await?.into_iter().filter(|e| e.status != EntityStatus::Retired).take(10).collect();
                cards::wizard_trader_card(&entities)
            }
            2 => cards::wizard_kind_card(),
            3 => cards::wizard_amount_card(draft.kind.as_deref().unwrap_or("fixed"), problem),
            4 => cards::wizard_mode_card(),
            5 => cards::wizard_mincap_card(),
            _ => {
                let entity = match draft.entity {
                    Some(id) => self.store.entity(id).await?,
                    None => None,
                };
                let settings = self.trade_settings(account.id).await;
                let task = CopyTask { sizing: draft.sizing, max_lamports: None, mode: CopyModeSetting(draft.mode.unwrap_or(CopyMode::Mirror)), min_mc_usd: draft.min_mc_usd };
                cards::wizard_review_card(entity.as_ref(), &task, settings.size_lamports, &settings, self.settings.is_live())
            }
        })
    }

    /// A wizard button (`wz:...`). Returns `(toast, card, drawn in place)`.
    pub(crate) async fn wizard_callback(self: &Arc<Self>, account: &Account, parts: &[&str]) -> (String, Option<Card>, bool) {
        let result = self.wizard_inner(account, parts).await;
        match result {
            Ok(card) => (String::new(), Some(card), true),
            Err(error) => (format!("Something went wrong: {error}"), None, false),
        }
    }

    async fn wizard_inner(self: &Arc<Self>, account: &Account, parts: &[&str]) -> StoreResult<Card> {
        let mut draft = self.draft(account.id).await;
        let step = match parts {
            ["start"] => {
                draft = CopyDraft::default();
                1
            }
            ["e", id] => {
                draft.entity = id.parse().ok();
                2
            }
            ["s", kind @ ("fixed" | "pct" | "weight")] => {
                draft.kind = Some(kind.to_string());
                3
            }
            ["v", kind, value] => match sizing_of(kind, value) {
                Some(sizing) => {
                    draft.sizing = Some(sizing);
                    4
                }
                None => 3,
            },
            ["m", mode] => match CopyMode::parse(mode) {
                Some(mode) => {
                    draft.mode = Some(mode);
                    5
                }
                None => 4,
            },
            ["c", usd] => {
                draft.min_mc_usd = usd.parse::<u64>().ok().filter(|v| *v > 0);
                6
            }
            ["b", step] => step.parse::<u8>().unwrap_or(1).clamp(1, 6),
            ["x"] => {
                self.store.delete_doc("copydraft", &account.id.to_string()).await?;
                return cards_with_nav(self.copy_section(account).await?);
            }
            ["go"] => {
                let (Some(entity), Some(sizing)) = (draft.entity, draft.sizing) else { return self.wizard_step(account, 1, None).await };
                let task = CopyTask { sizing: Some(sizing), max_lamports: None, mode: CopyModeSetting(draft.mode.unwrap_or(CopyMode::Mirror)), min_mc_usd: draft.min_mc_usd };
                self.set_copy_task(account.id, entity, &task).await?;
                self.store.set_follow(account.id, entity, FollowMode::Auto).await?;
                self.store.delete_doc("copydraft", &account.id.to_string()).await?;
                return self.task_page(account, entity).await;
            }
            _ => 1,
        };
        self.save_draft(account.id, &draft).await?;
        self.wizard_step(account, step, None).await
    }

    /// A custom amount typed after its button: the wizard carries on from it.
    pub(crate) async fn wizard_typed(&self, account: &Account, field: &str, text: &str) -> Card {
        let mut draft = self.draft(account.id).await;
        let next = match sizing_of(field, text) {
            Some(sizing) => {
                draft.sizing = Some(sizing);
                draft.kind = Some(field.to_string());
                let _ = self.save_draft(account.id, &draft).await;
                self.wizard_step(account, 4, None).await
            }
            None => self.wizard_step(account, 3, Some(&format!("<code>{}</code> was not taken.", crate::util::esc(text.trim())))).await,
        };
        next.unwrap_or_else(|error| Card::text(format!("Something went wrong: {error}")))
    }

    /// A copy task's page: status, trader, size, results, and its buttons.
    pub(crate) async fn task_page(&self, account: &Account, id: EntityId) -> StoreResult<Card> {
        let Some(entity) = self.store.entity(id).await? else { return Ok(Card::text(format!("There is no trader E#{id}."))) };
        let settings = self.trade_settings(account.id).await;
        let task = self.copy_task(account.id, id).await;
        let follow = self.follow_mode(account.id, id).await?;
        let linked = self.store.wallets_of(id).await?.iter().filter(|w| w.state == WalletState::Linked).count();
        let fixed = self.store.doc("follow_size", &format!("{}:{id}", account.id)).await?.and_then(|v| v.as_u64()).unwrap_or(settings.size_lamports);
        let mine: Vec<Position> = self.store.positions_of_account(account.id, 0).await?.into_iter().filter(|p| p.entity_id == id && p.status != PositionStatus::Failed).collect();
        let stats = cards::TaskStats {
            invested: mine.iter().map(|p| p.entry_lamports).sum(),
            realised: mine.iter().filter(|p| p.status == PositionStatus::Closed).map(|p| p.pnl_lamports()).sum(),
            copies: mine.len(),
            open: mine.iter().filter(|p| p.is_open()).count(),
        };
        Ok(cards::task_page_card(&entity, follow, &task, fixed, &settings, self.settings.is_live(), linked, &stats))
    }

    /// A task page's buttons: `tk`, `tp`, `ta`, `td`.
    pub(crate) async fn task_callback(self: &Arc<Self>, account: &Account, parts: &[&str]) -> (String, Option<Card>, bool) {
        let result: StoreResult<(String, Card)> = async {
            Ok(match parts {
                ["tk", id] => (String::new(), self.task_page(account, id.parse().unwrap_or(0)).await?),
                ["tp", id, action @ ("pause" | "resume")] => {
                    let id: EntityId = id.parse().unwrap_or(0);
                    let mode = if *action == "pause" { FollowMode::Cards } else { FollowMode::Auto };
                    self.store.set_follow(account.id, id, mode).await?;
                    let toast = if mode == FollowMode::Cards { "Paused: cards keep coming, copies stop." } else { "Running again." };
                    (toast.to_string(), self.task_page(account, id).await?)
                }
                ["ta", id] => {
                    let id: EntityId = id.parse().unwrap_or(0);
                    let mine: Vec<Position> = self.store.positions_of_account(account.id, 0).await?.into_iter().filter(|p| p.entity_id == id).take(10).collect();
                    (String::new(), cards::task_activity_card(id, &mine))
                }
                ["td", id] => (String::new(), cards::task_delete_card(id.parse().unwrap_or(0))),
                ["td", id, "yes"] => {
                    let id: EntityId = id.parse().unwrap_or(0);
                    self.store.set_follow(account.id, id, FollowMode::Off).await?;
                    self.store.delete_doc("copytask", &format!("{}:{id}", account.id)).await?;
                    ("Task deleted.".to_string(), cards_with_nav(self.copy_section(account).await?)?)
                }
                _ => ("Unknown button.".to_string(), Card::text("Unknown button.")),
            })
        }
        .await;
        match result {
            Ok((toast, card)) => (toast, Some(card), true),
            Err(error) => (format!("Something went wrong: {error}"), None, false),
        }
    }
}

/// The Copy trading screen with its « Back and Refresh row, as the menu draws it.
fn cards_with_nav(card: Card) -> StoreResult<Card> {
    Ok(cards::with_nav(card, "home", Some("copy")))
}
