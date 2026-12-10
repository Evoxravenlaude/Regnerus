//! The brain against a scripted model: tools, limits, memory, and the
//! rule that it can never link a wallet by itself.

mod common;

use std::collections::VecDeque;
use std::sync::Arc;

use async_trait::async_trait;
use common::*;
use parking_lot::Mutex;
use regnerus::brain::ChatModel;
use regnerus::model::*;
use regnerus::store::Store;
use serde_json::{Value, json};

/// A model that answers from a script, and remembers what it was sent.
#[derive(Default)]
struct FakeChat {
    script: Mutex<VecDeque<Value>>,
    /// Answered once the script runs out.
    forever: Option<Value>,
    fail: Option<String>,
    seen: Mutex<Vec<(Vec<Value>, usize)>>,
}

impl FakeChat {
    fn saying(replies: Vec<Value>) -> Arc<FakeChat> {
        Arc::new(FakeChat { script: Mutex::new(replies.into()), ..FakeChat::default() })
    }

    fn calls(&self) -> usize {
        self.seen.lock().len()
    }

    /// The messages of the `n`th call.
    fn request(&self, n: usize) -> Vec<Value> {
        self.seen.lock()[n].0.clone()
    }

    fn tool_results(&self, n: usize) -> Vec<Value> {
        self.request(n).into_iter().filter(|m| m["role"] == "tool").map(|m| serde_json::from_str(m["content"].as_str().unwrap()).unwrap_or(m["content"].clone())).collect()
    }
}

#[async_trait]
impl ChatModel for FakeChat {
    async fn chat(&self, messages: &[Value], tools: &[Value]) -> Result<Value, String> {
        self.seen.lock().push((messages.to_vec(), tools.len()));
        if let Some(error) = &self.fail {
            return Err(error.clone());
        }
        Ok(self.script.lock().pop_front().or_else(|| self.forever.clone()).unwrap_or_else(|| say("(the script ran out)")))
    }

    fn model(&self) -> String {
        "fake-model".to_string()
    }
}

fn call(name: &str, args: Value) -> Value {
    json!({ "role": "assistant", "content": null, "tool_calls": [{ "id": format!("c-{name}"), "type": "function", "function": { "name": name, "arguments": args.to_string() } }] })
}

fn say(text: &str) -> Value {
    json!({ "role": "assistant", "content": text })
}

/// The user's account, made on first contact as the bot would.
async fn account(h: &Harness, id: i64) -> Account {
    if h.store.account(id).await.unwrap().is_none() {
        h.say(id, "/help").await;
    }
    h.store.account(id).await.unwrap().unwrap()
}

async fn tracked() -> Harness {
    let h = harness();
    h.say(ADMIN, &format!("/track {WALLET} whale")).await;
    h.store.upsert_account(FRIEND, "friend", false, T0).await.unwrap();
    h
}

#[tokio::test]
async fn the_model_runs_the_tools_it_asks_for_and_answers() {
    let h = tracked().await;
    let brain = FakeChat::saying(vec![call("wallet", json!({ "address": WALLET })), say("It is the root wallet of E#1 whale.")]);
    h.app.set_brain(brain.clone());

    let answer = h.app.ask_brain(&account(&h, ADMIN).await, "who owns this wallet?").await;
    assert_eq!(answer, "It is the root wallet of E#1 whale.");
    // The first call: the method in the system prompt, every tool offered, the question last.
    let (first, tools) = brain.seen.lock()[0].clone();
    assert!(first[0]["role"] == "system" && first[0]["content"].as_str().unwrap().contains("The deposit address is the anchor"));
    assert!(first[0]["content"].as_str().unwrap().contains("The user is an admin"));
    assert_eq!(first.last().unwrap()["content"], "who owns this wallet?");
    assert_eq!(tools, 11, "money joined the ten");
    // The second call carries the tool's result, matched to its call.
    let tool = brain.request(1).into_iter().find(|m| m["role"] == "tool").unwrap();
    assert_eq!(tool["tool_call_id"], "c-wallet");
    let result = &brain.tool_results(1)[0];
    assert_eq!((result["state"].clone(), result["entity"].clone(), result["linked_by"].clone()), (json!("linked"), json!(1), json!("root")));
}

#[tokio::test]
async fn bad_arguments_and_unknown_tools_come_back_as_errors() {
    let h = tracked().await;
    let mut broken = call("flows", json!({}));
    broken["tool_calls"][0]["function"]["arguments"] = json!("{not json");
    let brain = FakeChat::saying(vec![call("wallet", json!({ "address": "0xNOPE" })), call("teleport", json!({})), broken, say("done")]);
    h.app.set_brain(brain.clone());
    assert_eq!(h.app.ask_brain(&account(&h, ADMIN).await, "check 0xNOPE").await, "done");
    let errors: Vec<String> = brain.tool_results(3).iter().map(|r| r["error"].as_str().unwrap_or("").to_string()).collect();
    assert!(errors[0].contains("is not a Solana address"), "{errors:?}");
    assert!(errors[1].contains("there is no tool called teleport"), "{errors:?}");
    assert!(errors[2].contains("not valid JSON"), "{errors:?}");
}

#[tokio::test]
async fn a_model_that_never_stops_asking_is_stopped() {
    let h = harness_with(&[("AGENT_MAX_STEPS", "3")]);
    h.say(ADMIN, &format!("/track {WALLET} whale")).await;
    let brain = Arc::new(FakeChat { forever: Some(call("wallet", json!({ "address": WALLET }))), ..FakeChat::default() });
    h.app.set_brain(brain.clone());
    let answer = h.app.ask_brain(&account(&h, ADMIN).await, "loop forever").await;
    assert!(answer.contains("stopped after 3 steps"), "{answer}");
    assert_eq!(brain.calls(), 3);
    // The last step offers no tools and asks for the answer.
    let (last, tools) = brain.seen.lock()[2].clone();
    assert_eq!(tools, 0);
    assert!(last.last().unwrap()["content"].as_str().unwrap().contains("no more tool calls"));
}

#[tokio::test]
async fn the_last_step_turns_what_the_tools_found_into_an_answer() {
    let h = harness_with(&[("AGENT_MAX_STEPS", "3")]);
    h.say(ADMIN, &format!("/track {WALLET} whale")).await;
    let brain = FakeChat::saying(vec![call("wallet", json!({ "address": WALLET })), call("entity", json!({ "id": 1 })), say("E#1 whale, one linked wallet.")]);
    h.app.set_brain(brain.clone());
    assert_eq!(h.app.ask_brain(&account(&h, ADMIN).await, "summarise E#1").await, "E#1 whale, one linked wallet.");
    assert_eq!(brain.seen.lock()[2].1, 0, "answered without tools on the last step");
}

#[tokio::test]
async fn a_provider_error_is_said_plainly() {
    let h = tracked().await;
    h.app.set_brain(Arc::new(FakeChat { fail: Some("the model returned http 402: Insufficient available credit".into()), ..FakeChat::default() }));
    let answer = h.app.ask_brain(&account(&h, ADMIN).await, "anything").await;
    assert!(answer.contains("could not answer") && answer.contains("http 402"), "{answer}");
}

#[tokio::test]
async fn the_conversation_is_remembered_and_cleared_from_memory_when_idle() {
    let h = harness_with(&[("AGENT_WINDOW", "4"), ("AGENT_IDLE_S", "600")]);
    let brain = FakeChat::saying(vec![say("first answer"), call("remember", json!({ "note": "E#1 is cupsey" })), say("noted"), say("third answer"), say("fourth answer")]);
    h.app.set_brain(brain.clone());
    let me = account(&h, ADMIN).await;
    h.app.ask_brain(&me, "first question").await;
    h.app.ask_brain(&me, "remember that E#1 is cupsey").await;
    assert_eq!(h.app.agent_sessions(), 1);
    // The second question was sent with the first exchange before it.
    let second: Vec<String> = brain.request(1).iter().filter_map(|m| m["content"].as_str().map(str::to_string)).collect();
    assert!(second.contains(&"first question".to_string()) && second.contains(&"first answer".to_string()), "{second:?}");

    // Ten idle minutes later the conversation is out of RAM, but not lost.
    h.advance(601);
    h.app.evict_sessions();
    assert_eq!(h.app.agent_sessions(), 0);
    h.app.ask_brain(&me, "third question").await;
    let third = brain.request(3);
    assert!(third[0]["content"].as_str().unwrap().contains("- E#1 is cupsey"), "the note is in the system prompt");
    let texts: Vec<&str> = third.iter().skip(1).filter_map(|m| m["content"].as_str()).collect();
    // A window of four messages: the last two exchanges.
    assert_eq!(texts, vec!["first question", "first answer", "remember that E#1 is cupsey", "noted", "third question"], "{texts:?}");
    let stored = h.store.doc("agentmem", &ADMIN.to_string()).await.unwrap().unwrap();
    assert_eq!(stored["messages"].as_array().unwrap().len(), 4);
    // One more, and the oldest exchange falls out.
    h.app.ask_brain(&me, "fourth question").await;
    let texts: Vec<String> = brain.request(4).iter().skip(1).filter_map(|m| m["content"].as_str().map(str::to_string)).collect();
    assert_eq!(texts, vec!["remember that E#1 is cupsey", "noted", "third question", "third answer", "fourth question"], "{texts:?}");
}

#[tokio::test]
async fn the_model_can_propose_but_never_link_and_only_for_an_admin() {
    let h = tracked().await;
    let stranger = addr(60);
    let proposal = json!({ "address": stranger, "entity": 1, "reason": "same app" });
    let brain = FakeChat::saying(vec![call("propose", proposal.clone()), say("recorded"), call("propose", proposal), say("refused")]);
    h.app.set_brain(brain.clone());

    h.app.ask_brain(&account(&h, ADMIN).await, "propose it").await;
    let wallet = h.store.wallet(&stranger).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.score), (WalletState::Seen, 15), "a review alone links nothing");
    let row = h.store.evidence_of_wallet(&stranger).await.unwrap().into_iter().find(|e| e.kind == "ai_review").unwrap();
    assert_eq!((row.points, row.details["by"].as_str(), row.source.as_str()), (15, Some("agent"), "ai"));

    h.app.ask_brain(&account(&h, FRIEND).await, "propose it").await;
    let refused = &brain.tool_results(3)[0];
    assert!(refused["error"].as_str().unwrap().contains("only an admin"), "{refused}");
    // Told it is not an admin, too.
    assert!(brain.request(2)[0]["content"].as_str().unwrap().contains("The user is not an admin"));
}

#[tokio::test]
async fn each_user_has_a_daily_question_limit() {
    let h = harness_with(&[("AGENT_DAILY_TURNS", "1")]);
    let brain = FakeChat::saying(vec![say("one"), say("two")]);
    h.app.set_brain(brain.clone());
    let me = account(&h, ADMIN).await;
    assert_eq!(h.app.ask_brain(&me, "q1").await, "one");
    assert!(h.app.ask_brain(&me, "q2").await.contains("daily limit"));
    assert_eq!(brain.calls(), 1);
}

#[tokio::test]
async fn free_text_starts_a_question_and_the_answer_arrives_in_the_chat() {
    let h = tracked().await;
    // Without a brain, free text gets the usual hint.
    assert!(h.say(ADMIN, "who is this?").await[0].contains("Paste a Solana wallet address"));

    h.app.set_brain(FakeChat::saying(vec![say("E#1 is <whale> & friends")]));
    let reply = h.say(ADMIN, "who is E#1?").await;
    assert!(reply[0].contains("Looking into it"), "{reply:?}");
    for _ in 0..50 {
        if h.inbox(ADMIN).contains("🧠 E#1") {
            break;
        }
        settle().await;
    }
    // The model's words are shown as text, never read as HTML.
    assert!(h.inbox(ADMIN).contains("🧠 E#1 is &lt;whale&gt; &amp; friends"), "{}", h.inbox(ADMIN));
    // A bare address still tracks; a command still runs.
    assert!(h.say(ADMIN, &addr(61)).await.join("\n").contains("Tracking started"));
}

#[tokio::test]
async fn the_deposit_test_lists_every_payer_with_what_it_paid_and_behaviour_names_the_apps() {
    let h = tracked().await;
    let (deposit, hot) = (addr(60), addr(50));
    h.label(&hot, LabelClass::CexHot, "Bybit");
    h.rpc.transfer(WALLET, &deposit, 2 * SOL, "sigA", T0 - 900);
    h.rpc.usdc(&addr(61), &deposit, 30_000_000, "sigB", T0 - 800);
    h.rpc.transfer(&deposit, &hot, 2 * SOL, "sigSweep", T0 - 700);
    let trader = "ABEqghMyf1D5Hjyh8pjZAJEkjtJLiXUbbSBfm8KBeY8o";
    let sig = h.rpc.put(&fixture("fomo_buy"));
    h.rpc.push_sig(trader, &sig, false);
    let brain = FakeChat::saying(vec![call("deposit_test", json!({ "address": deposit })), call("behaviour", json!({ "address": trader })), say("done")]);
    h.app.set_brain(brain.clone());
    assert_eq!(h.app.ask_brain(&account(&h, ADMIN).await, "who pays into it, and how do they trade?").await, "done");

    // Every payer, with what it paid: the brain can rank them without reading more.
    let test = &brain.tool_results(1)[0];
    assert_eq!((test["is_personal_deposit_address"].clone(), test["sweeps_to"]["exchange"].clone(), test["payer_count"].clone()), (json!(true), json!("Bybit"), json!(2)));
    let payers: Vec<(String, f64, f64)> =
        test["payers"].as_array().unwrap().iter().map(|p| (p["address"].as_str().unwrap().to_string(), p["sol"].as_f64().unwrap(), p["usd"].as_f64().unwrap())).collect();
    assert!(payers.contains(&(WALLET.to_string(), 2.0, 0.0)) && payers.contains(&(addr(61), 0.0, 30.0)), "{payers:?}");
    // And it is kept for the deposit screen.
    assert_eq!(h.app.payer_book(&deposit).await.unwrap().payers.len(), 2);

    let behaviour = &brain.tool_results(2)[1];
    assert_eq!((behaviour["buys"].clone(), behaviour["venues_and_apps"][0]["name"].clone(), behaviour["venues_and_apps"][1]["name"].clone()), (json!(1), json!("FOMO"), json!("PumpSwap")));
}

#[tokio::test]
async fn the_money_tool_gives_the_whole_history_sorted_into_what_each_address_is() {
    const BYBIT: &str = "AC5RDfQFmDS1deWZos921JfqscXdByf8BKHs5ACWjtW2";
    const DAY: i64 = 86_400;
    let h = harness_with(&[("SCAN_ON_TRACK", "on")]);
    let (child, shop) = (addr(20), addr(22));
    // All of it months old: outside anything a scan or the flows tool reads.
    h.rpc.transfer(BYBIT, WALLET, 5 * SOL, "sigWithdrawal", T0 - 130 * DAY);
    h.rpc.transfer(WALLET, &child, 2 * SOL, "sigFund", T0 - 120 * DAY);
    h.rpc.transfer(&child, WALLET, SOL / 2, "sigBack", T0 - 110 * DAY);
    h.rpc.usdc(WALLET, &shop, 25_000_000, "sigPaid", T0 - 90 * DAY);
    h.say(ADMIN, WALLET).await;

    // Asked before the reading has run: it says so, and invents nothing.
    let brain = FakeChat::saying(vec![call("money", json!({ "id": 1 })), call("money", json!({ "id": 9 })), say("not yet")]);
    h.app.set_brain(brain.clone());
    h.app.ask_brain(&account(&h, ADMIN).await, "where did its money go?").await;
    let early = &brain.tool_results(1)[0];
    assert_eq!((early["history_read"].clone(), early["still_reading"].clone()), (json!(false), json!(true)), "{early}");
    assert!(brain.tool_results(2)[1]["error"].as_str().unwrap().contains("no entity E#9"));

    for _ in 0..8 {
        h.advance(60);
        h.work().await;
    }
    let brain = FakeChat::saying(vec![call("money", json!({ "id": 1 })), say("done")]);
    h.app.set_brain(brain.clone());
    assert_eq!(h.app.ask_brain(&account(&h, ADMIN).await, "where did its money go?").await, "done");
    let money = &brain.tool_results(1)[0];
    assert_eq!(
        (money["history_read"].clone(), money["whole_history"].clone(), money["back_days"].clone(), money["still_reading"].clone()),
        (json!(true), json!(true), json!(130), json!(false)),
        "{money}"
    );
    let row = |address: &str| money["counterparties"].as_array().unwrap().iter().find(|r| r["address"] == address).cloned().unwrap_or_else(|| panic!("{address} is missing from {money}"));
    // The wallet it funded four months ago, which paid it back: one of its own.
    let own = row(&child);
    assert_eq!((own["is"].clone(), own["out_sol"].clone(), own["in_sol"].clone(), own["out_payments"].clone()), (json!("own wallet (linked)"), json!(2.0), json!(0.5), json!(1)));
    // The exchange it withdrew from, by name, and a stranger it paid once.
    let exchange = row(BYBIT);
    assert_eq!((exchange["is"].clone(), exchange["in_sol"].clone(), exchange.get("out_payments")), (json!("Bybit exchange wallet"), json!(5.0), None));
    let paid = row(&shop);
    assert_eq!((paid["is"].clone(), paid["out_usd"].clone(), paid["last_days_ago"].clone()), (json!("unknown"), json!(25.0), json!(90)));
    // The trader's own wallets come first, and the wallet it started from is the subject, not a row.
    assert_eq!(money["counterparties"][0]["address"], json!(child));
    assert!(money["counterparties"].as_array().unwrap().iter().all(|r| r["address"] != WALLET));
}

#[tokio::test]
async fn asking_from_a_traders_page_names_the_trader_and_gives_the_page_back() {
    let h = tracked().await;
    let brain = FakeChat::saying(vec![say(&format!("It cashes out at Bybit.\nWallets:\n- {WALLET} · 2 SOL · linked E#1"))]);
    h.app.set_brain(brain.clone());
    h.say(ADMIN, "/entity 1").await;
    assert!(h.tg.last_buttons(ADMIN).contains(&("🧠 Ask".to_string(), "p:ask:1".to_string())));
    h.press(ADMIN, "p:ask:1", 4).await;
    let asked = h.tg.of("editMessageText").pop().unwrap();
    assert!(asked["text"].as_str().unwrap().contains("Ask about this trader"));
    assert_eq!(asked["reply_markup"]["inline_keyboard"][0][0]["callback_data"], "ev:1", "Cancel gives the page back");

    h.say(ADMIN, "who pays its deposit address?").await;
    settle().await;
    let page = h.tg.edits().pop().unwrap();
    assert!(page.1 == 4 && page.2.contains("🧠 Asked: <i>who pays its deposit address?</i>") && page.2.contains("<b>E#1 whale</b>"), "{page:?}");
    assert_eq!(brain.request(0).last().unwrap()["content"], "About E#1: who pays its deposit address?");
    // The answer: a list, its address a link and a button.
    let answer = h.tg.last_to(ADMIN);
    assert!(answer.starts_with("🧠 It cashes out at Bybit.") && answer.contains("<b>Wallets:</b>") && answer.contains("• <a href="), "{answer}");
    assert!(h.tg.last_buttons(ADMIN).contains(&("👛 FwyS…Mcb4".to_string(), format!("y:{WALLET}"))));
}

#[tokio::test]
async fn cancelling_a_question_about_a_trader_drops_it() {
    let h = tracked().await;
    let brain = FakeChat::saying(vec![say("ok")]);
    h.app.set_brain(brain.clone());
    h.press(ADMIN, "p:ask:1", 4).await;
    // Cancel gives the trader's page back, and the question goes with it.
    h.press(ADMIN, "ev:1", 4).await;
    h.say(ADMIN, "who else trades like this?").await;
    settle().await;
    assert_eq!(brain.request(0).last().unwrap()["content"], "who else trades like this?", "an ordinary question, not one about E#1");
}
