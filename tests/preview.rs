//! Every forensics screen of one realistic case, printed as a phone would
//! show it: the text without its tags, then the buttons row by row. Not a
//! check: a way to read the screens without a bot token.
//!
//! `cargo test --test preview -- --ignored --nocapture`

mod common;

use common::*;
use regnerus::model::*;
use regnerus::store::Store;
use serde_json::Value;

/// A message as Telegram shows it: links and bold gone, entities undone.
fn plain(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

fn show(title: &str, payload: &Value) {
    let text = payload["text"].as_str().or(payload["caption"].as_str()).unwrap_or("");
    println!("\n━━━━━━━━ {title} ━━━━━━━━ ({} characters)", plain(text).chars().count());
    println!("{}", plain(text));
    for row in payload["reply_markup"]["inline_keyboard"].as_array().into_iter().flatten() {
        let cells: Vec<String> = row.as_array().into_iter().flatten().map(|b| format!("[{}]", b["text"].as_str().unwrap_or(""))).collect();
        println!("  {}", cells.join(" "));
    }
}

fn last(h: &Harness, method: &str) -> Value {
    h.tg.of(method).pop().unwrap_or(Value::Null)
}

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
#[ignore = "prints the screens; run with --ignored --nocapture"]
async fn print_every_forensics_screen() {
    let h = harness_with(&[("SCAN_ON_TRACK", "on")]);
    h.store.upsert_account(FRIEND, "friend", false, T0).await.unwrap();
    let hot = addr(50);
    h.label(&hot, LabelClass::CexHot, "Bybit");
    let (deposit, sibling, older, fresh, mover, unswept) = (addr(60), addr(61), addr(62), addr(63), addr(64), addr(65));
    let svc = addr(84);
    busy(&h, &svc, 25);
    // Funded by a Bybit withdrawal.
    h.rpc.transfer(&hot, WALLET, 20 * SOL, "sigFunded", T0 - 30 * 86_400);
    // Its deposit address at Bybit: it, a sibling three days old, and an older wallet pay in.
    h.rpc.transfer(&older, &deposit, 2 * SOL, "sigOlderIn", T0 - 9 * 86_400);
    h.rpc.transfer(&sibling, &deposit, 3 * SOL, "sigSiblingIn", T0 - 3 * 86_400);
    h.rpc.usdc(&sibling, &deposit, 40_000_000, "sigSiblingUsdc", T0 - 2 * 86_400);
    h.rpc.transfer(WALLET, &deposit, 5 * SOL, "sigWalletIn", T0 - 86_400);
    h.rpc.transfer(&deposit, &hot, 10 * SOL, "sigSweep", T0 - 80_000);
    // A deposit address at an exchange nobody has named.
    h.rpc.transfer(WALLET, &unswept, 3 * SOL, "sigToUnnamed", T0 - 70_000);
    h.rpc.transfer(&unswept, &svc, 3 * SOL, "sigUnnamedSweep", T0 - 69_000);
    // A wallet it funded first, that has moved money since: a possible new wallet.
    h.rpc.transfer(WALLET, &mover, SOL / 2, "sigSeedMover", T0 - 60_000);
    h.rpc.transfer(&mover, &addr(89), SOL / 4, "sigMoverSpends", T0 - 50_000);
    // One it funded that has done nothing since.
    h.rpc.transfer(WALLET, &fresh, SOL / 4, "sigSeedFresh", T0 - 40_000);

    // 1. Paste a wallet.
    h.say(ADMIN, WALLET).await;
    show("1. paste a wallet", &last(&h, "sendMessage"));
    // 2. A minute later the scan lands on the same card.
    h.advance(70);
    h.work().await;
    h.advance(3_700);
    h.work().await;
    for (i, alert) in h.tg.of("sendMessage").into_iter().skip(1).enumerate() {
        show(&format!("alert {}", i + 1), &alert);
    }
    let card = h.tg.of("editMessageText").into_iter().rfind(|p| p["text"].as_str().is_some_and(|t| t.contains("Trail scanned"))).unwrap();
    show("2. the same card, once the scan lands", &card);

    // 3. Drill down.
    let screens = [
        ("3. cash-outs", "xc:1".to_string()),
        ("4. deposit address, by volume", format!("dp:{deposit}:v:e1")),
        ("5. deposit address, newest first", format!("dp:{deposit}:n:e1")),
        ("6. a payer, opened from the deposit", format!("wc:{sibling}:d{}", &deposit[..8])),
        ("7. its history", format!("wh:{sibling}:d{}", &deposit[..8])),
        ("8. to check", "tc:1".to_string()),
        ("9. a possible wallet, opened from to check", format!("wc:{mover}:k1")),
        ("10. linked wallets", "lw:1".to_string()),
        ("11. the unnamed exchange's deposit address", format!("dp:{unswept}:v:e1")),
        ("12. name it", format!("la:{svc}:d{}", &unswept[..8])),
    ];
    for (title, data) in screens {
        h.press(ADMIN, &data, 1).await;
        show(title, &last(&h, "editMessageText"));
    }
    h.press(ADMIN, &format!("lx:{svc}:4"), 1).await;
    show("13. named: Kraken", &last(&h, "editMessageText"));
    h.press(ADMIN, &format!("ok:{mover}:k1"), 1).await;
    show("14. it's them", &last(&h, "editMessageText"));
    h.press(ADMIN, &format!("pf:{sibling}"), 1).await;
    settle().await;
    show("15. behaviour", &last(&h, "editMessageText"));

    // 4. A deeper trail, and a pasted list.
    h.tg.clear();
    h.say(ADMIN, &format!("/trail {WALLET}")).await;
    h.work().await;
    show("16. /trail", &last(&h, "sendMessage"));
    h.say(ADMIN, &format!("{WALLET}\n{sibling}\n{hot}\n{}", addr(99))).await;
    show("17. a pasted list", &last(&h, "sendMessage"));
    h.advance(70);
    h.work().await;
    show("17b. the list, once its scans land", &h.tg.of("editMessageText").into_iter().rfind(|p| p["text"].as_str().is_some_and(|t| t.contains("Audit"))).unwrap());

    // 5. The hubs.
    h.say(ADMIN, "/start").await;
    show("18. home", &last(&h, "sendMessage"));
    h.press(ADMIN, "m:forensics", 1).await;
    show("19. forensics", &last(&h, "editMessageText"));
    h.press(ADMIN, "m:entities", 1).await;
    show("20. traders", &last(&h, "editMessageText"));
    h.press(ADMIN, "m:candidates", 1).await;
    show("21. to check, everyone's", &last(&h, "editMessageText"));
    let answer = format!(
        "Cashes out at Bybit through one deposit address.\nDeposit addresses:\n- {deposit} · Bybit · 3 payers · 10 SOL + $40\nWallets:\n- {sibling} · 3 SOL + $40 · 3d old · linked E#1\n- {older} · 2 SOL · 9d old · linked E#1\nNext:\n- behaviour on {mover}"
    );
    show(
        "22. an answer from the brain",
        &serde_json::json!({ "text": regnerus::bot::case::brain_card(&answer).text, "reply_markup": { "inline_keyboard": regnerus::bot::case::brain_card(&answer).keyboard.iter().map(|row| row.iter().map(|b| match b { regnerus::bot::telegram::Button::Callback { text, .. } | regnerus::bot::telegram::Button::Url { text, .. } => serde_json::json!({ "text": text }) }).collect::<Vec<_>>()).collect::<Vec<_>>() } }),
    );
    h.say(ADMIN, "/help").await;
    show("23. help", &last(&h, "sendMessage"));
}
