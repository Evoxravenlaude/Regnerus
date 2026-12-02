//! The forensics screens a case is worked through: a deposit address's
//! payers by value or age, a wallet's behaviour, deciding from a wallet's
//! card, naming exchanges from their queue, and the brain's answer as a list.

mod common;

use std::sync::Arc;

use common::*;
use regnerus::chain::solana::rpc::SignatureInfo;
use regnerus::model::*;
use regnerus::store::Store;
use regnerus::trail::payers::Payer;
use regnerus::util::short;
use serde_json::Value;

const DAY: i64 = 86_400;

/// The text and the buttons of the last card drawn in place.
fn last_edit(h: &Harness) -> (String, Vec<(String, String)>) {
    let last = h.tg.of("editMessageText").pop().unwrap_or(Value::Null);
    let buttons = last["reply_markup"]["inline_keyboard"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|row| row.as_array().cloned().unwrap_or_default())
        .map(|b| (b["text"].as_str().unwrap_or("").to_string(), b["callback_data"].as_str().or(b["url"].as_str()).unwrap_or("").to_string()))
        .collect();
    (last["text"].as_str().unwrap_or("").to_string(), buttons)
}

/// A wallet whose first transaction was `age` seconds ago, or a busy one.
async fn born(h: &Harness, wallet: &str, age: Option<i64>) {
    let rows: Vec<SignatureInfo> = match age {
        Some(age) => vec![SignatureInfo { signature: format!("sigFirst{wallet}"), slot: 0, failed: false, block_time: Some(h.app.now() - age) }],
        None => (0..1_000).map(|i| SignatureInfo { signature: format!("sigBusy{wallet}{i}"), slot: 0, failed: false, block_time: Some(h.app.now() - i) }).collect(),
    };
    h.app.note_born(wallet, &rows, 1_000).await;
}

/// E#1 tracked by the admin, with a watched deposit address at Bybit that
/// four wallets have paid: 5 SOL, 3 SOL and $400, $900, and a busy one 1 SOL.
async fn deposit_with_payers() -> (Harness, String, [String; 4]) {
    let h = harness();
    h.say(ADMIN, &format!("/track {WALLET} whale")).await;
    let (deposit, hot) = (addr(60), addr(50));
    h.label(&hot, LabelClass::CexHot, "Bybit");
    h.store.put_deposit(&DepositAddr { address: deposit.clone(), entity_id: 1, exchange: "bybit".into(), status: DepositStatus::Qualified, senders: 4, first_seen: T0 }).await.unwrap();
    let payers = [WALLET.to_string(), addr(61), addr(62), addr(63)];
    let paid = [(5 * SOL, 0), (3 * SOL, 400_000_000), (0, 900_000_000), (SOL, 0)];
    let book: Vec<Payer> = payers.iter().zip(paid).map(|(w, (lamports, usd_raw))| Payer { wallet: w.clone(), lamports, usd_raw, txs: 1, first: Some(T0), last: Some(T0) }).collect();
    h.app.record_payers(&deposit, "bybit", Some(&hot), book).await;
    born(&h, WALLET, Some(30 * DAY)).await;
    born(&h, &payers[1], Some(3 * DAY)).await;
    born(&h, &payers[2], Some(3_600)).await;
    born(&h, &payers[3], None).await;
    h.tg.clear();
    (h, deposit, payers)
}

/// Where each payer stands on the deposit screen, top to bottom.
fn order(text: &str, payers: &[String]) -> Vec<usize> {
    let mut found: Vec<(usize, usize)> = payers.iter().enumerate().filter_map(|(i, p)| text.find(&format!(">{}</a>", short(p))).map(|at| (at, i))).collect();
    found.sort();
    found.into_iter().map(|(_, i)| i).collect()
}

#[tokio::test]
async fn a_deposit_address_ranks_its_payers_by_value_or_newest_first() {
    let (h, deposit, payers) = deposit_with_payers().await;

    // No SOL price: SOL and dollars are each measured against their own total.
    h.press(ADMIN, &format!("dp:{deposit}:v:e1"), 9).await;
    let (text, buttons) = last_edit(&h);
    for part in [
        "📥 <b>Deposit address</b>",
        "🏦 Bybit",
        "👁 watched",
        "<b>Payers (4)</b> · by volume",
        "5 SOL · 1 payment · 30d old",
        "3 SOL + $400.00",
        "$900.00 · 1 payment · 60m old",
        "1 SOL · 1 payment · busy",
    ] {
        assert!(text.contains(part), "missing {part:?} in:\n{text}");
    }
    assert_eq!(order(&text, &payers), vec![2, 0, 1, 3], "$900 is all the dollars; 5 SOL most of the SOL:\n{text}");
    assert!(text.contains(&format!("<code>{}</code>", payers[2])), "every address in full, to copy");
    let tag = format!("d{}", &deposit[..8]);
    assert!(buttons.contains(&(format!("1 · {}", short(&payers[2])), format!("wc:{}:{tag}", payers[2]))), "{buttons:?}");
    assert!(buttons.contains(&("« E#1".to_string(), "ev:1".to_string())), "{buttons:?}");

    // With a SOL price ($150), value decides: $900, then 3 SOL + $400 ($850), then 5 SOL ($750).
    let venue = Arc::new(FakeVenue::default());
    venue.price(USDC, 1e9 / 150e6);
    h.app.set_venue(venue);
    h.press(ADMIN, &format!("dp:{deposit}:v:e1"), 9).await;
    assert_eq!(order(&last_edit(&h).0, &payers), vec![2, 1, 0, 3]);

    // Newest first: the hour-old wallet, then three days, then thirty; a busy one last.
    h.press(ADMIN, &format!("dp:{deposit}:n:e1"), 9).await;
    let (text, buttons) = last_edit(&h);
    assert!(text.contains("<b>Payers (4)</b> · newest first"), "{text}");
    assert_eq!(order(&text, &payers), vec![2, 1, 0, 3]);
    assert!(buttons.contains(&("✓ 🆕 Newest".to_string(), format!("dp:{deposit}:n:e1"))), "{buttons:?}");

    // A wallet opened from it comes back to it by the address's first characters.
    h.press(ADMIN, &format!("wc:{}:{tag}", payers[1]), 9).await;
    let (_, buttons) = last_edit(&h);
    assert!(buttons.contains(&("« Deposit".to_string(), format!("dp:{}:v", &deposit[..8]))), "{buttons:?}");
    h.press(ADMIN, &format!("dp:{}:v", &deposit[..8]), 9).await;
    assert!(last_edit(&h).0.contains("<b>Payers (4)</b>"));
}

#[tokio::test]
async fn the_trader_page_and_its_cash_outs_lead_to_the_deposit_address() {
    let (h, deposit, _) = deposit_with_payers().await;
    let page = h.say(ADMIN, "/entity 1").await.remove(0);
    for part in ["<b>🏦 Cash-outs</b>", "<b>Bybit</b>", &format!("{}</a> · 👁 watched · 4 payers · 9 SOL + $1,300.00", short(&deposit))] {
        assert!(page.contains(part), "missing {part:?} in:\n{page}");
    }
    h.press(ADMIN, "xc:1", 9).await;
    let (text, buttons) = last_edit(&h);
    assert!(text.contains("Cash-outs · E#1 whale") && text.contains("Tap one to see every wallet that pays in"), "{text}");
    assert!(buttons.contains(&(format!("👁 Bybit · {}", short(&deposit)), format!("dp:{deposit}:v:x1"))), "{buttons:?}");
    h.press(ADMIN, &format!("dp:{deposit}:v:x1"), 9).await;
    assert!(last_edit(&h).1.contains(&("« Cash-outs".to_string(), "xc:1".to_string())));
}

#[tokio::test]
async fn behaviour_reads_a_wallets_latest_trades_and_names_its_apps() {
    let h = harness();
    // A real FOMO trade: the relayer signs and pays, the trader buys on PumpSwap.
    let trader = "ABEqghMyf1D5Hjyh8pjZAJEkjtJLiXUbbSBfm8KBeY8o";
    let sig = h.rpc.put(&fixture("fomo_buy"));
    h.rpc.push_sig(trader, &sig, false);
    h.say(ADMIN, &format!("/wallet {trader}")).await;
    let buttons = h.tg.last_buttons(ADMIN);
    assert!(buttons.contains(&("🔬 Behaviour".to_string(), format!("pf:{trader}"))), "{buttons:?}");

    h.press(ADMIN, &format!("pf:{trader}"), 4).await;
    settle().await;
    let edits = h.tg.edits();
    assert!(edits[0].2.starts_with("⏳ Reading its latest transactions…"), "the card says it is working: {}", edits[0].2);
    let done = &edits.last().unwrap().2;
    for part in ["🔬 <b>Behaviour</b> · last 1 transaction", "1 trade · 1 buy · on FOMO, PumpSwap"] {
        assert!(done.contains(part), "missing {part:?} in:\n{done}");
    }
    assert!(!done.contains("Reading its latest"), "{done}");
    let profile = h.app.profile(trader).await.unwrap();
    assert_eq!((profile.buys, profile.used.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>()), (1, vec!["FOMO", "PumpSwap"]));
    // Kept for six hours: a second tap reads nothing.
    let before = h.rpc.calls.lock().len();
    h.press(ADMIN, &format!("pf:{trader}"), 4).await;
    settle().await;
    assert_eq!(h.rpc.calls.lock().len(), before);
}

#[tokio::test]
async fn an_admin_decides_from_a_wallets_card_and_lands_back_on_it() {
    let h = harness();
    h.say(ADMIN, &format!("/track {WALLET} whale")).await;
    h.store.upsert_account(FRIEND, "friend", false, T0).await.unwrap();
    h.app.add_evidence(OTHER, 1, regnerus::identity::score::kind::DIRECT_FUNDING, None, vec![], serde_json::json!({}), regnerus::identity::Unique::Key("f".into())).await.unwrap();
    h.press(ADMIN, "tc:1", 6).await;
    let (text, buttons) = last_edit(&h);
    assert!(text.contains("To check · E#1 whale") && text.contains("· <b>45</b> · first funds came from it"), "{text}");
    let open = format!("wc:{OTHER}:k1");
    assert!(buttons.iter().any(|(_, d)| *d == open), "{buttons:?}");

    h.press(ADMIN, &open, 6).await;
    let (text, buttons) = last_edit(&h);
    assert!(text.contains("🟡 Maybe <b>E#1 whale</b> · score <b>45</b> of 70"), "{text}");
    for wanted in [("✅ It's them", format!("ok:{OTHER}:k1")), ("❌ Not them", format!("no:{OTHER}:k1")), ("« To check", "tc:1".to_string())] {
        assert!(buttons.contains(&(wanted.0.to_string(), wanted.1.clone())), "missing {wanted:?} in {buttons:?}");
    }
    // Someone who is not an admin sees no decision buttons, and cannot press them.
    h.press(FRIEND, &open, 7).await;
    assert!(!last_edit(&h).1.iter().any(|(_, d)| d.starts_with("ok:")));
    h.tg.clear();
    h.press(FRIEND, &format!("ok:{OTHER}:k1"), 7).await;
    assert_eq!(h.tg.toasts(), vec!["Only an admin can confirm a wallet."]);
    assert!(h.tg.edits().is_empty());

    // The admin's tap: linked, and the same card says so, with its way back.
    h.press(ADMIN, &format!("ok:{OTHER}:k1"), 6).await;
    let (text, buttons) = last_edit(&h);
    assert!(text.starts_with("✅ Confirmed.") && text.contains("linked by an admin"), "{text}");
    assert!(buttons.contains(&("« To check".to_string(), "tc:1".to_string())) && buttons.contains(&("❌ Unlink".to_string(), format!("no:{OTHER}:k1"))), "{buttons:?}");
    assert_eq!(h.store.wallet(OTHER).await.unwrap().unwrap().state, WalletState::Linked);
    h.press(ADMIN, &format!("no:{OTHER}:k1"), 6).await;
    assert!(last_edit(&h).0.contains("❌ Not <b>E#1 whale</b>'s · ruled out by an admin"), "{}", last_edit(&h).0);
}

#[tokio::test]
async fn exchanges_waiting_for_a_name_are_a_queue_and_each_is_named_from_it() {
    let h = harness();
    h.say(ADMIN, &format!("/track {WALLET} me")).await;
    let (svc, deposit) = (addr(84), addr(81));
    busy_service(&h, &svc, 25);
    h.rpc.usdc(WALLET, &deposit, 1_500_000, "sigUsdc1", T0 - 8_000);
    h.rpc.usdc(&addr(83), &deposit, 2_000_000, "sigSiblingUsdc", T0 - 7_000);
    h.rpc.usdc(&deposit, &svc, 3_500_000, "sigUsdcSweep", T0 - 6_900);
    h.say(ADMIN, &format!("/trail {WALLET}")).await;
    h.work().await;

    h.press(ADMIN, "m:forensics", 3).await;
    let (_, buttons) = last_edit(&h);
    assert!(buttons.contains(&("❓ Name exchanges (1)".to_string(), "m:unnamed".to_string())), "{buttons:?}");
    h.press(ADMIN, "m:unnamed", 3).await;
    let (text, buttons) = last_edit(&h);
    assert!(text.contains("Exchanges to name (1)") && text.contains(&format!("{}</a> · 1 deposit address · E#1", short(&svc))), "{text}");
    assert!(buttons.contains(&(format!("1 · {}", short(&svc)), format!("la:{svc}:u"))), "{buttons:?}");
    h.press(ADMIN, &format!("la:{svc}:u"), 3).await;
    let (text, buttons) = last_edit(&h);
    assert!(text.contains("Which exchange is this deposit address at?") && text.contains(&short(&deposit)), "{text}");
    assert!(buttons.contains(&("« To name".to_string(), "m:unnamed".to_string())) && buttons.contains(&("📥 Payers".to_string(), format!("dp:{deposit}:v"))), "{buttons:?}");

    // Its deposit address says it is waiting, and an admin can name it from there.
    h.press(ADMIN, &format!("dp:{deposit}:v"), 3).await;
    let (text, buttons) = last_edit(&h);
    assert!(text.contains("❓ needs a name") && text.contains("Waiting for the exchange's name"), "{text}");
    assert!(buttons.contains(&("🏷 Name the exchange".to_string(), format!("la:{svc}:d{}", &deposit[..8]))), "{buttons:?}");

    h.press(ADMIN, &format!("lx:{svc}:3"), 3).await;
    let (text, _) = last_edit(&h);
    assert!(text.contains("✅ <b>Coinbase</b>") && text.contains("1 deposit address is now watched"), "{text}");
    assert_eq!(h.store.deposit(&deposit).await.unwrap().unwrap().status, DepositStatus::Qualified);
    assert_eq!(h.app.payer_book(&deposit).await.unwrap().exchange, "coinbase");
    h.press(ADMIN, "m:unnamed", 3).await;
    assert!(last_edit(&h).0.contains("Nothing waiting"));
}

#[tokio::test]
async fn cancelling_a_typed_exchange_name_drops_the_question() {
    let h = harness();
    h.say(ADMIN, &format!("/track {WALLET} me")).await;
    let svc = addr(84);
    // "Other…" asks for the name; Cancel goes back to the exchange question.
    h.press(ADMIN, &format!("lo:{svc}"), 3).await;
    assert!(last_edit(&h).1.contains(&("✖ Cancel".to_string(), format!("la:{svc}"))), "{:?}", last_edit(&h).1);
    h.press(ADMIN, &format!("la:{svc}"), 3).await;
    // The next paste is a wallet to track, not the exchange's name.
    h.say(ADMIN, OTHER).await;
    assert!(h.app.labels.get(&svc).is_none(), "the busy address was named after a pasted wallet");
    assert_eq!(h.store.wallet(OTHER).await.unwrap().unwrap().entity_id, Some(2));
}

#[tokio::test]
async fn update_reads_a_deposit_address_again_and_fills_in_its_payers() {
    let h = harness();
    h.say(ADMIN, &format!("/track {WALLET} whale")).await;
    let (deposit, hot) = (addr(60), addr(50));
    h.label(&hot, LabelClass::CexHot, "Binance");
    // Saved before payers were recorded: the screen only knows it exists.
    h.store.put_deposit(&DepositAddr { address: deposit.clone(), entity_id: 1, exchange: "binance".into(), status: DepositStatus::Qualified, senders: 2, first_seen: T0 }).await.unwrap();
    h.rpc.transfer(WALLET, &deposit, 2 * SOL, "sigIn1", T0 - 900);
    h.rpc.transfer(&addr(61), &deposit, 4 * SOL, "sigIn2", T0 - 800);
    h.rpc.transfer(&deposit, &hot, 6 * SOL, "sigOut", T0 - 700);
    h.press(ADMIN, &format!("dp:{deposit}:v"), 8).await;
    assert!(last_edit(&h).0.contains("No payers recorded yet"), "{}", last_edit(&h).0);

    h.press(ADMIN, &format!("dr:{deposit}"), 8).await;
    settle().await;
    assert!(h.tg.toasts().last().unwrap().contains("Reading it now"));
    let (text, _) = last_edit(&h);
    assert!(text.contains("<b>Payers (2)</b>") && text.contains("4 SOL · 1 payment") && text.contains("2 SOL · 1 payment"), "{text}");
    assert_eq!(h.app.payer_book(&deposit).await.unwrap().sweeps_to.as_deref(), Some(hot.as_str()));
}

#[test]
fn the_brains_answer_is_a_list_with_its_addresses_as_buttons() {
    let answer = format!(
        "**Cashes out at Bybit.**\n\n### Deposit addresses:\n- {OTHER} · Bybit · 3 payers · 8.4 SOL\nWallets:\n* {WALLET_2} · 2.1 SOL · 3d old · possible <E#1>\n\nNext:\n- behaviour on {WALLET_2}"
    );
    let card = regnerus::bot::case::brain_card(&answer);
    let text = &card.text;
    for part in [
        "🧠 Cashes out at Bybit.",
        "<b>Deposit addresses:</b>",
        &format!("• <a href=\"https://solscan.io/account/{OTHER}\">{}</a> · Bybit · 3 payers · 8.4 SOL", short(OTHER)),
        "<b>Wallets:</b>",
        "possible &lt;E#1&gt;",
        "<blockquote expandable>📋 Addresses",
        &format!("<code>{WALLET_2}</code>"),
    ] {
        assert!(text.contains(part), "missing {part:?} in:\n{text}");
    }
    assert!(!text.contains("**") && !text.contains("###"), "markdown it was told not to use is dropped:\n{text}");
    let data: Vec<String> = card
        .keyboard
        .iter()
        .flatten()
        .map(|b| match b {
            regnerus::bot::telegram::Button::Callback { data, .. } => data.clone(),
            regnerus::bot::telegram::Button::Url { url, .. } => url.clone(),
        })
        .collect();
    assert_eq!(data, vec![format!("y:{OTHER}"), format!("y:{WALLET_2}")], "one button per address, once each");
}

#[tokio::test]
async fn a_scan_that_never_lands_stops_being_promised() {
    let h = harness_with(&[("SCAN_ON_TRACK", "on")]);
    assert!(h.say(ADMIN, WALLET).await[0].contains("Scanning its trail"));
    // Two hours on, its job has not run (no allowance, or it gave up).
    h.advance(2 * 3_600 + 1);
    let page = h.say(ADMIN, "/entity 1").await.remove(0);
    assert!(!page.contains("Scanning its trail") && page.contains("🏦 Cash-outs: not scanned yet · tap 🧭 Trail"), "{page}");
}
