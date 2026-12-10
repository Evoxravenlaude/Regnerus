//! The brain's tools: the trail engine's own code, called by name with
//! JSON arguments. Arguments are checked before anything runs; a bad one
//! comes back to the model as an error, never a panic. Results are
//! sanitized (no stranger-written chain text) and cut short before they
//! enter the model's context.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::app::App;
use crate::identity::Unique;
use crate::identity::score::kind;
use crate::model::*;
use crate::obs::budget::Lane;
use crate::review::casefile::sanitize;
use crate::trail::Sweep;
use crate::trail::payers::{payers_of, sweep_address};
use crate::trail::walk::shares;
use crate::util::is_solana_address;

/// The most a tool result may add to the model's context, in characters.
pub const RESULT_CHARS: usize = 4_000;
/// Counterparties the money tool lists: the trader's own and possible
/// wallets first, then by money moved.
const MONEY_ROWS: usize = 22;

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({ "type": "function", "function": { "name": name, "description": description, "parameters": { "type": "object", "properties": properties, "required": required } } })
}

/// The tool definitions sent with every model call.
pub fn schemas() -> Vec<Value> {
    let address = json!({ "address": { "type": "string", "description": "A Solana address, 32 to 44 base58 characters, exactly as it appeared." } });
    vec![
        tool(
            "wallet",
            "What the bot knows about an address: its state (seen, candidate, linked, rejected), entity, score, evidence rows, label, first funder and whether it is a deposit address or a service. Free.",
            address.clone(),
            &["address"],
        ),
        tool(
            "entity",
            "An entity (one trader): its label, its wallets with their states and scores, and its exchange deposit addresses. Free.",
            json!({ "id": { "type": "integer", "description": "The entity id, the number in E#12." } }),
            &["id"],
        ),
        tool(
            "service_check",
            "Is this address a service (an exchange hot wallet, a bot, anything busy that pays many wallets) rather than a person? A service is never anyone's wallet. Up to 26 calls, then kept a week.",
            address.clone(),
            &["address"],
        ),
        tool(
            "money",
            "A tracked trader's money over the WHOLE history of its wallets, however old: every address its wallets sent plain SOL or dollars to or received them from, each with what it is (own wallet, possible wallet, exchange, deposit address, service, unknown) and the totals out and in. Also the payment services that gave it a new address for every payment. This is where wallets it funded months ago, the exchanges it withdrew from and its deposit addresses show. Free; it reads what the bot has already read, and says when that reading is still running or was never started.",
            json!({ "id": { "type": "integer", "description": "The entity id, the number in E#12." } }),
            &["id"],
        ),
        tool("funder", "Who first funded this address, with SOL or dollars (USDC, USDT), and what that funder is. Up to 6 calls.", address.clone(), &["address"]),
        tool(
            "flows",
            "The counterparties carrying the largest share of an address's own SOL and dollar volume, in and out, inside some days. Use it to see where money came from and went. Up to 21 calls.",
            json!({ "address": address["address"], "days": { "type": "integer", "description": "How far back, 1 to 90. Default 30." } }),
            &["address"],
        ),
        tool(
            "deposit_test",
            "Is this address an exchange deposit address? Says where it sweeps what it receives (a named exchange, an unnamed service, or nowhere) and every wallet that paid into it, largest first, with the SOL and dollars it paid and its age in days when known. A personal deposit address with few payers ties those payers to one owner. Up to 16 calls, plus one per payer of unknown age.",
            address.clone(),
            &["address"],
        ),
        tool(
            "behaviour",
            "What a wallet does, from its latest 15 transactions: how many buys and sells, on which venues and apps (pump.fun, FOMO, Jupiter...), where most of its money goes and comes from, and its age. Use it to tell a trader's fresh wallet from a stranger's. About 16 calls; kept for 6 hours.",
            address.clone(),
            &["address"],
        ),
        tool(
            "scan",
            "Queue a full scan of an address's trail (30 days, 2 hops). For a wallet of a tracked trader it also reads the wallet's whole history, which the money tool then shows. It runs in the background and its card goes straight to the user; you do not see the result in this turn.",
            address.clone(),
            &["address"],
        ),
        tool(
            "remember",
            "Keep a short note for this user across conversations, when they ask you to remember something.",
            json!({ "note": { "type": "string", "description": "At most 300 characters." } }),
            &["note"],
        ),
        tool(
            "propose",
            "Admins only. Record your view that a wallet belongs to an entity: one review row worth +15. It cannot link a wallet by itself; the scoring rules decide. Use it only when funding evidence already points that way.",
            json!({ "address": address["address"], "entity": { "type": "integer" }, "reason": { "type": "string", "description": "One sentence, citing the evidence." } }),
            &["address", "entity", "reason"],
        ),
    ]
}

fn error(text: impl Into<String>) -> Value {
    json!({ "error": text.into() })
}

/// The result as the model will see it: compact JSON, cut short.
pub fn as_context(value: &Value) -> String {
    let text = value.to_string();
    if text.len() <= RESULT_CHARS {
        return text;
    }
    let mut cut = RESULT_CHARS;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}… (cut short)", &text[..cut])
}

fn address_arg(args: &Value) -> Result<String, Value> {
    match args.get("address").and_then(Value::as_str).map(str::trim) {
        Some(address) if is_solana_address(address) => Ok(address.to_string()),
        Some(other) => Err(error(format!("{other:?} is not a Solana address. Use an address exactly as it appeared in the conversation or a tool result."))),
        None => Err(error("address is missing")),
    }
}

fn entity_arg(args: &Value) -> Result<EntityId, Value> {
    let id = match args.get("entity").or_else(|| args.get("id")) {
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::String(s)) => s.trim().trim_start_matches(['E', 'e']).trim_start_matches('#').parse().ok(),
        _ => None,
    };
    id.filter(|id| *id > 0).ok_or_else(|| error("entity must be an id like 3"))
}

fn label_of(app: &App, address: &str) -> Value {
    app.labels.get(address).map(|l| json!({ "class": l.class.as_str(), "name": l.name })).unwrap_or(Value::Null)
}

impl App {
    /// Runs one tool for `account`. `spent` is what this turn has spent in
    /// RPC credits so far; tools that read the chain refuse past the cap.
    pub(crate) async fn run_tool(self: &Arc<Self>, account: &Account, name: &str, args: &Value, spent: i64) -> Value {
        let reads_chain = matches!(name, "service_check" | "funder" | "flows" | "deposit_test" | "behaviour");
        if reads_chain && spent >= self.settings.agent_turn_credits {
            return error(format!("this question has spent its {} RPC calls; answer with what you have", self.settings.agent_turn_credits));
        }
        let result = match name {
            "wallet" => self.tool_wallet(args).await,
            "entity" => self.tool_entity(args).await,
            "service_check" => match address_arg(args) {
                Ok(address) => Ok(json!({ "address": address, "service": self.service_check(&address).await, "label": label_of(self, &address) })),
                Err(e) => Err(e),
            },
            "money" => self.tool_money(args).await,
            "funder" => self.tool_funder(args).await,
            "flows" => self.tool_flows(args).await,
            "deposit_test" => self.tool_deposit_test(args).await,
            "behaviour" => self.tool_behaviour(args).await,
            "scan" => match address_arg(args) {
                Ok(address) if self.labels.get(&address).is_some() => Err(error("that address is a labelled service; a scan from it would reach everyone")),
                Ok(address) => {
                    let entity = self.store.wallet(&address).await.ok().flatten().filter(|w| w.state == WalletState::Linked).and_then(|w| w.entity_id);
                    self.enqueue("walk", &address, entity, json!({ "scan": true, "chat": account.id }), 0).await;
                    Ok(json!({ "queued": true, "note": "the scan card will arrive in the user's chat" }))
                }
                Err(e) => Err(e),
            },
            "remember" => match args.get("note").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()) {
                Some(note) => {
                    self.remember(account.id, note).await;
                    Ok(json!({ "saved": true }))
                }
                None => Err(error("note is missing")),
            },
            "propose" => self.tool_propose(account, args).await,
            other => Err(error(format!("there is no tool called {other}"))),
        };
        // Chain-derived parts were sanitized where they were read; errors and
        // notes are the bot's own words and pass as they are.
        result.unwrap_or_else(|e| e)
    }

    async fn tool_wallet(&self, args: &Value) -> Result<Value, Value> {
        let address = address_arg(args)?;
        let fail = |e: crate::store::StoreError| error(e.to_string());
        let wallet = self.store.wallet(&address).await.map_err(fail)?;
        let evidence: Vec<Value> = self
            .store
            .evidence_of_wallet(&address)
            .await
            .map_err(fail)?
            .into_iter()
            .filter(|e| !e.voided)
            .take(15)
            .map(|e| json!({ "entity": e.entity_id, "kind": e.kind, "family": e.family, "points": e.points, "details": sanitize(&e.details) }))
            .collect();
        let deposit = self
            .store
            .deposit(&address)
            .await
            .map_err(fail)?
            .map(|d| json!({ "entity": d.entity_id, "exchange": crate::bot::case::exchange_title(&d.exchange), "status": d.status.as_str(), "senders": d.senders }));
        Ok(json!({
            "address": address,
            "state": wallet.as_ref().map(|w| w.state.as_str()).unwrap_or("unknown"),
            "entity": wallet.as_ref().and_then(|w| w.entity_id),
            "score": wallet.as_ref().map(|w| w.score),
            "linked_by": wallet.as_ref().and_then(|w| w.linked_by).map(|b| format!("{b:?}").to_lowercase()),
            "label": label_of(self, &address),
            "evidence": evidence,
            "first_funder": self.store.doc("funder", &address).await.map_err(fail)?.map(|d| sanitize(&d)),
            "deposit_address": deposit,
            "service": self.store.doc("service", &address).await.map_err(fail)?.and_then(|d| d.get("service").cloned()),
            "age_days": self.born(&address).await.and_then(|b| b.age(self.now())).map(|s| s / 86_400),
        }))
    }

    async fn tool_entity(&self, args: &Value) -> Result<Value, Value> {
        let id = entity_arg(args)?;
        let fail = |e: crate::store::StoreError| error(e.to_string());
        let Some(entity) = self.store.entity(id).await.map_err(fail)? else { return Err(error(format!("there is no entity E#{id}"))) };
        let wallets: Vec<Value> = self.store.wallets_of(id).await.map_err(fail)?.into_iter().take(30).map(|w| json!({ "address": w.address, "state": w.state.as_str(), "score": w.score })).collect();
        let deposits: Vec<Value> = self
            .store
            .deposits_of(id)
            .await
            .map_err(fail)?
            .into_iter()
            // One an admin removed is not this trader's.
            .filter(|d| d.status != DepositStatus::Removed)
            .take(20)
            .map(|d| json!({ "address": d.address, "exchange": crate::bot::case::exchange_title(&d.exchange), "status": d.status.as_str(), "senders": d.senders }))
            .collect();
        Ok(json!({ "id": id, "label": entity.label, "status": entity.status.as_str(), "copyable": entity.copyable, "wallets": wallets, "deposit_addresses": deposits }))
    }

    async fn tool_money(&self, args: &Value) -> Result<Value, Value> {
        use crate::bot::case::Party;
        let id = entity_arg(args)?;
        let Some(view) = self.money_view(id, None).await.map_err(|e| error(e.to_string()))? else { return Err(error(format!("there is no entity E#{id}"))) };
        if !view.enabled {
            return Err(error("reading whole histories is switched off on this bot"));
        }
        if view.wallets_read == 0 {
            return Ok(
                json!({ "entity": id, "history_read": false, "still_reading": view.reading, "note": if view.reading { "the history is being read now; ask again in a few minutes" } else { "the history has not been read; the user can press Money, then Read its history, on the trader's card" } }),
            );
        }
        let sol = |lamports: u64| (lamports as f64 / 1e7).round() / 100.0;
        let usd = |raw: u64| (raw as f64 / 1e4).round() / 100.0;
        let mut rows = Vec::new();
        for row in view.rows.iter().take(MONEY_ROWS) {
            let is = match &row.standing {
                Party::Own => "own wallet (linked)".to_string(),
                Party::Possible(score) => format!("possible wallet, score {score}"),
                Party::RuledOut => "ruled out as its wallet".to_string(),
                Party::Other(entity) => format!("wallet of another trader, E#{entity}"),
                Party::Exchange(name) => format!("{name} exchange wallet"),
                Party::Service(name) => format!("service: {name}"),
                Party::Deposit(name, status) => format!("{name} deposit address, {}", status.as_str()),
                Party::Unknown => "unknown".to_string(),
            };
            let mut item = json!({ "address": row.who, "is": is });
            for (side, (lamports, usd_raw, txs)) in [("out", row.sent), ("in", row.got)] {
                if txs > 0 {
                    item[format!("{side}_payments")] = json!(txs);
                    if lamports > 0 {
                        item[format!("{side}_sol")] = json!(sol(lamports));
                    }
                    if usd_raw > 0 {
                        item[format!("{side}_usd")] = json!(usd(usd_raw));
                    }
                }
            }
            if let Some(last) = row.last {
                item["last_days_ago"] = json!((view.now - last).max(0) / 86_400);
            }
            rows.push(item);
        }
        let one_times: Vec<Value> = view.one_times.iter().take(6).map(|o| json!({ "service": o.service, "addresses": o.count, "sol": sol(o.lamports), "usd": usd(o.usd_raw), "note": "one address per payment; they are the service's, not the trader's wallets" })).collect();
        Ok(json!({
            "entity": id,
            "history_read": true,
            "wallets_read": view.wallets_read,
            "wallets_linked": view.wallets_linked,
            "transactions_read": view.read,
            "whole_history": view.whole,
            "back_days": view.oldest_at.map(|at| (view.now - at).max(0) / 86_400),
            "still_reading": view.reading,
            "counted": "plain sends of SOL, USDC and USDT; swaps are not counted",
            "counterparties": rows,
            "more_counterparties": view.rows.len().saturating_sub(MONEY_ROWS),
            "one_time_services": one_times,
        }))
    }

    async fn tool_funder(&self, args: &Value) -> Result<Value, Value> {
        let address = address_arg(args)?;
        let cached = self.store.doc("funder", &address).await.ok().flatten();
        let found = match cached {
            Some(doc) => sanitize(&doc),
            None => match self.first_funder(&address, Lane::Forensics).await {
                Ok(Some(f)) => json!({ "funder": f.funder, "amount_raw": f.lamports, "mint": f.mint, "at": f.at, "signature": f.signature }),
                Ok(None) => json!({ "funder": null, "note": "no first transfer in reach: the history is too long, or it was not funded by a transfer" }),
                Err(e) => return Err(error(format!("{e:?}"))),
            },
        };
        let funder = found.get("funder").and_then(Value::as_str).map(str::to_string);
        let known = match &funder {
            Some(f) => self.store.wallet(f).await.ok().flatten().map(|w| json!({ "state": w.state.as_str(), "entity": w.entity_id })),
            None => None,
        };
        let label = funder.as_deref().map(|f| label_of(self, f)).unwrap_or(Value::Null);
        Ok(json!({ "address": address, "first_funding": found, "funder_label": label, "funder_known_as": known }))
    }

    async fn tool_flows(&self, args: &Value) -> Result<Value, Value> {
        let address = address_arg(args)?;
        let days = args.get("days").and_then(Value::as_i64).unwrap_or(30).clamp(1, 90);
        let since = self.now() - days * 86_400;
        let sample = self.sample_wallet(&address, 40, 20, Some(since), Lane::Forensics).await.map_err(|e| error(e.to_string()))?;
        let mut out = Vec::new();
        for share in shares(&sample).into_iter().take(15) {
            let known = self.store.wallet(&share.who).await.ok().flatten().map(|w| json!({ "state": w.state.as_str(), "entity": w.entity_id }));
            out.push(json!({
                "counterparty": share.who,
                "share": (share.share * 1000.0).round() / 1000.0,
                "in_sol": share.inflow.lamports as f64 / 1e9,
                "out_sol": share.outflow.lamports as f64 / 1e9,
                "in_usd": share.inflow.usd_raw as f64 / 1e6,
                "out_usd": share.outflow.usd_raw as f64 / 1e6,
                "label": label_of(self, &share.who),
                "known_as": known,
            }));
        }
        Ok(json!({ "address": address, "days": days, "transactions_read": sample.credits.saturating_sub(1), "whole_history": sample.complete, "trades": sample.trades.len(), "counterparties": out }))
    }

    async fn tool_deposit_test(&self, args: &Value) -> Result<Value, Value> {
        let address = address_arg(args)?;
        let sample = self.sample_wallet(&address, 30, 15, None, Lane::Forensics).await.map_err(|e| error(e.to_string()))?;
        let senders: Vec<String> = sample.senders().into_iter().map(str::to_string).collect();
        let personal = senders.len() <= self.settings.deposit_max_senders;
        let sweep = self.sweep_target(&sample).await;
        let sweeps = match &sweep {
            Some(Sweep::Named(exchange)) => json!({ "kind": "named_exchange", "exchange": crate::bot::case::exchange_title(exchange) }),
            Some(Sweep::Unnamed(service)) => json!({ "kind": "unnamed_service", "service": service }),
            None => json!({ "kind": "none" }),
        };
        let deposit = sweeps["kind"] != "none" && personal;
        // Who paid in and how much, kept for the deposit screen too.
        let book = crate::trail::payers::PayerBook { payers: payers_of(&sample), ..Default::default() };
        if let Some(sweep) = &sweep {
            let (exchange, to) = match sweep {
                Sweep::Named(exchange) => (exchange.clone(), sweep_address(&sample)),
                Sweep::Unnamed(service) => (crate::trail::UNNAMED.to_string(), Some(service.clone())),
            };
            self.record_payers(&address, &exchange, to.as_deref(), book.payers.clone()).await;
        }
        if deposit {
            self.fill_born(&senders, self.settings.deposit_max_senders).await;
        }
        let now = self.now();
        let mut payers = Vec::new();
        let price = self.sol_usd().await;
        for payer in book.by_volume(price).into_iter().take(20) {
            let age = self.born(&payer.wallet).await.and_then(|b| b.age(now)).map(|s| (s as f64 / 86_400.0 * 10.0).round() / 10.0);
            payers.push(json!({ "address": payer.wallet, "sol": payer.lamports as f64 / 1e9, "usd": payer.usd_raw as f64 / 1e6, "payments": payer.txs, "age_days": age }));
        }
        Ok(json!({ "address": address, "is_personal_deposit_address": deposit, "sweeps_to": sweeps, "payers": payers, "payer_count": senders.len(), "trades": sample.trades.len() }))
    }

    async fn tool_behaviour(&self, args: &Value) -> Result<Value, Value> {
        let address = address_arg(args)?;
        let profile = self.read_profile(&address).await.map_err(error)?;
        let born = self.born(&address).await;
        let money = |list: &[(String, u64, u64)]| {
            list.iter().map(|(who, sol, usd)| json!({ "address": who, "sol": *sol as f64 / 1e9, "usd": *usd as f64 / 1e6, "label": label_of(self, who) })).collect::<Vec<_>>()
        };
        Ok(json!({
            "address": address,
            "transactions_read": profile.read,
            "whole_history": profile.complete,
            "buys": profile.buys,
            "sells": profile.sells,
            "venues_and_apps": profile.used.iter().map(|(name, n)| json!({ "name": name, "trades": n })).collect::<Vec<_>>(),
            "sends_most_to": money(&profile.sends_to),
            "paid_most_by": money(&profile.paid_by),
            "age_days": born.and_then(|b| b.age(self.now())).map(|s| s / 86_400),
            "busy": born.is_some_and(|b| b.full),
        }))
    }

    async fn tool_propose(self: &Arc<Self>, account: &Account, args: &Value) -> Result<Value, Value> {
        if !account.is_admin {
            return Err(error("only an admin may propose a link; tell the user what the evidence shows instead"));
        }
        let address = address_arg(args)?;
        let entity = entity_arg(args)?;
        if self.store.entity(entity).await.ok().flatten().is_none() {
            return Err(error(format!("there is no entity E#{entity}")));
        }
        let reason: String = args.get("reason").and_then(Value::as_str).unwrap_or("").chars().take(240).collect();
        let model = self.brain().map(|b| b.model()).unwrap_or_default();
        let details = json!({ "verdict": "link", "by": "agent", "model": model, "asked_by": account.id, "reason": reason });
        self.add_evidence(&address, entity, kind::AI_REVIEW, Some(15), Vec::new(), details, Unique::Replace).await.map_err(|e| error(e.to_string()))?;
        let wallet = self.store.wallet(&address).await.ok().flatten();
        Ok(json!({
            "recorded": true,
            "state": wallet.as_ref().map(|w| w.state.as_str()),
            "score": wallet.as_ref().map(|w| w.score),
            "note": "a review row alone never links a wallet; funding evidence or proof must agree",
        }))
    }
}
