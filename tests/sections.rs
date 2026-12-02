//! The two sections behind the home screen (forensics and copy trading),
//! the "Follow a trader" wizard and the task page, after Dawn's copy suite.

mod common;

use common::*;
use regnerus::model::*;
use regnerus::store::Store;
use serde_json::Value;

async fn tracked() -> Harness {
    let h = harness();
    h.say(ADMIN, &format!("/track {WALLET} whale")).await;
    h.tg.clear();
    h
}

/// The text and buttons of the last card drawn in place.
fn last_edit(h: &Harness) -> (String, Vec<(String, String)>) {
    let edits = h.tg.of("editMessageText");
    let last = edits.last().cloned().unwrap_or(Value::Null);
    let buttons = last["reply_markup"]["inline_keyboard"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|row| row.as_array().cloned().unwrap_or_default())
        .map(|b| (b["text"].as_str().unwrap_or("").to_string(), b["callback_data"].as_str().unwrap_or("").to_string()))
        .collect();
    (last["text"].as_str().unwrap_or("").to_string(), buttons)
}

fn has(buttons: &[(String, String)], data: &str) -> bool {
    buttons.iter().any(|(_, d)| d == data)
}

#[tokio::test]
async fn home_has_a_door_for_forensics_and_one_for_copy_trading() {
    let h = tracked().await;
    h.say(ADMIN, "/start").await;
    let buttons = h.tg.last_buttons(ADMIN);
    assert!(buttons.contains(&("🔎 Forensics".to_string(), "m:forensics".to_string())), "{buttons:?}");
    assert!(buttons.contains(&("📈 Copy trading".to_string(), "m:copy".to_string())), "{buttons:?}");
    let home = h.tg.last_to(ADMIN);
    assert!(home.contains("Forensics: <b>1</b> trader · <b>0</b> to check") && home.contains("Copy: <b>0</b> tasks on auto"), "{home}");

    h.press(ADMIN, "m:forensics", 5).await;
    let (text, buttons) = last_edit(&h);
    assert!(text.contains("Forensics") && text.contains("Paste a wallet, or a list of them"), "{text}");
    for data in ["m:entities", "m:candidates", "p:track", "p:wallet", "p:trail", "p:map", "p:find", "m:home"] {
        assert!(has(&buttons, data), "missing {data} in {buttons:?}");
    }
    assert!(!has(&buttons, "p:ask"), "Ask needs a brain");

    h.press(ADMIN, "m:copy", 5).await;
    let (text, buttons) = last_edit(&h);
    assert!(text.contains("Copy trading") && text.contains("No tasks yet"), "{text}");
    for data in ["wz:start", "m:positions", "m:pnl", "m:paper", "m:settings", "m:home"] {
        assert!(has(&buttons, data), "missing {data} in {buttons:?}");
    }
}

#[tokio::test]
async fn following_a_trader_is_a_five_step_wizard_that_ends_in_a_task() {
    let h = tracked().await;
    let step = |h: &Harness| last_edit(h);
    h.press(ADMIN, "wz:start", 5).await;
    let (text, buttons) = step(&h);
    assert!(text.contains("Step 1/5") && has(&buttons, "wz:e:1"), "{text} {buttons:?}");
    h.press(ADMIN, "wz:e:1", 5).await;
    let (text, buttons) = step(&h);
    assert!(text.contains("Step 2/5") && text.contains("they buy $10,000") && has(&buttons, "wz:s:fixed") && has(&buttons, "wz:s:pct") && has(&buttons, "wz:s:weight"), "{text}");
    h.press(ADMIN, "wz:s:pct", 5).await;
    let (text, buttons) = step(&h);
    assert!(text.contains("Step 3/5") && has(&buttons, "wz:v:pct:10") && has(&buttons, "wz:q:pct"), "{text} {buttons:?}");
    h.press(ADMIN, "wz:v:pct:10", 5).await;
    let (text, buttons) = step(&h);
    assert!(text.contains("Step 4/5") && text.contains("Hold When Down") && has(&buttons, "wz:m:breakeven"), "{text}");
    h.press(ADMIN, "wz:m:breakeven", 5).await;
    let (text, buttons) = step(&h);
    assert!(text.contains("Step 5/5") && has(&buttons, "wz:c:100000") && has(&buttons, "wz:c:0"), "{text}");
    h.press(ADMIN, "wz:c:100000", 5).await;
    let (text, buttons) = step(&h);
    for part in ["Review", "E#1 whale", "10% of the leader's buy", "hold while down, then exit at break-even", "$100.0K", "Paper"] {
        assert!(text.contains(part), "missing {part:?} in:\n{text}");
    }
    assert!(buttons.contains(&("✓ Create task".to_string(), "wz:go".to_string())), "{buttons:?}");
    h.press(ADMIN, "wz:go", 5).await;
    let follows = h.store.follows_of_account(ADMIN).await.unwrap();
    assert_eq!(follows.iter().find(|f| f.entity_id == 1).map(|f| f.mode), Some(FollowMode::Auto));
    assert_eq!(h.app.copy_task(ADMIN, 1).await, CopyTask { sizing: Some(Sizing::Percent { bps: 1_000 }), max_lamports: None, mode: CopyModeSetting(CopyMode::Breakeven), min_mc_usd: Some(100_000) });
    assert_eq!(h.store.doc("copydraft", &ADMIN.to_string()).await.unwrap(), None, "the draft is gone");
    assert!(step(&h).0.contains("Running · paper"), "the task's page follows: {}", step(&h).0);

    // A custom amount is typed; the wizard carries on from it.
    h.press(ADMIN, "wz:start", 5).await;
    h.press(ADMIN, "wz:e:1", 5).await;
    h.press(ADMIN, "wz:s:weight", 5).await;
    h.press(ADMIN, "wz:q:weight", 5).await;
    assert!(step(&h).0.contains("Portfolio weighted"), "{}", step(&h).0);
    h.say(ADMIN, "1.5").await;
    assert!(step(&h).0.contains("Step 4/5"), "{}", step(&h).0);
    h.press(ADMIN, "wz:m:mirror", 5).await;
    h.press(ADMIN, "wz:c:0", 5).await;
    let review = step(&h).0;
    assert!(review.contains("Portfolio weighted 1.50x") && review.contains("Min market cap: <b>off</b>"), "{review}");
    h.press(ADMIN, "wz:go", 5).await;
    let task = h.app.copy_task(ADMIN, 1).await;
    assert_eq!((task.sizing, task.min_mc_usd), (Some(Sizing::Weighted { multiplier_pct: 150 }), None));

    // Cancel drops the draft and goes back to Copy trading.
    h.press(ADMIN, "wz:start", 5).await;
    h.press(ADMIN, "wz:x", 5).await;
    assert_eq!(h.store.doc("copydraft", &ADMIN.to_string()).await.unwrap(), None);
    assert!(step(&h).0.contains("Copy trading"));
}

#[tokio::test]
async fn a_task_page_pauses_resumes_shows_activity_and_deletes() {
    let h = tracked().await;
    h.app.set_copy_task(ADMIN, 1, &CopyTask { sizing: Some(Sizing::Fixed { lamports: 100_000_000 }), ..CopyTask::default() }).await.unwrap();
    h.store.set_follow(ADMIN, 1, FollowMode::Auto).await.unwrap();
    // One finished paper copy: 0.1 SOL in, 0.12 SOL out.
    let mut done = Position {
        id: 0,
        account: ADMIN,
        entity_id: 1,
        signal_id: 7,
        mint: MEME_MINT.to_string(),
        decimals: 6,
        mode: PositionMode::Paper,
        status: PositionStatus::Open,
        entry_lamports: 100_000_000,
        tokens_raw: 1_000,
        tokens_left: 0,
        exit_lamports: 120_000_000,
        opened_at: T0,
        closed_at: None,
        exit_reason: None,
        open_signature: None,
        note: String::new(),
    };
    done.id = h.store.insert_position(&done).await.unwrap().unwrap();
    done.status = PositionStatus::Closed;
    done.closed_at = Some(T0 + 600);
    h.store.update_position(&done).await.unwrap();

    h.press(ADMIN, "m:copy", 5).await;
    let (text, buttons) = last_edit(&h);
    assert!(text.contains("E#1 whale") && text.contains("Fixed 0.1 SOL") && has(&buttons, "tk:1"), "{text} {buttons:?}");

    h.press(ADMIN, "tk:1", 5).await;
    let (text, buttons) = last_edit(&h);
    for part in ["E#1 whale", "Running · paper", "1 linked wallet", "Fixed 0.1 SOL", "Invested: 0.1 SOL", "Realised: +0.02 SOL", "Copies: 1 · 0 open"] {
        assert!(text.contains(part), "missing {part:?} in:\n{text}");
    }
    for data in ["tp:1:pause", "cp:1", "e:1", "ta:1", "td:1", "m:copy"] {
        assert!(has(&buttons, data), "missing {data} in {buttons:?}");
    }

    h.press(ADMIN, "tp:1:pause", 5).await;
    let mode = |h: &Harness| {
        let store = h.store.clone();
        async move { store.follows_of_account(ADMIN).await.unwrap().into_iter().find(|f| f.entity_id == 1).map(|f| f.mode) }
    };
    assert_eq!(mode(&h).await, Some(FollowMode::Cards));
    let (text, buttons) = last_edit(&h);
    assert!(text.contains("Paused") && has(&buttons, "tp:1:resume"), "{text}");
    h.press(ADMIN, "tp:1:resume", 5).await;
    assert_eq!(mode(&h).await, Some(FollowMode::Auto));

    h.press(ADMIN, "ta:1", 5).await;
    let (text, _) = last_edit(&h);
    assert!(text.contains("Activity") && text.contains("+0.02 SOL"), "{text}");

    h.press(ADMIN, "td:1", 5).await;
    let (text, buttons) = last_edit(&h);
    assert!(text.contains("Delete") && has(&buttons, "td:1:yes"), "{text}");
    h.press(ADMIN, "td:1:yes", 5).await;
    assert_eq!(mode(&h).await, Some(FollowMode::Off));
    assert_eq!(h.app.copy_task(ADMIN, 1).await, CopyTask::default());
    assert!(last_edit(&h).0.contains("No tasks yet"), "{}", last_edit(&h).0);
}
