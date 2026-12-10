//! The trail engine against a scripted chain: trace back, exit watch, the
//! deposit test and its tripwire, the exchange hop match, and the walk.

mod common;

use common::*;
use regnerus::identity::score::kind;
use regnerus::model::*;
use regnerus::obs::budget::Lane;
use regnerus::pipeline::Outcome;
use regnerus::store::Store;
use regnerus::trail::back::{hop_fit, is_round};
use serde_json::json;

const HOUR: i64 = 3_600;

async fn tracked() -> Harness {
    let h = harness();
    h.say(ADMIN, &format!("/track {WALLET} whale")).await;
    h.store.upsert_account(FRIEND, "friend", false, T0).await.unwrap();
    h.store.set_follow(FRIEND, 1, FollowMode::Cards).await.unwrap();
    // The root's own trace-back, queued by /track.
    h.advance(30);
    h.work().await;
    h.tg.clear();
    h
}

fn hot() -> String {
    addr(50)
}

fn kinds_of(rows: &[Evidence]) -> Vec<(&str, i32)> {
    rows.iter().filter(|e| !e.voided).map(|e| (e.kind.as_str(), e.points)).collect()
}

#[test]
fn a_withdrawal_fits_a_deposit_by_amount_and_time() {
    let deposit = 5_370_000_000u64;
    assert_eq!(hop_fit(deposit, 1_000, deposit - 5_000_000, 1_000 + 20 * 60, 6 * HOUR), Some(true), "a few thousandths short, twenty minutes later");
    assert_eq!(hop_fit(deposit, 1_000, deposit - 150_000_000, 1_000 + 20 * 60, 6 * HOUR), Some(false), "within three percent: a loose fit");
    assert_eq!(hop_fit(deposit, 1_000, deposit - 5_000_000, 1_000 + 3 * HOUR, 6 * HOUR), Some(false), "hours later: loose");
    assert_eq!(hop_fit(deposit, 1_000, deposit - 400_000_000, 1_000 + 60, 6 * HOUR), None, "too far short");
    assert_eq!(hop_fit(deposit, 1_000, deposit + 1, 1_000 + 60, 6 * HOUR), None, "more came out than went in");
    assert_eq!(hop_fit(deposit, 1_000, deposit, 1_000 + 7 * HOUR, 6 * HOUR), None, "after the window");
    assert_eq!(hop_fit(deposit, 1_000, deposit, 900, 6 * HOUR), None, "before the deposit");
    // Round amounts match by chance: never a tight fit.
    assert!(is_round(5 * SOL) && !is_round(deposit));
    assert_eq!(hop_fit(5 * SOL, 1_000, 5 * SOL - 5_000_000, 1_000 + 60, 6 * HOUR), Some(false));
}

#[tokio::test]
async fn a_wallet_first_funded_by_a_linked_wallet_becomes_a_candidate() {
    let h = tracked().await;
    let fresh = addr(10);
    h.rpc.transfer(WALLET, &fresh, 2 * SOL, "sigFundFresh", T0 + 10);
    h.rpc.transfer(&fresh, &addr(11), SOL / 2, "sigLater", T0 + 500);

    h.app.enqueue("trace_back", &fresh, None, json!({ "hops": 2 }), 0).await;
    h.work().await;

    let wallet = h.store.wallet(&fresh).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.score, wallet.entity_id), (WalletState::Candidate, 45, Some(1)));
    let rows = h.store.evidence_of_wallet(&fresh).await.unwrap();
    assert_eq!(kinds_of(&rows), vec![(kind::DIRECT_FUNDING, 45)]);
    assert_eq!(rows[0].signatures, vec!["sigFundFresh".to_string()], "the funding transaction is the evidence");
    assert!(h.tg.last_to(FRIEND).contains("Possible new wallet"));
    // The answer is kept: asked again, the chain is not read again.
    let funder = h.store.doc("funder", &fresh).await.unwrap().unwrap();
    assert_eq!((funder["funder"].as_str(), funder["lamports"].as_u64()), (Some(WALLET), Some(2 * SOL)));
    let reads = h.rpc.calls.lock().len();
    h.app.enqueue("trace_back", &fresh, None, json!({ "hops": 0 }), 0).await;
    h.work().await;
    assert_eq!(h.rpc.calls.lock().len(), reads, "the second look-up came from the cache");
    assert!(h.rpc.calls.lock().iter().filter(|c| c.starts_with("raw:") || c.starts_with("tx:")).all(|c| c.ends_with("forensics") || c.ends_with("watch")), "forensics never rides the copy lane");
}

#[tokio::test]
async fn the_wallet_that_funded_a_tracked_wallet_is_surfaced_as_its_possible_parent() {
    let h = harness();
    let (parent, grandparent) = (addr(15), addr(16));
    h.rpc.transfer(&grandparent, &parent, 50 * SOL, "sigGrand", T0 - 20_000);
    h.rpc.transfer(&parent, WALLET, 10 * SOL, "sigParent", T0 - 10_000);
    h.say(ADMIN, &format!("/track {WALLET} whale")).await;
    h.tg.clear();
    assert_eq!(h.work().await, 0, "the trace-back waits a moment after tracking");
    h.advance(30);
    h.work().await;

    // The parent is proposed, with the funding transaction as its evidence. It is not linked.
    let wallet = h.store.wallet(&parent).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.score, wallet.entity_id), (WalletState::Candidate, 45, Some(1)));
    let rows = h.store.evidence_of_wallet(&parent).await.unwrap();
    assert_eq!((kinds_of(&rows), rows[0].signatures.clone()), (vec![(kind::FUNDED_LINKED, 45)], vec!["sigParent".to_string()]));
    let notice = h.tg.last_to(ADMIN);
    assert!(notice.contains("Possible new wallet") && notice.contains("it gave a linked wallet its first funds <b>+45</b>"), "{notice}");
    // Its own funder is looked up next, but a grandparent is not proposed on that alone.
    assert!(h.store.doc("funder", &parent).await.unwrap().is_some());
    assert_eq!(h.store.wallet(&grandparent).await.unwrap(), None);
    // A labelled funder is a service, not a parent.
    let h = harness();
    h.label(&parent, LabelClass::Onramp, "MoonPay");
    h.rpc.transfer(&parent, WALLET, 10 * SOL, "sigParent", T0 - 10_000);
    h.say(ADMIN, &format!("/track {WALLET} whale")).await;
    h.advance(30);
    h.work().await;
    assert_eq!(h.store.wallet(&parent).await.unwrap(), None);
}

/// Makes `address` look busy: a full page of 1,000 signatures inside half an
/// hour, then `recipients` SOL payments out of it to distinct wallets, newest.
fn busy(h: &Harness, address: &str, recipients: u8) {
    {
        let mut sigs = h.rpc.sigs.lock();
        let list = sigs.entry(address.to_string()).or_default();
        for i in 0..1_000i64 {
            list.insert(0, regnerus::chain::solana::rpc::SignatureInfo { signature: format!("sigBusy{address}{i}"), slot: 0, failed: false, block_time: Some(T0 - 5_000 + i) });
        }
    }
    for i in 0..recipients {
        h.rpc.transfer(address, &addr(150 + i), SOL, &format!("sigPay{address}{i}"), T0 - 3_000 + i as i64);
    }
}

#[tokio::test]
async fn a_busy_broad_funder_is_a_service_and_gets_no_evidence() {
    let h = harness();
    let bybit = addr(17);
    busy(&h, &bybit, 25);
    h.rpc.transfer(&bybit, WALLET, 10 * SOL, "sigWithdrawal", T0 - 1_000);
    h.say(ADMIN, &format!("/track {WALLET} me")).await;
    h.advance(30);
    h.work().await;

    assert_eq!(h.store.wallet(&bybit).await.unwrap(), None, "an exchange hot wallet is nobody's wallet");
    assert_eq!(h.app.labels.get(&bybit).map(|l| l.class), Some(LabelClass::Hub));
    assert_eq!(h.store.doc("service", &bybit).await.unwrap().unwrap()["service"], json!(true));
    assert!(!h.tg.last_to(ADMIN).contains("Possible new wallet"));
}

#[tokio::test]
async fn a_busy_trading_bot_with_few_transfers_is_still_a_person() {
    let h = harness();
    let bot = addr(18);
    busy(&h, &bot, 3);
    h.rpc.transfer(&bot, WALLET, 10 * SOL, "sigBotFunds", T0 - 1_000);
    h.say(ADMIN, &format!("/track {WALLET} me")).await;
    h.advance(30);
    h.work().await;

    let wallet = h.store.wallet(&bot).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.score), (WalletState::Candidate, 45));
    assert_eq!(kinds_of(&h.store.evidence_of_wallet(&bot).await.unwrap()), vec![(kind::FUNDED_LINKED, 45)]);
    assert_eq!(h.store.doc("service", &bot).await.unwrap().unwrap()["service"], json!(false));
    // An answer kept from before the rules changed is not trusted: it is asked again.
    h.store.put_doc("service", &bot, &json!({ "service": true, "at": h.app.now() }), h.app.now()).await.unwrap();
    assert_eq!(h.app.service_check(&bot).await, Some(false));
    assert_eq!(h.store.doc("service", &bot).await.unwrap().unwrap()["rules"], json!(regnerus::trail::service::SERVICE_RULES));
}

#[tokio::test]
async fn the_gate_lets_evidence_through_when_the_node_fails() {
    let h = harness();
    let parent = addr(19);
    h.rpc.transfer(&parent, WALLET, 10 * SOL, "sigParentFunds", T0 - 1_000);
    h.rpc.broken_sigs.lock().insert(parent.clone());
    h.say(ADMIN, &format!("/track {WALLET} me")).await;
    h.advance(30);
    h.work().await;

    assert_eq!(h.store.wallet(&parent).await.unwrap().unwrap().state, WalletState::Candidate, "a failed check does not block");
    assert_eq!(h.store.doc("service", &parent).await.unwrap(), None, "and nothing is cached from it");
}

#[tokio::test]
async fn a_wallet_first_funded_with_usdc_by_a_linked_wallet_becomes_a_candidate() {
    let h = tracked().await;
    let fresh = addr(10);
    h.rpc.usdc(WALLET, &fresh, 50_000_000, "sigUsdcFund", T0 + 10);
    h.app.enqueue("trace_back", &fresh, None, json!({ "hops": 2 }), 0).await;
    h.work().await;
    let wallet = h.store.wallet(&fresh).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.score), (WalletState::Candidate, 45));
    let rows = h.store.evidence_of_wallet(&fresh).await.unwrap();
    assert_eq!(kinds_of(&rows), vec![(kind::DIRECT_FUNDING, 45)]);
    assert_eq!(rows[0].details["mint"], json!(USDC));
    assert!(h.tg.last_to(FRIEND).contains("first funds came from a linked wallet"), "{}", h.tg.last_to(FRIEND));

    // Dollars withdrawn from an exchange are not matched against SOL deposits.
    h.label(&hot(), LabelClass::CexHot, "Binance");
    let withdrawn = addr(11);
    h.rpc.usdc(&hot(), &withdrawn, 5_370_000, "sigUsdcWithdrawal", T0 + 20);
    h.app.enqueue("trace_back", &withdrawn, Some(1), json!({ "hops": 2 }), 0).await;
    h.work().await;
    assert_eq!(h.store.wallet(&withdrawn).await.unwrap(), None);
    assert_eq!(h.store.doc("cexfund", &format!("binance:{withdrawn}")).await.unwrap(), None);
}

#[tokio::test]
async fn usdc_sent_to_a_fresh_wallet_marks_a_successor_once_it_moves() {
    let h = tracked().await;
    let successor = addr(30);
    h.rpc.usdc(WALLET, &successor, 20_000_000, "sigUsdcSeed", T0 + 40);
    h.app.process_signature(WALLET, "sigUsdcSeed", true, false).await;
    h.advance(120);
    h.work().await;
    assert_eq!(h.store.wallet(&successor).await.unwrap(), None, "untouched: no evidence yet");
    // It spends some: a wallet, and its first funds came from the entity.
    h.rpc.usdc(&successor, &addr(39), 5_000_000, "sigUsdcSpend", T0 + 2_000);
    h.advance(3_600);
    h.work().await;
    let wallet = h.store.wallet(&successor).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.score), (WalletState::Candidate, 45));
    assert_eq!(kinds_of(&h.store.evidence_of_wallet(&successor).await.unwrap()), vec![(kind::DIRECT_FUNDING, 45)]);
}

#[tokio::test]
async fn a_small_first_send_to_a_fresh_wallet_is_followed() {
    let h = tracked().await;
    // Below the exit watch's 0.05 SOL, but the first money the address ever got.
    let fresh = addr(33);
    h.rpc.transfer(WALLET, &fresh, SOL / 100, "sigTestSend", T0 + 40);
    h.rpc.transfer(&fresh, &addr(35), SOL / 200, "sigFreshMoves", T0 + 60);
    h.app.process_signature(WALLET, "sigTestSend", true, false).await;
    // The same amount to an address with a history: one listing, then nothing.
    let old = addr(34);
    h.rpc.transfer(&addr(36), &old, SOL, "sigOldHistory", T0 - 5_000);
    h.rpc.transfer(WALLET, &old, SOL / 100, "sigToOld", T0 + 41);
    h.app.process_signature(WALLET, "sigToOld", true, false).await;
    // Dust is never queued at all.
    h.rpc.transfer(WALLET, &addr(37), 500_000, "sigDustOut", T0 + 42);
    h.app.process_signature(WALLET, "sigDustOut", true, false).await;
    assert_eq!(h.store.job_counts().await.unwrap().0, 2);

    h.advance(120);
    h.work().await;
    let wallet = h.store.wallet(&fresh).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.score), (WalletState::Candidate, 45));
    assert_eq!(h.store.wallet(&old).await.unwrap(), None);
    let listings = h.rpc.calls.lock().iter().filter(|c| c.starts_with(&format!("sigs:{old}:"))).count();
    assert_eq!(listings, 1, "one cheap listing for a small send to an old address");
}

#[tokio::test]
async fn a_plain_funder_is_followed_upward_until_the_hop_limit() {
    let h = tracked().await;
    let (top, middle, bottom) = (addr(12), addr(13), addr(14));
    h.rpc.transfer(WALLET, &top, 3 * SOL, "sigTop", T0 + 1);
    h.rpc.transfer(&top, &middle, 2 * SOL, "sigMiddle", T0 + 2);
    h.rpc.transfer(&middle, &bottom, SOL, "sigBottom", T0 + 3);

    // One hop is not enough to reach the linked wallet from the bottom.
    h.app.enqueue("trace_back", &bottom, None, json!({ "hops": 1 }), 0).await;
    h.work().await;
    assert_eq!(h.store.wallet(&top).await.unwrap(), None, "the walk stopped at the middle");
    assert!(h.store.doc("funder", &middle).await.unwrap().is_some());
    // Two hops reach it: the wallet the entity funded is the candidate, not the ones below.
    h.app.enqueue("trace_back", &bottom, None, json!({ "hops": 2 }), 0).await;
    h.work().await;
    assert_eq!(h.store.wallet(&top).await.unwrap().unwrap().state, WalletState::Candidate);
    assert_eq!(h.store.wallet(&middle).await.unwrap(), None);
    assert_eq!(h.store.wallet(&bottom).await.unwrap(), None);
}

/// E#1's root pays into a deposit address that another wallet also uses.
async fn with_deposit(h: &Harness, deposit: &str, lamports: u64) -> String {
    let sibling = addr(21);
    // Hot wallets are numbered; the exchange is the first word of the label.
    h.label(&hot(), LabelClass::CexHot, "Binance 2");
    h.rpc.transfer(&sibling, deposit, 3 * SOL, "sigSiblingIn", T0 - 5_000);
    h.rpc.transfer(deposit, &hot(), 3 * SOL, "sigSweep1", T0 - 4_900);
    h.rpc.transfer(WALLET, deposit, lamports, "sigDeposit", T0 + 40);
    h.rpc.transfer(deposit, &hot(), lamports, "sigSweep2", T0 + 45);
    assert_eq!(h.app.process_signature(WALLET, "sigDeposit", true, false).await, Outcome::Transfers(1));
    settle().await;
    sibling
}

async fn deposit_status(h: &Harness, deposit: &str) -> DepositStatus {
    h.store.deposit(deposit).await.unwrap().unwrap().status
}

/// Whether a wallet is linked to E#1.
async fn is_linked(h: &Harness, wallet: &str) -> bool {
    h.store.wallet(wallet).await.unwrap().is_some_and(|w| w.state == WalletState::Linked && w.entity_id == Some(1))
}

#[tokio::test]
async fn an_admin_can_stop_watching_a_deposit_address_or_remove_it_and_put_it_back() {
    use regnerus::chain::solana::stream::AddressSource;
    let h = tracked().await;
    let deposit = addr(20);
    let sibling = with_deposit(&h, &deposit, 5 * SOL).await;
    h.advance(120);
    h.work().await;
    let markup = || h.tg.of("editMessageText").pop().unwrap()["reply_markup"].to_string();
    assert_eq!(deposit_status(&h, &deposit).await, DepositStatus::Qualified);
    assert!(h.app.addresses().await.contains(&deposit) && is_linked(&h, &sibling).await);

    // Its page offers both to an admin, and neither to anyone else.
    h.press(FRIEND, &format!("dp:{deposit}:v:e1"), 50).await;
    assert!(!markup().contains("uw:") && !markup().contains("ua:"), "{}", markup());
    h.press(FRIEND, &format!("uw:{deposit}:e1"), 50).await;
    assert!(h.tg.toasts().pop().unwrap().contains("Only an admin"));
    assert_eq!(deposit_status(&h, &deposit).await, DepositStatus::Qualified);
    h.press(ADMIN, &format!("dp:{deposit}:v:e1"), 50).await;
    assert!(markup().contains(&format!("uw:{deposit}:e1")) && markup().contains(&format!("ua:{deposit}:e1")), "{}", markup());

    // Stop watching: off the stream, and what it proved stands.
    h.press(ADMIN, &format!("uw:{deposit}:e1"), 50).await;
    let screen = h.tg.edits().pop().unwrap().2;
    assert!(screen.contains("Stopped watching") && screen.contains("🚫 not watched") && screen.contains("what was found before stands"), "{screen}");
    assert!(markup().contains(&format!("rw:{deposit}:e1")) && markup().contains("ev:1"), "{}", markup());
    assert_eq!(deposit_status(&h, &deposit).await, DepositStatus::Unwatched);
    assert!(!h.app.addresses().await.contains(&deposit) && is_linked(&h, &sibling).await);
    let card = h.say(ADMIN, "/entity 1").await.remove(0);
    assert!(card.contains("🚫 not watched"), "still on the trader's page, as what it is:\n{card}");
    // A wallet that pays in now is nobody: nothing listens, and nothing is proven.
    let stranger = addr(22);
    h.rpc.transfer(&stranger, &deposit, 7 * SOL, "sigUnwatched", T0 + 9_000);
    h.app.process_signature(&deposit, "sigUnwatched", true, false).await;
    settle().await;
    h.work().await;
    assert!(!is_linked(&h, &stranger).await);
    // Nor does anything switch it back on: not a new look at the trail.
    h.say(ADMIN, &format!("/trail {WALLET}")).await;
    h.work().await;
    assert_eq!(deposit_status(&h, &deposit).await, DepositStatus::Unwatched);

    // Watch again: back on the stream, and who paid in meanwhile is read.
    h.press(ADMIN, &format!("rw:{deposit}:e1"), 50).await;
    assert!(h.tg.edits().pop().unwrap().2.contains("Watching") && h.app.addresses().await.contains(&deposit));
    h.work().await;
    assert!(is_linked(&h, &stranger).await, "the payer it missed is proven from its history");

    // Remove asks first, and says what goes with it.
    h.press(ADMIN, &format!("ua:{deposit}:e1"), 50).await;
    let ask = h.tg.edits().pop().unwrap().2;
    assert!(ask.contains("Remove this deposit address from E#1?") && ask.contains("2 wallets linked for paying into it are judged again"), "{ask}");
    assert!(markup().contains(&format!("ud:{deposit}:e1")) && markup().contains(&format!("dp:{deposit}:v:e1")), "{}", markup());
    assert_eq!(deposit_status(&h, &deposit).await, DepositStatus::Qualified, "nothing happens until it is confirmed");
    h.press(ADMIN, &format!("ud:{deposit}:e1"), 50).await;
    let screen = h.tg.edits().pop().unwrap().2;
    assert!(screen.contains("Removed") && screen.contains("2 wallets were judged again without it; 2 no longer linked") && screen.contains("🗑 removed"), "{screen}");
    assert_eq!(deposit_status(&h, &deposit).await, DepositStatus::Removed);
    assert!(!h.app.addresses().await.contains(&deposit));
    assert!(!is_linked(&h, &sibling).await && !is_linked(&h, &stranger).await, "the links it proved are taken back");
    let card = h.say(ADMIN, "/entity 1").await.remove(0);
    assert!(!card.contains(&regnerus::util::short(&deposit)), "gone from the trader's page:\n{card}");
    // It stays removed: the trader paying in again does not bring it back.
    h.rpc.transfer(WALLET, &deposit, SOL, "sigPaysAgain", T0 + 20_000);
    h.rpc.transfer(&deposit, &hot(), SOL, "sigSweep3", T0 + 20_010);
    h.app.process_signature(WALLET, "sigPaysAgain", true, false).await;
    settle().await;
    h.advance(120);
    h.work().await;
    assert_eq!(deposit_status(&h, &deposit).await, DepositStatus::Removed);
    assert!(!is_linked(&h, &sibling).await);

    // Put back, by command this time: watched, and everyone who paid in is proven again.
    let reply = h.say(ADMIN, &format!("/watch {deposit}")).await.join("\n");
    assert!(reply.contains("back on E#1, watched"), "{reply}");
    h.work().await;
    assert_eq!(deposit_status(&h, &deposit).await, DepositStatus::Qualified);
    assert!(h.app.addresses().await.contains(&deposit) && is_linked(&h, &sibling).await && is_linked(&h, &stranger).await);

    // The commands do the same, and say so when there is nothing to do.
    assert!(h.say(ADMIN, &format!("/unwatch {deposit}")).await.join("\n").contains("Stopped watching"));
    assert!(h.say(ADMIN, &format!("/unwatch {deposit}")).await.join("\n").contains("is not watched"));
    assert!(h.say(ADMIN, &format!("/unwatch {deposit} remove")).await.join("\n").contains("Removed"));
    assert_eq!(deposit_status(&h, &deposit).await, DepositStatus::Removed);
    assert!(h.say(ADMIN, &format!("/unwatch {}", addr(77))).await.join("\n").contains("is not an address the bot watches"));
    assert!(h.say(FRIEND, &format!("/unwatch {deposit}")).await.join("\n").contains("for admins"));
    // An address funded and not used yet, watched until it moves, is dropped the same way.
    let unused = addr(78);
    h.store.put_doc("dormant", &unused, &serde_json::json!({ "entity": 1, "from": WALLET, "amount": SOL, "at": T0 }), T0).await.unwrap();
    assert!(h.say(ADMIN, &format!("/unwatch {unused}")).await.join("\n").contains("funded and not used yet"));
    assert_eq!(h.store.doc("dormant", &unused).await.unwrap(), None);
}

#[tokio::test]
async fn paying_into_the_same_deposit_address_is_proof_and_the_address_becomes_a_tripwire() {
    let h = tracked().await;
    let deposit = addr(20);
    let sibling = with_deposit(&h, &deposit, 5 * SOL).await;

    // Nothing is decided at once: the sweep needs a moment to happen.
    assert_eq!(h.work().await, 0);
    assert_eq!(h.store.deposit(&deposit).await.unwrap(), None);
    h.advance(120);
    h.work().await;

    let tagged = h.store.deposit(&deposit).await.unwrap().unwrap();
    assert_eq!((tagged.entity_id, tagged.exchange.as_str(), tagged.status, tagged.senders), (1, "binance", DepositStatus::Qualified, 2));
    // The wallet that already paid in is the entity's: linked outright, and announced.
    let wallet = h.store.wallet(&sibling).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.linked_by, wallet.entity_id), (WalletState::Linked, Some(LinkedBy::Proof), Some(1)));
    let notice = h.tg.last_to(FRIEND);
    assert!(notice.contains("New wallet linked") && notice.contains("by proof"), "{notice}");
    assert_eq!(h.app.proof_count().await, 1);

    // The stream now watches the deposit address and the new wallet.
    use regnerus::chain::solana::stream::AddressSource;
    let watched = h.app.addresses().await;
    assert!(watched.contains(&deposit) && watched.contains(&sibling) && watched.contains(&WALLET.to_string()), "{watched:?}");
    // The trader page leads with where it cashes out: the exchange, then its deposit address.
    let card = h.say(ADMIN, "/entity 1").await.remove(0);
    for part in ["<b>🏦 Cash-outs</b>", "<b>Binance</b>", &regnerus::util::short(&deposit), "👁 watched · 2 payers · 8 SOL"] {
        assert!(card.contains(part), "missing {part:?} in:\n{card}");
    }
    assert!(h.tg.last_buttons(ADMIN).contains(&(format!("👁 Binance · {}", regnerus::util::short(&deposit)), format!("dp:{deposit}:v:e1"))));
    // Its deposit address: every payer, by volume, with what each paid.
    h.press(ADMIN, &format!("dp:{deposit}:v:e1"), 50).await;
    let screen = h.tg.edits().pop().unwrap().2;
    for part in ["📥 <b>Deposit address</b>", "Binance", "👁 watched", "<b>Payers (2)</b> · by volume", "5 SOL · 1 payment", "3 SOL · 1 payment", "📋 Addresses"] {
        assert!(screen.contains(part), "missing {part:?} in:\n{screen}");
    }
    assert!(screen.find(&regnerus::util::short(WALLET)) < screen.find(&regnerus::util::short(&sibling)), "the larger payer first:\n{screen}");

    // Weeks later a wallet nobody has seen pays in. That is the new-wallet alert.
    h.tg.clear();
    let stranger = addr(22);
    h.rpc.transfer(&stranger, &deposit, 7 * SOL, "sigTripwire", T0 + 9_000);
    assert_eq!(h.app.process_signature(&deposit, "sigTripwire", true, false).await, Outcome::Transfers(1));
    settle().await;
    let wallet = h.store.wallet(&stranger).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.linked_by), (WalletState::Linked, Some(LinkedBy::Proof)));
    let alert = h.tg.last_to(ADMIN);
    assert!(alert.contains("New wallet linked") && alert.contains("it paid into deposit address") && alert.contains("at Binance"), "{alert}");
    assert_eq!(h.app.proof_count().await, 2);
    // The payment is on the deposit's book: the newest payer, and the largest.
    let book = h.app.payer_book(&deposit).await.unwrap();
    assert_eq!(book.by_volume(None)[0].wallet, stranger);
    assert_eq!((book.by_volume(None)[0].lamports, book.by_volume(None)[0].txs), (7 * SOL, 1));
    // The sweep out of the deposit address is not a payment in: no proof for the exchange.
    assert_eq!(h.app.process_signature(&deposit, "sigSweep2", true, false).await, Outcome::Transfers(0));
    assert_eq!(h.store.wallet(&hot()).await.unwrap(), None);

    // A payment that arrived while the stream was down is found by the backfill.
    h.app.backfill_all().await; // the first pass only marks where the address's history stands
    let late = addr(25);
    h.rpc.transfer(&late, &deposit, 2 * SOL, "sigWhileDown", T0 + 9_200);
    assert!(h.app.backfill_all().await >= 1);
    settle().await;
    assert_eq!(h.store.wallet(&late).await.unwrap().unwrap().linked_by, Some(LinkedBy::Proof));
    // How new each new payer is: looked up off the stream, one listing each.
    h.work().await;
    assert!(h.app.born(&stranger).await.is_some() && h.app.born(&late).await.is_some());

    // The entity's own later deposits to it are recorded for hop matching, not re-inspected.
    h.rpc.transfer(WALLET, &deposit, 4 * SOL, "sigDepositAgain", T0 + 9_500);
    h.app.process_signature(WALLET, "sigDepositAgain", true, false).await;
    assert_eq!(h.store.docs("cexflow", "binance:1:", 10).await.unwrap().len(), 2);
    assert_eq!(h.store.job_counts().await.unwrap().0, 0);
}

#[tokio::test]
async fn dust_is_not_a_counterparty() {
    use regnerus::trail::is_dust;
    assert!(is_dust(None, 999_999) && !is_dust(None, 1_000_000));
    assert!(is_dust(Some(USDC), 9_999) && !is_dust(Some(USDC), 10_000));
    assert!(!is_dust(Some("mintX"), 1), "other tokens are hand-offs, not dust");

    let h = harness();
    let (target, funder, poisoner) = (addr(90), addr(91), addr(92));
    h.rpc.transfer(&funder, &target, 2 * SOL, "sigReal", T0 - 100);
    // A lookalike sends a sliver of USDC so it shows up in the target's history.
    h.rpc.usdc(&poisoner, &target, 1, "sigPoison", T0 - 50);
    let sample = h.app.sample_wallet(&target, 40, 25, None, Lane::Forensics).await.unwrap();
    let who: Vec<&str> = sample.flows.iter().map(|f| f.counterparty.as_str()).collect();
    assert_eq!(who, vec![funder.as_str()]);
}

#[tokio::test]
async fn dust_paid_into_a_tripwire_links_nobody() {
    let h = tracked().await;
    let deposit = addr(20);
    with_deposit(&h, &deposit, 5 * SOL).await;
    h.advance(120);
    h.work().await;
    assert_eq!(h.store.deposit(&deposit).await.unwrap().unwrap().status, DepositStatus::Qualified);
    let proofs = h.app.proof_count().await;

    let poisoner = addr(93);
    h.rpc.usdc(&poisoner, &deposit, 1, "sigDustIn", T0 + 9_000);
    h.app.process_signature(&deposit, "sigDustIn", true, false).await;
    settle().await;
    assert_eq!(h.store.wallet(&poisoner).await.unwrap(), None, "a sliver of USDC proves nothing");
    assert_eq!(h.app.proof_count().await, proofs);
    // A real payment in USDC still does.
    let payer = addr(94);
    h.rpc.usdc(&payer, &deposit, 250_000_000, "sigUsdcIn", T0 + 9_100);
    h.app.process_signature(&deposit, "sigUsdcIn", true, false).await;
    settle().await;
    assert_eq!(h.store.wallet(&payer).await.unwrap().unwrap().linked_by, Some(LinkedBy::Proof));
}

#[tokio::test]
async fn an_address_with_many_senders_is_not_a_personal_deposit_address() {
    let h = tracked().await;
    let processor = addr(23);
    h.label(&hot(), LabelClass::CexHot, "Binance");
    for i in 0..9u8 {
        h.rpc.transfer(&addr(100 + i), &processor, SOL, &format!("sigIn{i}"), T0 - 1_000 + i as i64);
    }
    h.rpc.transfer(WALLET, &processor, 5 * SOL, "sigPay", T0 + 40);
    h.rpc.transfer(&processor, &hot(), 14 * SOL, "sigSweep", T0 + 50);
    h.app.process_signature(WALLET, "sigPay", true, false).await;
    h.advance(120);
    h.work().await;

    let tagged = h.store.deposit(&processor).await.unwrap().unwrap();
    assert_eq!((tagged.status, tagged.senders), (DepositStatus::Rejected, 10));
    // None of the strangers who paid the same processor is touched.
    for i in 0..9u8 {
        assert_eq!(h.store.wallet(&addr(100 + i)).await.unwrap(), None);
    }
    assert!(h.tg.sent().is_empty());
    use regnerus::chain::solana::stream::AddressSource;
    assert!(!h.app.addresses().await.contains(&processor), "not a tripwire");
    assert!(h.say(ADMIN, "/entity 1").await[0].contains("1 address paid by too many wallets to be its own"));
}

#[tokio::test]
async fn an_address_that_pays_a_crowd_is_learned_as_a_hub_and_left_alone() {
    let h = tracked().await;
    let hub = addr(24);
    for i in 0..35u8 {
        h.rpc.transfer(&hub, &addr(120 + i), SOL / 10, &format!("sigOut{i}"), T0 - 500 + i as i64);
    }
    h.rpc.transfer(WALLET, &hub, 5 * SOL, "sigToHub", T0 + 40);
    h.app.process_signature(WALLET, "sigToHub", true, false).await;
    h.advance(120);
    h.work().await;
    assert_eq!(h.app.labels.get(&hub).map(|l| l.class), Some(LabelClass::Hub));
    assert_eq!(h.store.labels().await.unwrap().iter().filter(|l| l.address == hub).count(), 1, "remembered across restarts");
    assert!(h.store.wallets_in_state(WalletState::Seen).await.unwrap().is_empty());
    // The next payment to it is not even queued.
    h.rpc.transfer(WALLET, &hub, 6 * SOL, "sigToHubAgain", T0 + 400);
    h.app.process_signature(WALLET, "sigToHubAgain", true, false).await;
    assert_eq!(h.store.job_counts().await.unwrap().0, 0);
}

#[tokio::test]
async fn an_untouched_address_is_watched_until_it_moves_then_it_is_a_successor() {
    let h = tracked().await;
    let successor = addr(30);
    h.rpc.transfer(WALLET, &successor, 2 * SOL, "sigSeed", T0 + 40);
    h.app.process_signature(WALLET, "sigSeed", true, false).await;
    // Small change to an address with a history gets one cheap look, and nothing more.
    h.rpc.transfer(&addr(38), &addr(31), SOL, "sigOldChange", T0 - 3_000);
    h.rpc.transfer(WALLET, &addr(31), SOL / 100, "sigDust", T0 + 41);
    h.app.process_signature(WALLET, "sigDust", true, false).await;
    assert_eq!(h.store.job_counts().await.unwrap().0, 2);

    // Untouched, it could be a wallet not used yet, or a deposit address its
    // exchange has not swept (exchanges sweep when a trade or withdrawal needs
    // the funds). No evidence while it sits; it is only listed now and then.
    h.advance(120);
    h.work().await;
    let reads = h.rpc.fetches().len();
    for _ in 0..3 {
        h.advance(86_400);
        h.work().await;
        assert_eq!(h.store.wallet(&successor).await.unwrap(), None);
    }
    assert_eq!(h.rpc.fetches().len(), reads, "the dormant watch lists signatures and reads nothing");
    // It moves money on: a wallet, first funded by the entity.
    h.rpc.transfer(&successor, &addr(39), SOL / 2, "sigSuccessorSpends", T0 + 300_000);
    h.advance(7 * 86_400);
    h.work().await;
    let wallet = h.store.wallet(&successor).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.score), (WalletState::Candidate, 45));
    assert_eq!(kinds_of(&h.store.evidence_of_wallet(&successor).await.unwrap()), vec![(kind::DIRECT_FUNDING, 45)]);
    assert_eq!(h.store.wallet(&addr(31)).await.unwrap(), None, "the change led nowhere");
}

#[tokio::test]
async fn an_untouched_deposit_address_is_proven_when_its_exchange_finally_sweeps_it() {
    let h = tracked().await;
    h.label(&hot(), LabelClass::CexHot, "Bybit");
    let (deposit, sibling) = (addr(26), addr(27));
    // Someone paid in long ago; nothing has been swept since.
    h.rpc.transfer(&sibling, &deposit, 3 * SOL, "sigSiblingEarly", T0 - 5_000);
    h.rpc.transfer(WALLET, &deposit, 2 * SOL, "sigCashOut", T0 + 40);
    h.app.process_signature(WALLET, "sigCashOut", true, false).await;
    h.advance(120);
    h.work().await;
    assert_eq!(h.store.deposit(&deposit).await.unwrap(), None, "not provably a deposit address yet");
    assert_eq!(h.store.wallet(&deposit).await.unwrap(), None, "and never taken for a successor");

    // Weeks later a withdrawal needs the funds and the exchange sweeps it.
    h.rpc.transfer(&deposit, &hot(), 5 * SOL, "sigLateSweep", T0 + 20 * 86_400);
    for _ in 0..5 {
        h.advance(7 * 86_400);
        h.work().await;
    }
    let tagged = h.store.deposit(&deposit).await.unwrap().unwrap();
    assert_eq!((tagged.status, tagged.exchange.as_str(), tagged.entity_id), (DepositStatus::Qualified, "bybit", 1));
    assert_eq!(h.store.wallet(&sibling).await.unwrap().unwrap().linked_by, Some(LinkedBy::Proof));
    assert_eq!(h.store.wallet(&deposit).await.unwrap(), None);
}

#[tokio::test]
async fn tokens_handed_to_a_wallet_that_sells_them_is_the_strongest_funding_signal() {
    let h = tracked().await;
    let receiver = addr(32);
    // The entity buys the token...
    h.see(WALLET, &fixture("pump_buy")).await;
    // ...sends some to another wallet...
    let handoff: serde_json::Value = serde_json::from_str(&serde_json::to_string(&fixture("token_out")).unwrap().replace(OTHER, &receiver)).unwrap();
    assert_eq!(h.see(WALLET, &handoff).await, Outcome::Transfers(1));
    // ...which has not sold yet: nothing to say, look again later.
    h.rpc.push_sig(&receiver, SIG_TOKEN_OUT, false);
    h.advance(120);
    h.work().await;
    assert_eq!(h.store.wallet(&receiver).await.unwrap(), None);
    assert_eq!(h.store.job_counts().await.unwrap().0, 1, "queued to look again");

    // It sells.
    let sell = as_wallet("jup_sell", &receiver, "sigReceiverSells", T0 + 600);
    h.rpc.put(&sell);
    h.rpc.push_sig(&receiver, "sigReceiverSells", false);
    // The dormant watch looks again within the hour and sees it moved.
    h.advance(3_600);
    h.work().await;
    let wallet = h.store.wallet(&receiver).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.score), (WalletState::Candidate, 60));
    assert_eq!(kinds_of(&h.store.evidence_of_wallet(&receiver).await.unwrap()), vec![(kind::TOKEN_HANDOFF, 60)]);
}

#[tokio::test]
async fn an_exchange_withdrawal_that_matches_a_deposit_is_a_hop() {
    let h = tracked().await;
    let deposit = addr(20);
    let deposited = 5_370_000_000u64;
    with_deposit(&h, &deposit, deposited).await;
    h.advance(120);
    h.work().await;
    assert_eq!(h.store.docs("cexflow", "binance:1:", 10).await.unwrap().len(), 1);
    h.tg.clear();

    // Twenty minutes after the deposit, the exchange funds a wallet with no history.
    let fresh = addr(40);
    h.rpc.transfer(&hot(), &fresh, deposited - 5_000_000, "sigWithdrawal", T0 + 40 + 20 * 60);
    h.app.enqueue("trace_back", &fresh, None, json!({ "hops": 2 }), 0).await;
    h.work().await;
    let rows = h.store.evidence_of_wallet(&fresh).await.unwrap();
    assert_eq!(kinds_of(&rows), vec![(kind::CEX_HOP_TIGHT, 40)]);
    assert_eq!(rows[0].details["fits"], json!(1));
    assert_eq!(h.store.wallet(&fresh).await.unwrap().unwrap().state, WalletState::Candidate);
    assert!(h.tg.last_to(FRIEND).contains("exchange withdrawal matching a deposit closely <b>+40</b>"), "{}", h.tg.last_to(FRIEND));

    // A second wallet fits the same deposit: neither match means as much any more.
    let also = addr(41);
    h.rpc.transfer(&hot(), &also, deposited - 60_000_000, "sigWithdrawal2", T0 + 40 + 50 * 60);
    h.app.enqueue("trace_back", &also, None, json!({ "hops": 2 }), 0).await;
    h.work().await;
    for wallet in [&fresh, &also] {
        assert_eq!(kinds_of(&h.store.evidence_of_wallet(wallet).await.unwrap()), vec![(kind::CEX_HOP_LOOSE, 20)], "{wallet}");
        assert_eq!(h.store.wallet(wallet).await.unwrap().unwrap().state, WalletState::Seen);
    }
    // A withdrawal a day later is nobody's hop.
    let late = addr(42);
    h.rpc.transfer(&hot(), &late, deposited - 5_000_000, "sigLate", T0 + 86_400);
    h.app.enqueue("trace_back", &late, None, json!({ "hops": 2 }), 0).await;
    h.work().await;
    assert_eq!(h.store.wallet(&late).await.unwrap(), None);
    assert!(h.store.doc("cexfund", &format!("binance:{late}")).await.unwrap().is_some(), "but it is remembered as exchange-funded");
}

#[tokio::test]
async fn the_walk_follows_the_largest_flows_to_an_exchange_and_tags_what_it_finds() {
    let h = tracked().await;
    h.label(&hot(), LabelClass::CexHot, "Binance");
    let (relay, far_deposit, other_sender, funder, near_deposit, co_sender) = (addr(60), addr(61), addr(62), addr(63), addr(64), addr(65));
    // In: the exchange funded a wallet that funded the target.
    h.rpc.transfer(&hot(), &funder, 20 * SOL, "sigW1", T0 - 9_000);
    h.rpc.transfer(&funder, WALLET, 20 * SOL, "sigW2", T0 - 8_000);
    // Out, two hops: target -> relay -> a deposit address someone else also uses.
    h.rpc.transfer(WALLET, &relay, 10 * SOL, "sigW3", T0 - 7_000);
    h.rpc.transfer(&relay, &far_deposit, 10 * SOL, "sigW4", T0 - 6_000);
    h.rpc.transfer(&other_sender, &far_deposit, 4 * SOL, "sigW5", T0 - 5_500);
    h.rpc.transfer(&far_deposit, &hot(), 14 * SOL, "sigW6", T0 - 5_000);
    // Out, one hop: the target's own deposit address, shared with one more wallet.
    h.rpc.transfer(&co_sender, &near_deposit, 6 * SOL, "sigW7", T0 - 4_000);
    h.rpc.transfer(WALLET, &near_deposit, 8 * SOL, "sigW8", T0 - 3_000);
    h.rpc.transfer(&near_deposit, &hot(), 14 * SOL, "sigW9", T0 - 2_000);
    // Noise under the volume filter.
    h.rpc.transfer(WALLET, &addr(66), SOL, "sigW10", T0 - 1_000);

    let reply = h.say(FRIEND, &format!("/trail {WALLET} 30 5")).await;
    assert!(reply[0].contains("Walking the trail") && reply[0].contains("30 days"), "{}", reply[0]);
    h.work().await;

    let card = h.tg.last_to(FRIEND);
    for part in [
        "🧭 <b>Trail</b> of",
        "<b>🏦 Binance</b>",
        &format!("{}</a> · direct · 2 payers · 14 SOL", regnerus::util::short(&near_deposit)),
        &format!("{}</a> · 2 hops · 2 payers · 14 SOL", regnerus::util::short(&far_deposit)),
        "💸 From Binance:",
        "got 20 SOL",
        "<blockquote expandable>Flows followed",
        "✅ Saved to E#1: 2 deposit addresses.",
    ] {
        assert!(card.contains(part), "missing {part:?} in:\n{card}");
    }
    // The nearest deposit address first, under its exchange.
    assert!(card.find(&regnerus::util::short(&near_deposit)) < card.find(&regnerus::util::short(&far_deposit)), "{card}");
    assert!(h.tg.last_buttons(FRIEND).contains(&(format!("📥 {}", regnerus::util::short(&near_deposit)), format!("dp:{near_deposit}:v:e1"))));
    assert!(!card.contains(&regnerus::util::short(&addr(66))), "flows under the filter are not followed:\n{card}");

    // The address the target paid into itself: a tripwire, and its co-sender is linked by proof.
    assert_eq!(h.store.deposit(&near_deposit).await.unwrap().unwrap().status, DepositStatus::Qualified);
    assert_eq!(h.store.wallet(&co_sender).await.unwrap().unwrap().linked_by, Some(LinkedBy::Proof));
    // The address two hops out is a lead: its senders get evidence, not a link.
    assert_eq!(h.store.deposit(&far_deposit).await.unwrap().unwrap().status, DepositStatus::Pending);
    let stranger = h.store.wallet(&other_sender).await.unwrap().unwrap();
    assert_eq!((stranger.state, stranger.score), (WalletState::Seen, 35));
    // The relay's very first funds came from the target, and it paid into that
    // address: two funding signals, a link by score (cards only until calibrated).
    let relayed = h.store.wallet(&relay).await.unwrap().unwrap();
    assert_eq!((relayed.state, relayed.score, relayed.linked_by), (WalletState::Linked, 80, Some(LinkedBy::Score)));
    let kinds: Vec<String> = h.store.evidence_of_wallet(&relay).await.unwrap().into_iter().filter(|e| !e.voided).map(|e| e.kind).collect();
    assert!(kinds.iter().any(|k| k == kind::DIRECT_FUNDING) && kinds.iter().any(|k| k == kind::SHARED_SINK), "{kinds:?}");
    use regnerus::chain::solana::stream::AddressSource;
    let watched = h.app.addresses().await;
    assert!(watched.contains(&near_deposit) && !watched.contains(&far_deposit));

    // The same walk on a wallet no entity owns reports, and tags nothing.
    h.tg.clear();
    h.say(FRIEND, &format!("/trail {other_sender}")).await;
    h.work().await;
    assert!(h.tg.last_to(FRIEND).contains("Not tracked, so nothing was saved"), "{}", h.tg.last_to(FRIEND));
    assert!(h.say(FRIEND, &format!("/trail {}", hot())).await[0].contains("labelled as a service"));
    assert!(h.say(FRIEND, "/trail nope").await[0].contains("Usage"));
}

/// The admin's own case: a wallet that cashes out a few dollars of USDC at a
/// time into its own exchange deposit address, beside much bigger SOL flows.
fn small_dollar_trail(h: &Harness, sweeps_to: &str) -> (String, String) {
    let (deposit, sibling) = (addr(81), addr(83));
    h.rpc.transfer(&addr(80), WALLET, 50 * SOL, "sigBigIn", T0 - 9_000);
    h.rpc.usdc(WALLET, &deposit, 1_500_000, "sigUsdc1", T0 - 8_000);
    h.rpc.usdc(WALLET, &addr(82), 3_200_000, "sigUsdc2", T0 - 7_500);
    h.rpc.usdc(&sibling, &deposit, 2_000_000, "sigSiblingUsdc", T0 - 7_000);
    h.rpc.usdc(&deposit, sweeps_to, 3_500_000, "sigUsdcSweep", T0 - 6_900);
    (deposit, sibling)
}

#[tokio::test]
async fn a_walk_follows_small_dollar_flows_to_a_deposit_address() {
    let h = harness();
    h.say(ADMIN, &format!("/track {WALLET} me")).await;
    h.advance(30);
    h.work().await;
    h.label(&hot(), LabelClass::CexHot, "Bybit");
    let (deposit, sibling) = small_dollar_trail(&h, &hot());
    h.tg.clear();

    let reply = h.say(ADMIN, &format!("/trail {WALLET}")).await;
    assert!(reply[0].contains("volume-weighted"), "{}", reply[0]);
    h.work().await;
    let card = h.tg.last_to(ADMIN);
    for part in ["volume-weighted", "<b>🏦 Bybit</b>", "· direct · 2 payers · $3.50", "Saved to E#1: 1 deposit address."] {
        assert!(card.contains(part), "missing {part:?} in:\n{card}");
    }
    // The few dollars each paid are on the deposit address's book.
    let book = h.app.payer_book(&deposit).await.unwrap();
    let paid: Vec<(String, u64)> = book.by_volume(None).iter().map(|p| (p.wallet.clone(), p.usd_raw)).collect();
    assert_eq!(paid, vec![(sibling.clone(), 2_000_000), (WALLET.to_string(), 1_500_000)]);
    assert_eq!(h.store.deposit(&deposit).await.unwrap().unwrap().status, DepositStatus::Qualified);
    assert_eq!(h.store.wallet(&sibling).await.unwrap().unwrap().linked_by, Some(LinkedBy::Proof));
}

/// The id the fake Telegram gave the message whose text holds `marker`.
fn message_id_of(h: &Harness, marker: &str) -> i64 {
    let sends: Vec<serde_json::Value> = h.tg.calls.lock().iter().filter(|(m, _)| m == "sendMessage" || m == "sendPhoto").map(|(_, p)| p.clone()).collect();
    let at = sends.iter().position(|p| p["text"].as_str().is_some_and(|t| t.contains(marker))).expect("the message was sent");
    at as i64 + 1
}

#[tokio::test]
async fn tracking_a_wallet_scans_it_and_the_scan_lands_on_the_same_card() {
    let h = harness_with(&[("SCAN_ON_TRACK", "on")]);
    h.label(&hot(), LabelClass::CexHot, "Bybit");
    let (deposit, sibling) = small_dollar_trail(&h, &hot());
    let reply = h.say(ADMIN, WALLET).await;
    assert!(reply[0].contains("Scanning its trail") && !reply[0].contains("Cash-outs: not scanned"), "the tracking reply says a scan is coming: {reply:?}");
    let card_id = message_id_of(&h, "Tracking started");
    // A friend follows the same trader.
    h.store.upsert_account(FRIEND, "friend", false, T0).await.unwrap();
    h.store.set_follow(FRIEND, 1, FollowMode::Cards).await.unwrap();

    // The scan waits a minute, after the trace-back.
    h.advance(30);
    h.work().await;
    assert!(!h.inbox(ADMIN).contains("Scan of") && h.tg.edits().is_empty());
    h.advance(40);
    h.work().await;
    // One wallet, one message: the card the paste got now shows what the scan found.
    let (chat, id, card) = h.tg.edits().pop().expect("the card is redrawn");
    assert_eq!((chat, id), (ADMIN, card_id));
    // To check: the wallet that funded it (a possible parent), and the address it
    // funded with 3.20 USDC that has not moved money yet.
    for part in ["✅ <b>Trail scanned.</b>", "<b>🏦 Cash-outs</b>", "<b>Bybit</b>", "👁 watched · 2 payers · $3.50", "🟡 To check: <b>1</b> · ⏳ funded, not used: 1"] {
        assert!(card.contains(part), "missing {part:?} in:\n{card}");
    }
    assert!(!card.contains("Scanning its trail"), "{card}");
    // What the scan turned up is listed on the card, not sent as alerts of their own.
    assert!(card.contains(&format!("• 🔗 <a href=\"https://solscan.io/account/{sibling}\">{}</a> linked: it paid into its deposit address", regnerus::util::short(&sibling))), "{card}");
    let sent = h.tg.sent_to(ADMIN);
    assert!(sent.iter().all(|t| !t.contains("Scan of") && !t.contains("Trail of") && !t.contains("New wallet linked")), "no second card about the same wallet: {sent:?}");
    // A follower who did not paste it still gets the alert as it happens.
    assert!(h.tg.sent_to(FRIEND).iter().any(|t| t.contains("New wallet linked")), "{:?}", h.tg.sent_to(FRIEND));
    assert_eq!(h.store.deposit(&deposit).await.unwrap().unwrap().status, DepositStatus::Qualified);
    assert_eq!(h.store.wallet(&sibling).await.unwrap().unwrap().linked_by, Some(LinkedBy::Proof));
    // Off by default in the other tests, and off when turned off.
    let h = harness();
    h.say(ADMIN, WALLET).await;
    h.advance(120);
    h.work().await;
    assert!(!h.inbox(ADMIN).contains("Scan of"));
}

#[tokio::test]
async fn a_pasted_list_is_one_audit_card_that_fills_in_as_scans_land() {
    let h = harness_with(&[("SCAN_ON_TRACK", "on")]);
    h.label(&hot(), LabelClass::CexHot, "Bybit");
    let (_, sibling) = small_dollar_trail(&h, &hot());
    h.say(ADMIN, &format!("/track {OTHER} known")).await;
    // Its scan has landed (it found nothing) before the list is pasted.
    h.advance(70);
    h.work().await;
    let pasted = format!("1. {WALLET}\n2. {OTHER}\n3. {}\n{WALLET}", hot());
    let reply = h.say(ADMIN, &pasted).await;
    assert_eq!(reply.len(), 1, "one card for the list: {reply:?}");
    for part in ["📋 <b>Audit · 3 wallets</b>", "1. 🆕", "→ <b>E#2 FwyS…Mcb4</b> · ⏳ scanning", "2. 👤", "→ <b>E#1 known</b> · no cash-out found", "3. 🏦", "Bybit hot wallet · skipped"]
    {
        assert!(reply[0].contains(part), "missing {part:?} in:\n{}", reply[0]);
    }
    let buttons = h.tg.last_buttons(ADMIN);
    assert!(buttons.iter().any(|(t, d)| t == "1 · E#2" && d.starts_with("ev:2:b")), "{buttons:?}");
    let audit_id = message_id_of(&h, "Audit");
    h.advance(70);
    h.work().await;
    let (_, id, card) = h.tg.edits().into_iter().rfind(|(_, _, t)| t.contains("Audit")).expect("the audit is redrawn");
    assert_eq!(id, audit_id);
    assert!(card.contains("→ <b>E#2 FwyS…Mcb4</b> · 🏦 Bybit 👁") && !card.contains("scanning"), "{card}");
    // What the scans turned up is listed on the audit under its trader, not sent one by one.
    assert!(card.contains("<b>Found</b> (1)") && card.contains(&format!("• E#2: 🔗 <a href=\"https://solscan.io/account/{sibling}\">")), "{card}");
    assert!(h.tg.sent_to(ADMIN).iter().all(|t| !t.contains("New wallet linked")), "{:?}", h.tg.sent_to(ADMIN));
    // A trader opened from the audit comes back to it.
    let open = buttons.iter().find(|(t, _)| t == "1 · E#2").unwrap().1.clone();
    h.press(ADMIN, &open, audit_id).await;
    let page = h.tg.edits().pop().unwrap().2;
    assert!(page.contains("<b>E#2 FwyS…Mcb4</b>"), "{page}");
    let back = h.tg.of("editMessageText").pop().unwrap()["reply_markup"].to_string();
    assert!(back.contains("« Audit") && back.contains(&open["ev:2:".len()..].replace('b', "bt:")), "{back}");
    // A question that names two wallets is a question, not a list.
    assert!(regnerus::bot::investigate::wallet_list(&format!("is {WALLET} the same as {sibling}?")).is_none());
}

#[tokio::test]
async fn a_deposit_address_swept_to_an_unnamed_service_is_a_lead_until_the_service_is_named() {
    let h = harness();
    h.say(ADMIN, &format!("/track {WALLET} me")).await;
    h.advance(30);
    h.work().await;
    // No labels at all: the sweep target is only known to be busy and broad.
    let svc = addr(84);
    busy(&h, &svc, 25);
    let (deposit, sibling) = small_dollar_trail(&h, &svc);
    h.tg.clear();

    h.say(ADMIN, &format!("/trail {WALLET}")).await;
    h.work().await;
    let held = h.store.deposit(&deposit).await.unwrap().unwrap();
    assert_eq!((held.status, held.exchange.as_str(), held.entity_id), (DepositStatus::Pending, "unnamed", 1));
    let wallet = h.store.wallet(&sibling).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.score), (WalletState::Seen, 35), "a lead, not a link");
    assert_eq!(kinds_of(&h.store.evidence_of_wallet(&sibling).await.unwrap()), vec![(kind::SHARED_SINK, 35)]);
    let inbox = h.inbox(ADMIN);
    assert!(inbox.contains("Which exchange is this deposit address at?") && inbox.contains(&regnerus::util::short(&deposit)), "{inbox}");
    assert!(!inbox.contains("cex_hot NAME"), "no command to copy: the buttons do it");
    assert!(h.tg.buttons_of(ADMIN, "Which exchange").contains(&("📥 Payers".to_string(), format!("dp:{deposit}:v"))));
    // Asked once per service, however often it is reached.
    h.say(ADMIN, &format!("/trail {WALLET}")).await;
    h.work().await;
    assert_eq!(h.inbox(ADMIN).matches("Which exchange is this deposit address at?").count(), 1);

    // The admin checks it and names it: the deposit the entity paid into itself becomes proof.
    let reply = h.say(ADMIN, &format!("/label {svc} cex_hot Bybit")).await.join("\n---\n");
    assert!(reply.contains("New wallet linked") && reply.contains("1 deposit address is now watched"), "{reply}");
    let named = h.store.deposit(&deposit).await.unwrap().unwrap();
    assert_eq!((named.status, named.exchange.as_str()), (DepositStatus::Qualified, "bybit"));
    let wallet = h.store.wallet(&sibling).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.linked_by), (WalletState::Linked, Some(LinkedBy::Proof)));
    use regnerus::chain::solana::stream::AddressSource;
    assert!(h.app.addresses().await.contains(&deposit), "now a tripwire");
}

/// E#1 tracked, its trail walked, and the deposit address it cashes out to
/// held because the service it sweeps to has no name.
async fn held_deposit() -> (Harness, String, String, String) {
    let h = harness();
    h.store.upsert_account(FRIEND, "friend", false, T0).await.unwrap();
    h.say(ADMIN, &format!("/track {WALLET} me")).await;
    h.advance(30);
    h.work().await;
    let svc = addr(84);
    busy(&h, &svc, 25);
    let (deposit, sibling) = small_dollar_trail(&h, &svc);
    h.say(ADMIN, &format!("/trail {WALLET}")).await;
    h.work().await;
    assert_eq!(h.store.deposit(&deposit).await.unwrap().unwrap().status, DepositStatus::Pending);
    (h, svc, deposit, sibling)
}

#[tokio::test]
async fn a_held_deposit_address_takes_the_name_once_the_label_book_knows_its_exchange() {
    let (h, svc, deposit, sibling) = held_deposit().await;
    assert!(h.store.doc("labelask", &svc).await.unwrap().is_some(), "the admins were asked");
    // Nothing is known about the service yet: starting up settles nothing.
    assert_eq!(h.app.name_held().await.unwrap(), 0);
    assert_eq!(h.store.deposit(&deposit).await.unwrap().unwrap().status, DepositStatus::Pending);

    // An upgrade brings a longer built-in list, and the service is on it.
    h.app.labels.set(Label { address: svc.clone(), class: LabelClass::CexHot, name: "Kraken 3".into(), source: "seed".into() });
    assert_eq!(h.app.name_held().await.unwrap(), 1);
    let named = h.store.deposit(&deposit).await.unwrap().unwrap();
    assert_eq!((named.status, named.exchange.as_str()), (DepositStatus::Qualified, "kraken"));
    let wallet = h.store.wallet(&sibling).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.linked_by), (WalletState::Linked, Some(LinkedBy::Proof)), "its other payer is proven, as when an admin names it");
    assert_eq!(h.store.doc("pendingdep", &deposit).await.unwrap(), None);
    assert_eq!(h.store.doc("labelask", &svc).await.unwrap(), None, "nobody is left waiting on the question");
    use regnerus::chain::solana::stream::AddressSource;
    assert!(h.app.addresses().await.contains(&deposit), "a tripwire now");
    // And a second start has nothing left to do.
    assert_eq!(h.app.name_held().await.unwrap(), 0);
}

#[tokio::test]
async fn the_exchange_is_picked_with_a_button_and_the_deposit_becomes_the_tripwire() {
    let (h, svc, deposit, sibling) = held_deposit().await;
    // The question is about the deposit address: which exchange is it at?
    let ask = h.inbox(ADMIN);
    assert!(ask.contains("Which exchange is this deposit address at?") && ask.contains(&deposit), "{ask}");
    let buttons = h.tg.buttons_of(ADMIN, "Which exchange");
    for wanted in [("Binance", format!("lx:{svc}:0")), ("Bybit", format!("lx:{svc}:1")), ("✏️ Other…", format!("lo:{svc}")), ("🚫 Not an exchange", format!("ln:{svc}"))] {
        assert!(buttons.contains(&(wanted.0.to_string(), wanted.1.clone())), "missing {wanted:?} in {buttons:?}");
    }

    // Labels are shared by everyone: only an admin can name an exchange.
    h.press(FRIEND, &format!("lx:{svc}:1"), 500).await;
    assert!(h.tg.toasts().last().unwrap().contains("Only an admin"));
    assert_eq!(h.store.deposit(&deposit).await.unwrap().unwrap().status, DepositStatus::Pending);

    h.press(ADMIN, &format!("lx:{svc}:1"), 500).await;
    // The hot wallet is the exchange's; the deposit address is the trader's, and now a tripwire.
    assert_eq!(h.app.labels.get(&svc).map(|l| (l.class, l.name)), Some((LabelClass::CexHot, "bybit".to_string())));
    let named = h.store.deposit(&deposit).await.unwrap().unwrap();
    assert_eq!((named.status, named.exchange.as_str(), named.entity_id), (DepositStatus::Qualified, "bybit", 1));
    assert_eq!(h.store.wallet(&sibling).await.unwrap().unwrap().linked_by, Some(LinkedBy::Proof));
    assert_eq!(h.store.wallet(&svc).await.unwrap(), None, "the hot wallet is nobody's wallet");
    // The question is answered in place, so it cannot be pressed twice.
    let edited = h.tg.edits().last().map(|(_, id, text)| (*id, text.clone())).unwrap();
    assert_eq!(edited.0, 500);
    assert!(edited.1.contains("✅ <b>Bybit</b>") && edited.1.contains("1 deposit address is now watched"), "{}", edited.1);
    assert!(h.tg.of("editMessageText").pop().unwrap()["reply_markup"].to_string().contains(&format!("dp:{deposit}:v")), "and it opens the deposit address");
}

#[tokio::test]
async fn an_exchange_not_in_the_list_is_typed_and_a_non_exchange_is_set_aside() {
    let (h, svc, deposit, _) = held_deposit().await;
    h.press(ADMIN, &format!("lo:{svc}"), 500).await;
    assert!(h.tg.edits().last().unwrap().2.contains("Name the exchange"));
    h.say(ADMIN, "Bitvavo").await;
    assert_eq!(h.store.deposit(&deposit).await.unwrap().unwrap().exchange, "bitvavo");

    // Another case: the admin says the service is not an exchange.
    let (h, svc, deposit, sibling) = held_deposit().await;
    h.press(ADMIN, &format!("ln:{svc}"), 500).await;
    assert_eq!(h.app.labels.get(&svc).map(|l| l.class), Some(LabelClass::Hub));
    assert_eq!(h.store.deposit(&deposit).await.unwrap().unwrap().status, DepositStatus::Rejected, "not a tripwire");
    let wallet = h.store.wallet(&sibling).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.score), (WalletState::Seen, 35), "the lead it gave stays a lead");
    assert!(h.tg.edits().last().unwrap().2.contains("not an exchange"));
}

#[tokio::test]
async fn a_deposit_address_is_never_labelled_as_an_exchange_hot_wallet() {
    let (h, _, deposit, _) = held_deposit().await;
    let reply = h.say(ADMIN, &format!("/label {deposit} cex_hot Bybit")).await;
    assert!(reply[0].contains("is a deposit address"), "{}", reply[0]);
    assert_eq!(h.app.labels.get(&deposit), None);
}

#[tokio::test]
async fn naming_a_service_promotes_each_pending_deposit_for_its_own_entity() {
    let h = harness();
    let (other, other_deposit, other_sibling) = (addr(95), addr(96), addr(97));
    h.say(ADMIN, &format!("/track {WALLET} one")).await;
    h.say(ADMIN, &format!("/track {other} two")).await;
    h.advance(30);
    h.work().await;
    let svc = addr(84);
    busy(&h, &svc, 25);
    let (deposit, sibling) = small_dollar_trail(&h, &svc);
    h.rpc.usdc(&other, &other_deposit, 5_000_000, "sigOtherIn", T0 - 6_000);
    h.rpc.usdc(&other_sibling, &other_deposit, 1_000_000, "sigOtherSibling", T0 - 5_900);
    h.rpc.usdc(&other_deposit, &svc, 6_000_000, "sigOtherSweep", T0 - 5_800);
    h.say(ADMIN, &format!("/trail {WALLET}")).await;
    h.say(ADMIN, &format!("/trail {other}")).await;
    h.work().await;
    assert_eq!(h.store.deposit(&other_deposit).await.unwrap().unwrap().status, DepositStatus::Pending);

    h.say(ADMIN, &format!("/label {svc} cex_hot Bybit")).await;
    for (address, entity, linked) in [(&deposit, 1, &sibling), (&other_deposit, 2, &other_sibling)] {
        let tagged = h.store.deposit(address).await.unwrap().unwrap();
        assert_eq!((tagged.status, tagged.entity_id), (DepositStatus::Qualified, entity));
        let wallet = h.store.wallet(linked).await.unwrap().unwrap();
        assert_eq!((wallet.entity_id, wallet.linked_by), (Some(entity), Some(LinkedBy::Proof)), "{linked}");
    }
}

#[tokio::test]
async fn a_scan_proposes_the_wallets_the_target_funded_first_once_they_move() {
    let h = harness();
    h.say(ADMIN, &format!("/track {WALLET} me")).await;
    h.advance(30);
    h.work().await;
    let (fresh, mover, used) = (addr(85), addr(86), addr(87));
    // The live case: 0.25 SOL to an address that has done nothing since.
    h.rpc.transfer(WALLET, &fresh, SOL / 4, "sigSeedFresh", T0 - 8_000);
    // First funded by the target, then it moved money on: a wallet.
    h.rpc.transfer(WALLET, &mover, SOL / 2, "sigSeedMover", T0 - 7_000);
    h.rpc.transfer(&mover, &addr(89), SOL / 4, "sigMoverSpends", T0 - 6_000);
    // An address that already had money from someone else is not a successor.
    h.rpc.transfer(&addr(88), &used, SOL, "sigUsedBefore", T0 - 9_500);
    h.rpc.transfer(WALLET, &used, SOL / 4, "sigToUsed", T0 - 7_900);
    h.tg.clear();

    h.say(ADMIN, &format!("/trail {WALLET}")).await;
    h.work().await;
    let wallet = h.store.wallet(&mover).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.score, wallet.entity_id), (WalletState::Candidate, 45, Some(1)));
    let rows = h.store.evidence_of_wallet(&mover).await.unwrap();
    assert_eq!((kinds_of(&rows), rows[0].signatures.clone()), (vec![(kind::DIRECT_FUNDING, 45)], vec!["sigSeedMover".to_string()]));
    assert!(h.store.wallet(&used).await.unwrap().is_none_or(|w| w.score == 0));
    // The untouched one is a wallet or an unswept deposit address: watched, not proposed.
    assert_eq!(h.store.wallet(&fresh).await.unwrap(), None);
    let card = h.inbox(ADMIN);
    for part in
        [&format!("🆕 It funded <a href=\"https://solscan.io/account/{mover}\">{}</a> first · 0.5 SOL", regnerus::util::short(&mover)), &regnerus::util::short(&fresh), "not used yet, watching"]
    {
        assert!(card.contains(part), "missing {part:?} in:\n{card}");
    }
    // Both wait on the trader's to-check list: the possible wallet, and the one not used yet.
    h.press(ADMIN, "tc:1", 60).await;
    let list = h.tg.edits().pop().unwrap().2;
    for part in ["To check · E#1 me", &format!("{}</a> · <b>45</b> · first funds came from it", regnerus::util::short(&mover)), "⏳ Funded by it, not used yet</b> (1)", &regnerus::util::short(&fresh)]
    {
        assert!(list.contains(part), "missing {part:?} in:\n{list}");
    }
    // When it finally moves money on, it is proposed.
    h.rpc.transfer(&fresh, &addr(90), SOL / 8, "sigFreshSpends", T0 + 1_000);
    h.advance(3_600);
    h.work().await;
    assert_eq!(h.store.wallet(&fresh).await.unwrap().unwrap().state, WalletState::Candidate);
}

#[tokio::test]
async fn a_walk_stops_at_its_credit_cap_and_says_so() {
    let h = harness_with(&[("WALK_CREDITS", "5"), ("WALK_HOPS", "8")]);
    h.say(ADMIN, &format!("/track {WALLET} whale")).await;
    // A chain of plain wallets, each passing 10 SOL on.
    let mut from = WALLET.to_string();
    for i in 0..10u8 {
        let to = addr(70 + i);
        h.rpc.transfer(&from, &to, 10 * SOL, &format!("sigChain{i}"), T0 - 900 + i as i64);
        from = to;
    }
    let report = h.app.walk(WALLET, h.app.settings.walk_spec(30, 5 * SOL)).await.unwrap();
    assert!(report.cut_short.as_deref().is_some_and(|why| why.contains("credit cap of 5")), "{report:?}");
    assert!(report.visited < 10 && report.credits >= 5, "{report:?}");
    assert!(report.deposits.is_empty());
    // Sampling one wallet costs one listing plus one call per transaction read.
    let sample = h.app.sample_wallet(&addr(70), 40, 25, None, Lane::Forensics).await.unwrap();
    assert_eq!((sample.signatures, sample.credits, sample.flows.len(), sample.complete), (2, 3, 2, true));
}
