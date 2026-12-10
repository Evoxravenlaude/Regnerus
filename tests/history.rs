//! A wallet's whole history, not a sample of it: the exchanges it used are
//! known by name, the wallets it traded money with both ways are found
//! however long ago, one-time payment addresses are told from deposit
//! addresses, and the family grows a generation at a time.

mod common;

use common::*;
use regnerus::chain::solana::labels::LabelBook;
use regnerus::chain::solana::rpc::SignatureInfo;
use regnerus::identity::score::kind;
use regnerus::model::*;
use regnerus::pipeline::Outcome;
use regnerus::store::Store;

const BYBIT: &str = "AC5RDfQFmDS1deWZos921JfqscXdByf8BKHs5ACWjtW2";
const GATE: &str = "u6PJ8DtQuPFnfmwHbGFULQ4u4EgjDiyYKjVEsynXq2w";
const BITGET: &str = "A77HErqtfN1hLLpvZ9pCtu66FEtM8BveoaKbbMoZ4RiR";
const DAY: i64 = 86_400;

/// The bot as it runs: tracking a wallet scans it, then reads its history.
fn deep() -> Harness {
    harness_with(&[("SCAN_ON_TRACK", "on")])
}

/// Runs the queue through the scan, the reading, what the reading queued,
/// and the redraw of the card at the end.
async fn run(h: &Harness) {
    for _ in 0..8 {
        h.advance(60);
        h.work().await;
    }
}

fn kinds_of(rows: &[Evidence]) -> Vec<(&str, i32)> {
    let mut out: Vec<(&str, i32)> = rows.iter().filter(|e| !e.voided).map(|e| (e.kind.as_str(), e.points)).collect();
    out.sort();
    out
}

fn message_id_of(h: &Harness, marker: &str) -> i64 {
    let sends: Vec<serde_json::Value> = h.tg.calls.lock().iter().filter(|(m, _)| m == "sendMessage" || m == "sendPhoto").map(|(_, p)| p.clone()).collect();
    let at = sends.iter().position(|p| p["text"].as_str().is_some_and(|t| t.contains(marker))).expect("the message was sent");
    at as i64 + 1
}

/// What a message became after its last edit.
fn card_now(h: &Harness, id: i64) -> String {
    h.tg.edits().into_iter().filter(|(_, m, _)| *m == id).map(|(_, _, text)| text).next_back().unwrap_or_default()
}

/// The buttons under a message after its last edit: `(text, data)`.
fn buttons_now(h: &Harness, id: i64) -> Vec<(String, String)> {
    let calls = h.tg.calls.lock();
    let Some((_, last)) = calls.iter().rev().find(|(method, sent)| method == "editMessageText" && sent["message_id"].as_i64() == Some(id)) else { return Vec::new() };
    last["reply_markup"]["inline_keyboard"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|row| row.as_array().cloned().unwrap_or_default())
        .map(|b| (b["text"].as_str().unwrap_or("").to_string(), b["callback_data"].as_str().or(b["url"].as_str()).unwrap_or("").to_string()))
        .collect()
}

/// Gives `address` a history of a thousand transactions spread over two
/// months, the latest of them payments to `recipients` different wallets:
/// a service too slow to fill a page in two days.
fn slow_service(h: &Harness, address: &str, recipients: u8) {
    {
        let mut sigs = h.rpc.sigs.lock();
        let list = sigs.entry(address.to_string()).or_default();
        for i in 0..1_000i64 {
            list.insert(0, SignatureInfo { signature: format!("sigSlow{address}{i}"), slot: 0, failed: false, block_time: Some(T0 - 60 * DAY + i * 5_000) });
        }
    }
    for i in 0..recipients {
        h.rpc.transfer(address, &addr(150 + i), SOL, &format!("sigPaid{address}{i}"), T0 - 3_000 + i as i64);
    }
}

#[tokio::test]
async fn the_big_exchanges_are_known_from_the_start_and_a_learned_label_never_hides_one() {
    let book = LabelBook::seeded();
    let bybit = book.get(BYBIT).expect("Bybit's withdrawal wallet is seeded");
    assert_eq!((bybit.class, bybit.name.as_str(), bybit.source.as_str()), (LabelClass::CexHot, "Bybit 2", "seed"));
    assert!(book.len() > 100, "the seed carries the public exchange list: {}", book.len());

    let h = harness();
    // The exchange is the first word of the label, and matches the names an admin picks from.
    assert_eq!(h.app.exchange_of(BYBIT).as_deref(), Some("bybit"));
    assert_eq!(h.app.exchange_of(GATE).as_deref(), Some("gate"));
    assert_eq!(h.app.exchange_of(BITGET).as_deref(), Some("bitget"));
    assert_eq!(regnerus::bot::case::exchange_title("gate"), "Gate");

    // Before the seed knew it, the bot had learned Bybit's wallet as a
    // nameless hub and saved that. The saved guess must not hide the name.
    h.store.put_label(&Label { address: BYBIT.into(), class: LabelClass::Hub, name: "learned hub (23+ counterparties)".into(), source: "learned".into() }).await.unwrap();
    h.app.load_labels().await;
    assert_eq!(h.app.exchange_of(BYBIT).as_deref(), Some("bybit"), "a learned label does not replace a seeded one");
    h.app.learn_hub(BYBIT, 40).await;
    assert_eq!(h.app.exchange_of(BYBIT).as_deref(), Some("bybit"), "nor does learning it again");

    // An admin's word still wins over the seed.
    h.store.put_label(&Label { address: GATE.into(), class: LabelClass::Hub, name: "not an exchange (admin)".into(), source: "admin".into() }).await.unwrap();
    h.app.load_labels().await;
    assert_eq!(h.app.exchange_of(GATE), None);
}

#[tokio::test]
async fn a_wallet_funded_months_ago_that_pays_back_is_linked_from_the_whole_history() {
    let h = deep();
    let child = addr(20);
    // Four months ago: far outside the month the scan looks at.
    h.rpc.transfer(BYBIT, WALLET, 5 * SOL, "sigWithdrawal", T0 - 130 * DAY);
    h.rpc.transfer(WALLET, &child, 2 * SOL, "sigFund", T0 - 120 * DAY);
    h.rpc.transfer(&child, WALLET, SOL / 2, "sigBack", T0 - 110 * DAY);
    h.rpc.transfer(WALLET, &child, SOL, "sigAgain", T0 - 100 * DAY);
    // A poisoner's dust from a lookalike is nobody.
    let lookalike = addr(21);
    h.rpc.transfer(&lookalike, WALLET, 10_000, "sigDust", T0 - 99 * DAY);

    let reply = h.say(ADMIN, WALLET).await;
    assert!(reply[0].contains("Tracking started"), "{reply:?}");
    let card_id = message_id_of(&h, "Tracking started");
    run(&h).await;

    // First funds from the trader, and money both ways: linked on the two together.
    let wallet = h.store.wallet(&child).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.linked_by, wallet.score, wallet.entity_id), (WalletState::Linked, Some(LinkedBy::Score), 85, Some(1)));
    let rows = h.store.evidence_of_wallet(&child).await.unwrap();
    assert_eq!(kinds_of(&rows), vec![(kind::DIRECT_FUNDING, 45), (kind::TWO_WAY, 40)]);
    let two_way = rows.iter().find(|e| e.kind == kind::TWO_WAY).unwrap();
    assert_eq!((two_way.details["sent"]["lamports"].as_u64(), two_way.details["sent"]["txs"].as_u64(), two_way.details["got"]["lamports"].as_u64()), (Some(3 * SOL), Some(2), Some(SOL / 2)));
    assert_eq!(h.store.wallet(&lookalike).await.unwrap(), None, "dust is not money both ways, or money at all");

    // The ledger holds the whole history, and says it reached the beginning.
    let ledger = h.app.ledger(WALLET).await.unwrap();
    assert_eq!((ledger.read, ledger.done, ledger.whole, ledger.settled), (5, true, true, true));
    assert_eq!(ledger.oldest_at, Some(T0 - 130 * DAY));

    // One wallet, one message: what the reading found lands on the card the paste got.
    let card = card_now(&h, card_id);
    for part in ["✅ <b>History read.</b> Found:", "linked: by score (85)", "🔗 2 wallets", "Funded by <b>Bybit</b> (a withdrawal)"] {
        assert!(card.contains(part), "missing {part:?} in:\n{card}");
    }
    assert!(!card.contains("Reading its whole history"), "{card}");
    let sent = h.tg.sent_to(ADMIN);
    assert!(sent.iter().all(|t| !t.contains("New wallet linked") && !t.contains("Possible new wallet")), "held for the card, not sent one by one: {sent:?}");

    // The Money page sorts everyone it dealt with into what each is.
    h.press(ADMIN, "mt:1", card_id).await;
    let page = card_now(&h, card_id);
    for part in ["🧾 <b>Money in &amp; out · E#1", "<b>🏦 Exchanges</b> (1)", "🏦 <b>Bybit</b>", "in 1× 5 SOL", "all of it", "<b>🔗 Its own wallets</b> (1)", "out 2× 3 SOL · in 1× 0.5 SOL"]
    {
        assert!(page.contains(part), "missing {part:?} in:\n{page}");
    }
    // The child is one of its own now: its side of the ledger was read too.
    assert!(h.app.ledger(&child).await.is_some_and(|l| l.settled), "a wallet linked on the reading is read in turn");
    assert!(page.contains("8 transactions of its 2 wallets, going back 130d"), "{page}");
    // And the wallet's own card says how much went each way.
    h.press(ADMIN, &format!("wc:{child}:f1"), card_id).await;
    let wallet_card = card_now(&h, card_id);
    assert!(wallet_card.contains("money went both ways between it and the trader's wallets (got 3 SOL in 2, sent back 0.5 SOL in 1)"), "{wallet_card}");
}

#[tokio::test]
async fn a_wallet_funded_by_one_of_its_wallets_that_pays_another_is_found_a_generation_on() {
    let h = deep();
    let (child, grandchild) = (addr(20), addr(22));
    h.rpc.transfer(WALLET, &child, 2 * SOL, "sigFund", T0 - 220 * DAY);
    h.rpc.transfer(&child, WALLET, SOL / 2, "sigBack", T0 - 210 * DAY);
    // The child funds a third wallet, which pays the first: money that left
    // the trader and came back to it, by way of a wallet neither paid twice.
    h.rpc.transfer(&child, &grandchild, SOL, "sigFundGrand", T0 - 200 * DAY);
    h.rpc.transfer(&grandchild, WALLET, SOL / 4, "sigGrandBack", T0 - 190 * DAY);
    h.rpc.transfer(&grandchild, &addr(23), SOL / 8, "sigElsewhere", T0 - 180 * DAY);

    h.say(ADMIN, WALLET).await;
    run(&h).await;
    run(&h).await;

    let wallet = h.store.wallet(&grandchild).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.linked_by, wallet.score), (WalletState::Linked, Some(LinkedBy::Score), 85));
    let rows = h.store.evidence_of_wallet(&grandchild).await.unwrap();
    assert_eq!(kinds_of(&rows), vec![(kind::DIRECT_FUNDING, 45), (kind::TWO_WAY, 40)]);
    let two_way = rows.iter().find(|e| e.kind == kind::TWO_WAY).unwrap();
    let mut with: Vec<&str> = two_way.details["with"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    with.sort();
    let mut both = vec![WALLET, child.as_str()];
    both.sort();
    assert_eq!(with, both, "measured over every wallet of the trader, not one");
    // A stranger it paid once is nobody.
    assert_eq!(h.store.wallet(&addr(23)).await.unwrap(), None);
}

#[tokio::test]
async fn addresses_paid_once_that_empty_into_one_place_are_a_payment_service_not_wallets() {
    let h = deep();
    let hub = addr(90);
    slow_service(&h, &hub, 25);
    for i in 0..4u8 {
        let once = addr(30 + i);
        let at = T0 - (80 - i as i64) * DAY;
        h.rpc.transfer(WALLET, &once, SOL / 4, &format!("sigPay{i}"), at);
        h.rpc.transfer(&once, &hub, SOL / 4 - 5_000, &format!("sigSweep{i}"), at + 60);
    }
    // And one address paid once that an exchange swept: a deposit address there.
    let deposit = addr(40);
    h.rpc.transfer(WALLET, &deposit, 3 * SOL, "sigDeposit", T0 - 70 * DAY);
    h.rpc.transfer(&deposit, BITGET, 3 * SOL - 5_000, "sigSwept", T0 - 70 * DAY + 120);

    h.say(ADMIN, WALLET).await;
    let card_id = message_id_of(&h, "Tracking started");
    run(&h).await;

    for i in 0..4u8 {
        let once = addr(30 + i);
        assert_eq!(h.store.wallet(&once).await.unwrap(), None, "a one-time address is not a wallet");
        assert_eq!(h.store.deposit(&once).await.unwrap(), None, "nor a deposit address at an exchange");
    }
    let services = h.app.one_times_of(1).await;
    assert_eq!(services.len(), 1);
    assert_eq!((services[0].service.as_str(), services[0].count, services[0].amount.lamports), (hub.as_str(), 4, SOL));
    let inbox = h.inbox(ADMIN);
    assert!(!inbox.contains("Which exchange is this deposit address at?"), "nobody is asked to name a payment service: {inbox}");

    // The exchange is named without anyone being asked: its wallet is in the seed.
    let tagged = h.store.deposit(&deposit).await.unwrap().unwrap();
    assert_eq!((tagged.exchange.as_str(), tagged.status, tagged.entity_id), ("bitget", DepositStatus::Qualified, 1));
    let card = card_now(&h, card_id);
    assert!(card.contains("<b>Bitget</b>") && card.contains("👁 watched"), "{card}");

    h.press(ADMIN, "mt:1", card_id).await;
    let page = card_now(&h, card_id);
    for part in ["<b>🔁 One-time addresses</b>", "4 addresses paid, 1 SOL in all", "📥 <b>Bitget</b> 👁"] {
        assert!(page.contains(part), "missing {part:?} in:\n{page}");
    }
    assert!(!page.contains("Paid out only"), "the one-time addresses are summed up, not listed as wallets it paid:\n{page}");

    // A fifth payment, seen live: one more of the same, still nobody asked.
    let fifth = addr(35);
    h.rpc.transfer(WALLET, &fifth, SOL / 2, "sigPay5", T0 + 100);
    h.rpc.transfer(&fifth, &hub, SOL / 2 - 5_000, "sigSweep5", T0 + 130);
    assert_eq!(h.app.process_signature(WALLET, "sigPay5", true, false).await, Outcome::Transfers(1));
    run(&h).await;
    assert_eq!(h.store.deposit(&fifth).await.unwrap(), None);
    assert_eq!(h.app.one_times_of(1).await[0].count, 5);
    assert!(!h.inbox(ADMIN).contains("Which exchange is this deposit address at?"));
}

#[tokio::test]
async fn addresses_at_one_unnamed_service_paid_a_single_time_each_are_not_its_deposit_addresses() {
    let h = deep();
    let hub = addr(90);
    // Three addresses the trader paid once each. Other wallets pay them
    // too and a service sweeps them: other people's addresses there, or a
    // shop's. Its own address at an exchange would be paid again and again.
    for i in 0..3u8 {
        let shared = addr(30 + i);
        let at = T0 - (80 - i as i64) * DAY;
        for j in 0..3u8 {
            let (stranger, then) = (addr(100 + i * 10 + j), at - 30_000 + j as i64 * 6_000);
            h.rpc.transfer(&stranger, &shared, SOL / 5, &format!("sigOther{i}{j}"), then);
            h.rpc.transfer(&shared, &hub, SOL / 5 - 5_000, &format!("sigSweepOther{i}{j}"), then + 60);
        }
        h.rpc.transfer(WALLET, &shared, SOL / 4, &format!("sigPay{i}"), at);
        h.rpc.transfer(&shared, &hub, SOL / 4 - 5_000, &format!("sigSweep{i}"), at + 60);
    }
    // One address there it paid three times: that one may well be its own.
    let own = addr(40);
    for k in 0..3i64 {
        h.rpc.transfer(WALLET, &own, SOL, &format!("sigOwn{k}"), T0 - (60 - k) * DAY);
        h.rpc.transfer(&own, &hub, SOL - 5_000, &format!("sigOwnSwept{k}"), T0 - (60 - k) * DAY + 60);
    }
    // What they sweep to is busy and pays many wallets: a service, with no name.
    slow_service(&h, &hub, 25);

    h.say(ADMIN, WALLET).await;
    let card_id = message_id_of(&h, "Tracking started");
    run(&h).await;

    for i in 0..3u8 {
        let shared = addr(30 + i);
        let set_aside = h.store.deposit(&shared).await.unwrap().unwrap();
        assert_eq!((set_aside.exchange.as_str(), set_aside.status), ("paid-once", DepositStatus::Rejected));
        assert_eq!(h.store.doc("pendingdep", &shared).await.unwrap(), None, "not held for a name");
        // What its other payers were given for sharing it with the trader is taken back.
        for j in 0..3u8 {
            let stranger = addr(100 + i * 10 + j);
            assert!(kinds_of(&h.store.evidence_of_wallet(&stranger).await.unwrap()).is_empty(), "{stranger}");
            assert!(h.store.wallet(&stranger).await.unwrap().is_none_or(|w| w.state == WalletState::Seen && w.score == 0));
        }
    }
    let services = h.app.one_times_of(1).await;
    assert_eq!((services.len(), services[0].service.as_str(), services[0].count), (1, hub.as_str(), 3));
    // The one it kept paying is still a deposit address waiting for the exchange's name.
    let kept = h.store.deposit(&own).await.unwrap().unwrap();
    assert_eq!((kept.exchange.as_str(), kept.status), ("unnamed", DepositStatus::Pending));

    // The card asks about that one alone, and counts none of the others as shared.
    let card = card_now(&h, card_id);
    assert_eq!(card.matches("needs its exchange named").count(), 1, "{card}");
    assert!(card.contains(&format!("{}</a> needs its exchange named", regnerus::util::short(&own))), "{card}");
    assert!(!card.contains("paid by too many wallets"), "{card}");
    h.press(ADMIN, "mt:1", card_id).await;
    let page = card_now(&h, card_id);
    for part in ["<b>🔁 One-time addresses</b>", "3 addresses paid, 0.75 SOL in all", "<b>🏦 Exchanges</b> (1)", "out 3× 3 SOL"] {
        assert!(page.contains(part), "missing {part:?} in:\n{page}");
    }

    // A fourth, paid live: one more of the same, with nothing held and nobody asked.
    let fourth = addr(34);
    h.rpc.transfer(&addr(140), &fourth, SOL / 5, "sigOther4", T0 + 40);
    h.rpc.transfer(&fourth, &hub, SOL / 5 - 5_000, "sigSweepOther4", T0 + 70);
    h.rpc.transfer(WALLET, &fourth, SOL / 4, "sigPay4", T0 + 100);
    h.rpc.transfer(&fourth, &hub, SOL / 4 - 5_000, "sigSweep4", T0 + 130);
    assert_eq!(h.app.process_signature(WALLET, "sigPay4", true, false).await, Outcome::Transfers(1));
    run(&h).await;
    assert_eq!(h.store.deposit(&fourth).await.unwrap(), None);
    assert_eq!(h.app.one_times_of(1).await[0].count, 4);
    assert_eq!(h.store.wallet(&addr(140)).await.unwrap(), None, "its other payer is nobody");
}

#[tokio::test]
async fn a_possible_wallet_that_gave_a_linked_wallet_its_first_funds_is_linked() {
    let h = deep();
    let (parent, child, deposit) = (addr(20), addr(21), addr(40));
    h.rpc.transfer(BYBIT, WALLET, 5 * SOL, "sigWithdrawal", T0 - 310 * DAY);
    // The parent came from an exchange, so nothing says the trader made it.
    // Money went both ways between them: possible, no more.
    h.rpc.transfer(GATE, &parent, 3 * SOL, "sigParentBorn", T0 - 300 * DAY);
    h.rpc.transfer(&parent, WALLET, SOL, "sigParentPaid", T0 - 290 * DAY);
    h.rpc.transfer(WALLET, &parent, SOL / 2, "sigPaidParent", T0 - 280 * DAY);
    // The parent also gave a third wallet its first funds, and that one
    // cashed out at the trader's own Bitget address: proof for the third,
    // and the second reason the parent needed.
    h.rpc.transfer(&parent, &child, SOL, "sigChildBorn", T0 - 270 * DAY);
    for (from, signature, at) in [(WALLET, "sigDeposit", T0 - 260 * DAY), (WALLET, "sigDepositAgain", T0 - 255 * DAY), (child.as_str(), "sigChildDeposit", T0 - 250 * DAY)] {
        h.rpc.transfer(from, &deposit, SOL / 2, signature, at);
        h.rpc.transfer(&deposit, BITGET, SOL / 2 - 5_000, &format!("{signature}Swept"), at + 60);
    }

    h.say(ADMIN, WALLET).await;
    let card_id = message_id_of(&h, "Tracking started");
    run(&h).await;
    run(&h).await;

    let third = h.store.wallet(&child).await.unwrap().unwrap();
    assert_eq!((third.state, third.linked_by), (WalletState::Linked, Some(LinkedBy::Proof)));
    let second = h.store.wallet(&parent).await.unwrap().unwrap();
    assert_eq!((second.state, second.linked_by, second.score), (WalletState::Linked, Some(LinkedBy::Score), 85));
    assert_eq!(kinds_of(&h.store.evidence_of_wallet(&parent).await.unwrap()), vec![(kind::FUNDED_LINKED, 45), (kind::TWO_WAY, 40)]);
    // Once linked it is read like the rest.
    assert!(h.app.ledger(&parent).await.is_some_and(|l| l.done && l.whole));

    // The card lists each wallet once, as it stands now: linked, not "could be".
    let card = card_now(&h, card_id);
    let about = |address: &str| card.lines().filter(|l| l.starts_with('•') && l.contains(&regnerus::util::short(address))).map(str::to_string).collect::<Vec<_>>();
    assert_eq!(about(&parent).len(), 1, "{card}");
    assert!(about(&parent)[0].contains("linked: by score (85)"), "{card}");
    assert!(about(&child)[0].contains("linked: it paid into its deposit address"), "{card}");
}

#[tokio::test]
async fn everyone_who_ever_paid_into_a_deposit_address_is_proven_not_only_its_latest_payers() {
    let h = harness();
    h.say(ADMIN, &format!("/track {WALLET} me")).await;
    h.advance(30);
    h.work().await;
    let (deposit, old, gas) = (addr(60), addr(61), addr(62));
    // Its other wallet paid in a year ago...
    h.rpc.transfer(&old, &deposit, 3 * SOL, "sigOld", T0 - 400 * DAY);
    // ...the exchange's gas wallet topped the address up, as it does everyone's...
    busy_service(&h, &gas, 25);
    h.rpc.transfer(&gas, &deposit, 2_000_000, "sigGas", T0 - 399 * DAY);
    // ...and the tracked wallet has paid in so often since that the latest
    // forty transactions hold nobody else.
    for i in 0..30i64 {
        h.rpc.transfer(WALLET, &deposit, SOL, &format!("sigIn{i}"), T0 - (300 - i) * DAY);
        h.rpc.transfer(&deposit, BYBIT, SOL, &format!("sigOut{i}"), T0 - (300 - i) * DAY + 90);
    }
    h.rpc.transfer(WALLET, &deposit, 2 * SOL, "sigNow", T0 + 40);
    h.rpc.transfer(&deposit, BYBIT, 2 * SOL, "sigNowOut", T0 + 45);
    assert_eq!(h.app.process_signature(WALLET, "sigNow", true, false).await, Outcome::Transfers(1));
    h.advance(120);
    h.work().await;

    let tagged = h.store.deposit(&deposit).await.unwrap().unwrap();
    assert_eq!((tagged.exchange.as_str(), tagged.status), ("bybit", DepositStatus::Qualified));
    let wallet = h.store.wallet(&old).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.linked_by, wallet.entity_id), (WalletState::Linked, Some(LinkedBy::Proof), Some(1)), "found in the address's whole history");
    assert_eq!(h.store.wallet(&gas).await.unwrap(), None, "the exchange's gas wallet pays into everyone's address: proof of nothing");
    let book = h.app.payer_book(&deposit).await.unwrap();
    let payers: Vec<&str> = book.payers.iter().map(|p| p.wallet.as_str()).collect();
    assert!(payers.contains(&old.as_str()) && payers.contains(&WALLET), "{payers:?}");
    assert!(!payers.contains(&BYBIT), "the exchange's own wallet is not a payer: {payers:?}");
}

#[tokio::test]
async fn an_address_with_a_crowd_of_payers_over_its_history_is_not_its_own_after_all() {
    let h = harness();
    h.say(ADMIN, &format!("/track {WALLET} me")).await;
    h.advance(30);
    h.work().await;
    let deposit = addr(60);
    // Thirty different wallets paid in long ago: a collection address, not one person's.
    for i in 0..30u8 {
        h.rpc.transfer(&addr(100 + i), &deposit, SOL, &format!("sigCrowd{i}"), T0 - 400 * DAY + i as i64);
    }
    let friend = addr(61);
    for i in 0..22i64 {
        // The other wallet is among its latest payers.
        let payer = if i == 21 { friend.as_str() } else { WALLET };
        h.rpc.transfer(payer, &deposit, SOL, &format!("sigIn{i}"), T0 - (300 - i) * DAY);
        h.rpc.transfer(&deposit, BYBIT, SOL, &format!("sigOut{i}"), T0 - (300 - i) * DAY + 90);
    }
    h.rpc.transfer(WALLET, &deposit, 2 * SOL, "sigNow", T0 + 40);
    h.rpc.transfer(&deposit, BYBIT, 2 * SOL, "sigNowOut", T0 + 45);
    assert_eq!(h.app.process_signature(WALLET, "sigNow", true, false).await, Outcome::Transfers(1));
    h.advance(120);
    h.work().await;

    // Its latest payments looked personal, and a wallet was linked on them.
    // The whole history says otherwise, and the link is taken back.
    assert_eq!(h.store.deposit(&deposit).await.unwrap().unwrap().status, DepositStatus::Rejected);
    let wallet = h.store.wallet(&friend).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.linked_by), (WalletState::Seen, None));
    assert!(h.store.evidence_of_wallet(&friend).await.unwrap().iter().all(|e| e.voided));
}

#[tokio::test]
async fn an_old_wallet_first_funded_by_the_trader_is_proposed_however_long_its_history() {
    let h = deep();
    let old = addr(24);
    // Funded by the trader two years ago, busy ever since: its first funds
    // are far beyond the sample a closer look reads.
    h.rpc.transfer(WALLET, &old, 4 * SOL, "sigBirth", T0 - 700 * DAY);
    for i in 0..80i64 {
        h.rpc.transfer(&old, &addr(110 + (i % 5) as u8), SOL / 100, &format!("sigBusy{i}"), T0 - (600 - i) * DAY);
    }
    h.rpc.transfer(WALLET, &old, SOL, "sigAgain", T0 - 90 * DAY);

    h.say(ADMIN, WALLET).await;
    run(&h).await;

    let wallet = h.store.wallet(&old).await.unwrap().unwrap();
    assert_eq!((wallet.state, wallet.score, wallet.entity_id), (WalletState::Candidate, 45, Some(1)));
    let rows = h.store.evidence_of_wallet(&old).await.unwrap();
    assert_eq!((kinds_of(&rows), rows[0].signatures.clone()), (vec![(kind::DIRECT_FUNDING, 45)], vec!["sigBirth".to_string()]));
    // The wallets it happens to pay are not read into.
    assert_eq!(h.store.wallet(&addr(110)).await.unwrap(), None);
}

#[tokio::test]
async fn a_service_too_slow_to_fill_a_page_in_two_days_is_still_a_service() {
    let h = harness();
    let service = addr(91);
    slow_service(&h, &service, 25);
    assert_eq!(h.app.service_check(&service).await, Some(true));
    assert_eq!(h.app.labels.get(&service).map(|l| l.class), Some(LabelClass::Hub));
    // A wallet with as long a history that pays few people stays a person.
    let trader = addr(92);
    slow_service(&h, &trader, 3);
    assert_eq!(h.app.service_check(&trader).await, Some(false));
}

#[tokio::test]
async fn a_history_longer_than_the_limit_is_read_from_the_newest_and_says_so() {
    let h = harness_with(&[("SCAN_ON_TRACK", "on"), ("LEDGER_MAX_TXS", "3")]);
    for i in 0..6i64 {
        h.rpc.transfer(WALLET, &addr(70 + i as u8), SOL, &format!("sigOut{i}"), T0 - (60 - i) * DAY);
    }
    h.say(ADMIN, WALLET).await;
    let card_id = message_id_of(&h, "Tracking started");
    run(&h).await;
    let ledger = h.app.ledger(WALLET).await.unwrap();
    assert_eq!((ledger.read, ledger.done, ledger.whole), (3, true, false));
    let paid: Vec<&str> = ledger.parties.iter().map(|p| p.who.as_str()).collect();
    assert_eq!(paid.len(), 3, "the three newest: {paid:?}");
    assert!(paid.contains(&addr(75).as_str()) && !paid.contains(&addr(70).as_str()));
    h.press(ADMIN, "mt:1", card_id).await;
    assert!(card_now(&h, card_id).contains("the newest part"));

    // Switched off, nothing is read and the page says so.
    let h = harness_with(&[("SCAN_ON_TRACK", "on"), ("LEDGER_MAX_TXS", "0")]);
    h.rpc.transfer(WALLET, &addr(70), SOL, "sigOut", T0 - 60 * DAY);
    h.say(ADMIN, WALLET).await;
    let card_id = message_id_of(&h, "Tracking started");
    run(&h).await;
    assert!(h.app.ledger(WALLET).await.is_none());
    h.press(ADMIN, "mt:1", card_id).await;
    assert!(card_now(&h, card_id).contains("switched off"));
}

#[tokio::test]
async fn a_trader_tracked_before_can_have_its_history_read_from_the_money_page() {
    // Scans off, as for a trader tracked before the reading existed.
    let h = harness();
    let child = addr(20);
    h.rpc.transfer(WALLET, &child, 2 * SOL, "sigFund", T0 - 120 * DAY);
    h.rpc.transfer(&child, WALLET, SOL / 2, "sigBack", T0 - 110 * DAY);
    let reply = h.say(ADMIN, WALLET).await;
    assert!(reply[0].contains("Tracking started"));
    let card_id = message_id_of(&h, "Tracking started");
    run(&h).await;
    assert!(h.app.ledger(WALLET).await.is_none());

    h.press(ADMIN, "mt:1", card_id).await;
    let page = card_now(&h, card_id);
    assert!(page.contains("Its history has not been read yet"), "{page}");
    h.press(ADMIN, "mu:1", card_id).await;
    assert!(card_now(&h, card_id).contains("⏳ <b>Reading its history.</b>"));
    run(&h).await;
    let page = card_now(&h, card_id);
    for part in ["✅ <b>History read.</b>", "<b>🔗 Its own wallets</b> (1)", "out 1× 2 SOL · in 1× 0.5 SOL"] {
        assert!(page.contains(part), "missing {part:?} in:\n{page}");
    }
    assert_eq!(h.store.wallet(&child).await.unwrap().unwrap().state, WalletState::Linked);

    // 🔄 Update reads only what is new since.
    h.rpc.transfer(WALLET, &addr(25), SOL, "sigNew", T0 + 500);
    let before = h.rpc.fetches().len();
    h.press(ADMIN, "mu:1", card_id).await;
    run(&h).await;
    let ledger = h.app.ledger(WALLET).await.unwrap();
    assert_eq!((ledger.read, ledger.whole, ledger.settled), (3, true, true));
    assert!(ledger.parties.iter().any(|p| p.who == addr(25)));
    let reread: Vec<String> = h.rpc.fetches().into_iter().skip(before).filter(|c| c.contains("sigFund") || c.contains("sigBack")).collect();
    assert!(reread.is_empty(), "what was read before is not read again: {reread:?}");
}

#[tokio::test]
async fn a_long_list_on_the_money_page_is_opened_whole_ten_to_a_page() {
    let h = deep();
    // Twenty-three wallets it paid once, most of a year ago, that kept the
    // money; the last of them got the most. And one it paid six weeks ago.
    let old: Vec<String> = (0..23u8).map(|i| addr(30 + i)).collect();
    for (i, to) in old.iter().enumerate() {
        h.rpc.transfer(WALLET, to, (i as u64 + 1) * SOL / 10, &format!("sigPaid{i}"), T0 - (300 - i as i64) * DAY);
    }
    let fresh = addr(60);
    h.rpc.transfer(WALLET, &fresh, 5 * SOL, "sigFresh", T0 - 45 * DAY);

    h.say(ADMIN, WALLET).await;
    let card_id = message_id_of(&h, "Tracking started");
    run(&h).await;

    // Money that has sat for longer than the whole watch lasts is not waited
    // on. Money that has sat for six weeks still may move: that one is.
    for to in &old {
        assert_eq!(h.store.doc("dormant", to).await.unwrap(), None, "{to}");
    }
    assert!(h.store.doc("dormant", &fresh).await.unwrap().is_some(), "paid inside the watch's two months");
    let card = card_now(&h, card_id);
    assert!(!card.contains("funded, not used") || card.contains("funded, not used: 1"), "{card}");

    // The overview stays one message: the top of each list, and a button for all of it.
    h.press(ADMIN, "mt:1", card_id).await;
    let page = card_now(&h, card_id);
    assert!(page.contains("<b>➡️ Paid out only</b> (24)") && page.contains("and 21 more: ➡️ Paid out below"), "{page}");
    assert!(!page.contains("cut short") && page.chars().count() < 3_900, "{page}");
    assert!(buttons_now(&h, card_id).contains(&("➡️ Paid out · 24".to_string(), "mt:1:p".to_string())), "{:?}", buttons_now(&h, card_id));

    // The list itself: the most money first, when each last moved, a button for each.
    h.press(ADMIN, "mt:1:p", card_id).await;
    let first = card_now(&h, card_id);
    for part in [
        "<b>➡️ Paid out only</b> (24)".to_string(),
        "Paid by the trader and never paid back".to_string(),
        format!("1. ⚪ <a href=\"https://solscan.io/account/{fresh}\">"),
        "out 1× 5 SOL · 45d ago".to_string(),
        format!("2. ⚪ <a href=\"https://solscan.io/account/{}\">", old[22]),
        format!("10. ⚪ <a href=\"https://solscan.io/account/{}\">", old[14]),
    ] {
        assert!(first.contains(&part), "missing {part:?} in:\n{first}");
    }
    assert!(!first.contains("11. "), "ten to a page:\n{first}");
    let buttons = buttons_now(&h, card_id);
    for button in [
        (format!("1 · {}", regnerus::util::short(&fresh)), format!("wc:{fresh}:f1.p.1")),
        ("1/3".to_string(), "mt:1:p:1".to_string()),
        ("Next ➡️".to_string(), "mt:1:p:2".to_string()),
        ("« Money".to_string(), "mt:1".to_string()),
    ] {
        assert!(buttons.contains(&button), "missing {button:?} in {buttons:?}");
    }
    assert!(buttons.iter().all(|(_, data)| data.len() <= 64), "Telegram takes 64 bytes of button data: {buttons:?}");

    // The last page holds the rest, and what a row opens comes back to it.
    h.press(ADMIN, "mt:1:p:3", card_id).await;
    let last = card_now(&h, card_id);
    assert!(last.contains(&format!("24. ⚪ <a href=\"https://solscan.io/account/{}\">", old[0])) && last.contains("out 1× 0.1 SOL · 300d ago"), "{last}");
    assert!(last.contains("21. ") && !last.contains("20. "), "{last}");
    let buttons = buttons_now(&h, card_id);
    assert!(buttons.contains(&("⬅️ Prev".to_string(), "mt:1:p:2".to_string())) && buttons.iter().all(|(text, _)| text != "Next ➡️"), "{buttons:?}");
    h.press(ADMIN, &format!("wc:{}:f1.p.3", old[0]), card_id).await;
    let buttons = buttons_now(&h, card_id);
    assert!(buttons.contains(&("« Money".to_string(), "mt:1:p:3".to_string())), "{buttons:?}");
    assert!(buttons.iter().all(|(_, data)| data.starts_with("https://") || data.len() <= 64), "{buttons:?}");
    h.press(ADMIN, "mt:1:p:3", card_id).await;
    assert!(card_now(&h, card_id).contains("24. ⚪"), "and back");

    // A list that is not there, or a page past the end, shows what there is.
    h.press(ADMIN, "mt:1:p:9", card_id).await;
    assert!(card_now(&h, card_id).contains("24. ⚪"), "the last page");
    h.press(ADMIN, "mt:1:b", card_id).await;
    assert!(card_now(&h, card_id).contains("<b>↔️ Both ways</b> (0)") && card_now(&h, card_id).contains("Nothing here now."));
}

#[tokio::test]
async fn a_traders_possible_wallets_are_paged_when_there_are_many() {
    let h = harness();
    h.say(ADMIN, &format!("/track {WALLET} whale")).await;
    // Twelve possible wallets, the strongest first.
    let possible: Vec<String> = (0..12u8).map(|i| addr(30 + i)).collect();
    for (i, address) in possible.iter().enumerate() {
        h.store
            .put_wallet(&Wallet { address: address.clone(), entity_id: Some(1), state: WalletState::Candidate, score: 60 - i as i32, linked_by: None, first_seen: T0, last_signature: None })
            .await
            .unwrap();
    }

    h.press(ADMIN, "tc:1", 5).await;
    let first = card_now(&h, 5);
    assert!(first.contains(&format!("10. <a href=\"https://solscan.io/account/{}\">", possible[9])) && !first.contains("11. "), "{first}");
    let buttons = buttons_now(&h, 5);
    assert!(
        buttons.contains(&("Next ➡️".to_string(), "tc:1:2".to_string())) && buttons.contains(&(format!("1 · {} · 60", regnerus::util::short(&possible[0])), format!("wc:{}:k1", possible[0]))),
        "{buttons:?}"
    );

    // The second page holds the rest, and a wallet opened from it comes back to it.
    h.press(ADMIN, "tc:1:2", 5).await;
    let second = card_now(&h, 5);
    assert!(second.contains(&format!("12. <a href=\"https://solscan.io/account/{}\">", possible[11])) && !second.contains("10. "), "{second}");
    let buttons = buttons_now(&h, 5);
    assert!(
        buttons.contains(&("⬅️ Prev".to_string(), "tc:1:1".to_string())) && buttons.contains(&(format!("12 · {} · 49", regnerus::util::short(&possible[11])), format!("wc:{}:k1.2", possible[11]))),
        "{buttons:?}"
    );
    h.press(ADMIN, &format!("wc:{}:k1.2", possible[11]), 5).await;
    assert!(buttons_now(&h, 5).contains(&("« To check".to_string(), "tc:1:2".to_string())), "{:?}", buttons_now(&h, 5));
}

/// A trader's case as the store holds it: its wallets with their state, and
/// its deposit addresses with theirs.
type Case = (Vec<(String, WalletState)>, Vec<(String, DepositStatus)>);

async fn case_of(h: &Harness, entity: EntityId) -> Case {
    let wallets = h.store.wallets_of(entity).await.unwrap().into_iter().map(|w| (w.address, w.state)).collect();
    let deposits = h.store.deposits_of(entity).await.unwrap().into_iter().map(|d| (d.address, d.status)).collect();
    (wallets, deposits)
}

#[tokio::test]
async fn a_removed_trader_leaves_nothing_behind_and_its_wallet_starts_a_new_case() {
    use regnerus::chain::solana::stream::AddressSource;
    let h = deep();
    let (child, deposit, sibling) = (addr(20), addr(60), addr(61));
    h.rpc.transfer(BYBIT, WALLET, 5 * SOL, "sigWithdrawal", T0 - 130 * DAY);
    // A wallet it funded that paid it back...
    h.rpc.transfer(WALLET, &child, 2 * SOL, "sigFund", T0 - 120 * DAY);
    h.rpc.transfer(&child, WALLET, SOL / 2, "sigBack", T0 - 110 * DAY);
    // ...and its deposit address at Bybit, which another wallet of its pays into too.
    h.rpc.transfer(&sibling, &deposit, 3 * SOL, "sigSibling", T0 - 90 * DAY);
    h.rpc.transfer(&deposit, BYBIT, 3 * SOL, "sigSweep1", T0 - 90 * DAY + 60);
    h.rpc.transfer(WALLET, &deposit, SOL, "sigDeposit", T0 - 80 * DAY);
    h.rpc.transfer(&deposit, BYBIT, SOL, "sigSweep2", T0 - 80 * DAY + 60);

    h.say(ADMIN, WALLET).await;
    h.store.upsert_account(FRIEND, "friend", false, T0).await.unwrap();
    h.store.set_follow(FRIEND, 1, FollowMode::Cards).await.unwrap();
    run(&h).await;
    let first = case_of(&h, 1).await;
    let linked = |case: &Case, wallet: &str| case.0.iter().any(|(a, state)| a == wallet && *state == WalletState::Linked);
    assert!(linked(&first, &child) && linked(&first, &sibling), "{first:?}");
    assert!(first.1.contains(&(deposit.clone(), DepositStatus::Qualified)), "{first:?}");
    let read = h.app.ledger(WALLET).await.unwrap().read;
    assert!(h.app.addresses().await.contains(&deposit));

    // The button is an admin's, and so is what it does.
    h.say(FRIEND, "/entity 1").await;
    assert!(h.tg.last_buttons(FRIEND).iter().all(|(_, data)| !data.starts_with("rq:")), "{:?}", h.tg.last_buttons(FRIEND));
    h.press(FRIEND, "rq:1", 50).await;
    assert!(h.tg.toasts().pop().unwrap().contains("Only an admin"));
    h.press(FRIEND, "rd:1", 50).await;
    assert!(h.tg.toasts().pop().unwrap().contains("Only an admin"));
    assert!(h.say(FRIEND, "/remove 1").await[0].contains("for admins"));
    assert!(h.store.entity(1).await.unwrap().is_some());
    h.say(ADMIN, "/entity 1").await;
    assert!(h.tg.last_buttons(ADMIN).contains(&("🗑 Remove".to_string(), "rq:1".to_string())), "{:?}", h.tg.last_buttons(ADMIN));

    // It asks first, and says what goes.
    h.press(ADMIN, "rq:1", 77).await;
    let ask = card_now(&h, 77);
    for part in
        ["Remove E#1", "for good?", "🔗 3 wallets, off the stream", "🏦 1 deposit address and who pays into it", "🔔 2 followers", "paste one to start the case again from nothing", "/retire 1"]
    {
        assert!(ask.contains(part), "missing {part:?} in:\n{ask}");
    }
    let buttons = buttons_now(&h, 77);
    assert!(buttons.contains(&("🗑 Yes, remove it".to_string(), "rd:1".to_string())) && buttons.contains(&("« Back".to_string(), "e:1".to_string())), "{buttons:?}");
    assert_eq!(case_of(&h, 1).await, first, "nothing happens until it is confirmed");
    assert!(h.say(ADMIN, "/remove 1").await[0].contains("for good?"), "the command asks the same question");

    h.press(ADMIN, "rd:1", 77).await;
    let done = card_now(&h, 77);
    assert!(done.contains("E#1") && done.contains("is removed") && done.contains("Gone with it: 3 wallets, 1 deposit address, 2 followers."), "{done}");

    // Nothing of it is left: not a row, not a job, not a note, not a subscription.
    assert!(h.store.entities().await.unwrap().is_empty());
    for address in [WALLET, child.as_str(), sibling.as_str()] {
        assert_eq!(h.store.wallet(address).await.unwrap(), None);
        assert!(h.store.evidence_of_wallet(address).await.unwrap().is_empty());
        assert!(h.store.transfers_of_wallet(address, 10).await.unwrap().is_empty());
    }
    assert_eq!(h.store.deposit(&deposit).await.unwrap(), None);
    assert!(h.app.addresses().await.is_empty(), "{:?}", h.app.addresses().await);
    assert!(h.store.follows_of_account(FRIEND).await.unwrap().is_empty() && h.store.follows_of_account(ADMIN).await.unwrap().is_empty());
    assert_eq!(h.store.job_counts().await.unwrap(), (0, 0));
    let about = [WALLET.to_string(), child.clone(), sibling.clone(), deposit.clone()];
    for kind in [
        "ledger",
        "depledger",
        "payers",
        "pendingdep",
        "depcursor",
        "dormant",
        "scanq",
        "funder",
        "walk",
        "snapshot",
        "casenote",
        "sink",
        "cexflow",
        "cexfund",
        "onetime",
        "lost",
        "copygate",
        "anchor",
        "labelask",
    ] {
        let left: Vec<String> = h
            .store
            .docs(kind, "", 1_000)
            .await
            .unwrap()
            .into_iter()
            .filter(|(key, value)| about.iter().any(|a| key.contains(a.as_str())) || value["entity"].as_i64() == Some(1) || key.split(':').any(|part| part == "1"))
            .map(|(key, _)| key)
            .collect();
        assert!(left.is_empty(), "{kind} notes left behind: {left:?}");
    }
    assert!(h.say(ADMIN, "/entity 1").await[0].contains("There is no trader E#1"));
    assert_eq!(h.work().await, 0, "and nothing is left to run");

    // The same wallet, pasted again: a new case, worked from nothing to the same answer.
    let reply = h.say(ADMIN, WALLET).await;
    assert!(reply[0].contains("Tracking started") && reply[0].contains("E#2"), "{reply:?}");
    let card_id = message_id_of(&h, "E#2");
    run(&h).await;
    assert_eq!(case_of(&h, 2).await, first, "the second reading finds what the first did");
    assert_eq!(h.app.ledger(WALLET).await.unwrap().read, read, "its history was read again, all of it");
    let card = card_now(&h, card_id);
    assert!(card.contains("✅ <b>History read.</b>") && card.contains("🔗 3 wallets") && card.contains("Funded by <b>Bybit</b>"), "{card}");
    assert!(h.store.follows_of_account(FRIEND).await.unwrap().is_empty(), "who followed the old one does not follow the new one unasked");
    assert!(h.app.addresses().await.contains(&deposit));
}
