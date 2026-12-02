//! Mntin's delivery and screen machinery: the paced notification queue, the
//! picture home screen, questions that expire, and notices that remove themselves.

mod common;

use std::time::Duration;

use common::*;
use regnerus::bot::telegram::{Button, Card};
use regnerus::store::Store;
use serde_json::Value;

fn calls(h: &Harness, method: &str) -> Vec<Value> {
    h.tg.calls.lock().iter().filter(|(m, _)| m == method).map(|(_, p)| p.clone()).collect()
}

fn card(text: &str, data: &str) -> Card {
    Card { text: text.to_string(), keyboard: vec![vec![Button::callback("Open", data)]], ephemeral: false }
}

// ---- the queue ----

#[tokio::test(start_paused = true)]
async fn a_backlog_goes_out_paced_and_merged_with_every_cards_buttons() {
    let h = harness_with(&[("TELEGRAM_CHAT_INTERVAL", "1.05")]);
    let first = h.app.notifier.notify(ADMIN, &card("one", "e:1")).await;
    assert!(!first.delivered(), "notify returns before anything is sent");
    settle().await; // the first leaves; what comes next waits its turn
    let second = h.app.notifier.notify(ADMIN, &card("two", "e:2")).await;
    let third = h.app.notifier.notify(ADMIN, &card("three", "e:3")).await;
    h.app.notifier.flush().await;

    let sent = h.tg.sent_to(ADMIN);
    assert_eq!(sent, vec!["one".to_string(), "two\n\nthree".to_string()], "the first goes at once; the two that waited go as one");
    let merged = calls(&h, "sendMessage").pop().unwrap();
    let data: Vec<&str> = merged["reply_markup"]["inline_keyboard"].as_array().unwrap().iter().flat_map(|row| row.as_array().unwrap()).map(|b| b["callback_data"].as_str().unwrap()).collect();
    assert_eq!(data, vec!["e:2", "e:3"], "each merged card keeps its own buttons");
    assert!(!first.merged() && second.merged() && third.merged());
    assert_eq!(second.message_id(), third.message_id());
}

#[tokio::test(start_paused = true)]
async fn an_alert_goes_as_a_message_of_its_own_and_breaks_a_merge() {
    let h = harness_with(&[("TELEGRAM_CHAT_INTERVAL", "1.05")]);
    h.app.notifier.notify(ADMIN, &card("one", "e:1")).await;
    settle().await;
    h.app.notifier.notify(ADMIN, &card("two", "e:2")).await;
    let alert = h.app.notifier.alert(ADMIN, &card("which exchange?", "lx:1")).await;
    h.app.notifier.notify(ADMIN, &card("three", "e:3")).await;
    h.app.notifier.notify(ADMIN, &card("four", "e:4")).await;
    h.app.notifier.flush().await;
    // Its buttons are never mixed with another card's.
    assert_eq!(h.tg.sent_to(ADMIN), vec!["one", "two", "which exchange?", "three\n\nfour"]);
    assert!(alert.delivered() && !alert.merged());
}

#[tokio::test(start_paused = true)]
async fn a_merge_stops_before_telegrams_limits_and_edits_go_alone() {
    let h = harness_with(&[("TELEGRAM_CHAT_INTERVAL", "1.05")]);
    h.app.notifier.notify(ADMIN, &Card::text("first")).await;
    settle().await;
    let long = "x".repeat(2_500);
    h.app.notifier.notify(ADMIN, &Card::text(&long)).await;
    h.app.notifier.notify(ADMIN, &Card::text(&long)).await;
    h.app.notifier.edit(ADMIN, 1, &Card::text("edited")).await;
    h.app.notifier.notify(ADMIN, &Card::text("after")).await;
    h.app.notifier.flush().await;
    let sent = h.tg.sent_to(ADMIN);
    assert_eq!(sent.len(), 4, "first, then each long one alone (two would pass 3,900), then the one after the edit");
    assert!(sent.iter().all(|t| !t.contains("more update")), "nothing is cut");
    assert_eq!(h.tg.edits(), vec![(ADMIN, 1, "edited".to_string())]);
}

#[tokio::test(start_paused = true)]
async fn past_the_cap_the_oldest_queued_card_is_dropped() {
    let h = harness_with(&[("TELEGRAM_CHAT_INTERVAL", "1.05"), ("TELEGRAM_MAX_QUEUED", "2"), ("TELEGRAM_MAX_MERGE", "1")]);
    let handles = [
        h.app.notifier.notify(ADMIN, &Card::text("a")).await,
        h.app.notifier.notify(ADMIN, &Card::text("b")).await,
        h.app.notifier.notify(ADMIN, &Card::text("c")).await,
        h.app.notifier.notify(ADMIN, &Card::text("d")).await,
    ];
    h.app.notifier.flush().await;
    let sent = h.tg.sent_to(ADMIN);
    assert!(sent.contains(&"d".to_string()) && sent.len() < 4, "{sent:?}");
    assert!(handles.iter().any(|handle| handle.failed()), "a dropped card's handle says so");
}

/// A follower whose queue already holds a message, so the next card waits its turn.
async fn busy_follower(h: &Harness) {
    h.say(ADMIN, &format!("/track {WALLET} whale")).await;
    h.say(ADMIN, &format!("/link {WALLET_2} 1")).await;
    h.app.notifier.flush().await;
    h.tg.clear();
    h.app.notifier.notify(ADMIN, &Card::text("earlier news")).await;
    settle().await;
}

#[tokio::test(start_paused = true)]
async fn a_signal_card_that_grows_while_queued_goes_out_once_already_updated() {
    let h = harness_with(&[("TELEGRAM_CHAT_INTERVAL", "1.05"), ("TELEGRAM_MAX_MERGE", "1")]);
    busy_follower(&h).await;
    let first = h.rpc.put(&fixture("pump_buy"));
    h.app.process_signature(WALLET, &first, true, false).await;
    let second = h.rpc.put(&as_wallet("pump_buy", WALLET_2, "sigSecondWallet", T0 + 10));
    h.advance(10);
    h.app.process_signature(WALLET_2, &second, true, false).await;
    h.app.notifier.flush().await;
    settle().await;

    let cards: Vec<String> = h.tg.sent_to(ADMIN).into_iter().filter(|t| t.contains("BUY")).collect();
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert!(cards[0].contains("2 buys by 2 wallets"), "updated where it waited: {}", cards[0]);
    assert!(h.tg.edits().is_empty(), "nothing to edit afterwards");
    assert_eq!(h.store.signal_messages(1).await.unwrap().len(), 1, "its message id is kept once delivered");
    assert_eq!(h.app.health.snapshot().cards, 1);
}

#[tokio::test(start_paused = true)]
async fn a_signal_card_merged_with_other_news_is_updated_by_a_new_card() {
    let h = harness_with(&[("TELEGRAM_CHAT_INTERVAL", "1.05")]);
    busy_follower(&h).await;
    h.app.notifier.notify(ADMIN, &Card::text("more news")).await;
    let first = h.rpc.put(&fixture("pump_buy"));
    h.app.process_signature(WALLET, &first, true, false).await;
    h.app.notifier.flush().await;
    settle().await;
    let merged = h.tg.last_to(ADMIN);
    assert!(merged.starts_with("more news\n\n") && merged.contains("<b>BUY</b>"), "{merged}");

    let second = h.rpc.put(&as_wallet("pump_buy", WALLET_2, "sigSecondWallet", T0 + 10));
    h.advance(10);
    h.app.process_signature(WALLET_2, &second, true, false).await;
    h.app.notifier.flush().await;
    settle().await;
    assert!(h.tg.edits().is_empty(), "editing the merged message would erase the other news");
    let update = h.tg.last_to(ADMIN);
    assert!(update.starts_with("🟢 <b>BUY</b>") && update.contains("2 buys by 2 wallets"), "{update}");
}

// ---- the picture home ----

#[tokio::test(start_paused = true)]
async fn home_is_a_picture_and_screens_keep_it_as_they_change() {
    let h = harness_with(&[("CARDS", "on")]);
    h.say(ADMIN, "/start").await;
    let photo = calls(&h, "sendPhoto").pop().expect("home goes as a picture");
    assert!(photo["_file"]["png"].as_bool().unwrap() && photo["_file"]["bytes"].as_u64().unwrap() > 5_000);
    assert!(photo["caption"].as_str().unwrap().contains("Regnerus") && photo["parse_mode"] == "HTML");
    assert!(photo["reply_markup"]["inline_keyboard"].to_string().contains("m:forensics"));
    assert!(h.tg.sent_to(ADMIN).is_empty(), "no text copy of it");
    let home = *h.tg.photos.lock().iter().next().unwrap();

    let pressed_on_photo = |data: &str, message_id: i64| {
        serde_json::json!({ "update_id": 2, "callback_query": { "id": "cb", "from": { "id": ADMIN }, "data": data,
            "message": { "message_id": message_id, "chat": { "id": ADMIN, "type": "private" }, "photo": [{ "file_id": "x" }] } } })
    };
    // Home picture → a screen: the picture stays, its caption and buttons change.
    for screen in ["m:settings", "m:wallets", "m:tools"] {
        h.tg.clear();
        h.app.on_update(&pressed_on_photo(screen, home)).await;
        settle().await;
        let caption = calls(&h, "editMessageCaption").pop().unwrap_or_else(|| panic!("{screen} drawn on the picture"));
        assert_eq!(caption["message_id"], home);
        assert!(calls(&h, "deleteMessage").is_empty() && h.tg.sent_to(ADMIN).is_empty(), "{screen}: nothing deleted or sent");
    }
    // A question asked on the picture is answered there too: the typed value
    // replaces the caption, and the typed message goes.
    h.app.on_update(&pressed_on_photo("p:size", home)).await;
    settle().await;
    h.tg.clear();
    h.say(ADMIN, "0.2").await;
    let saved = calls(&h, "editMessageCaption").pop().expect("the answer lands on the picture");
    assert!(saved["caption"].as_str().unwrap().contains("Saved"), "{saved}");
    assert_eq!(calls(&h, "deleteMessage")[0]["message_id"], 10, "the typed answer");

    // A screen too long for a caption goes as text, in place of the picture.
    let help = regnerus::bot::cards::help_card(true);
    assert!(regnerus::bot::telegram::visible_len(&help.text) > regnerus::bot::telegram::CAPTION_LIMIT, "help is the long one");
    h.tg.clear();
    h.app.on_update(&pressed_on_photo("m:help", home)).await;
    settle().await;
    assert_eq!(calls(&h, "deleteMessage")[0]["message_id"], home);
    assert!(h.tg.last_to(ADMIN).contains("/track"));

    // Text → home: the picture is sent, then the text deleted.
    h.tg.clear();
    h.press(ADMIN, "m:home", 2).await;
    assert_eq!(calls(&h, "sendPhoto").len(), 1);
    assert_eq!(calls(&h, "deleteMessage")[0]["message_id"], 2);
    assert!(h.tg.edits().is_empty());

    // Picture → picture (Refresh): replaced in place.
    h.tg.clear();
    h.app.on_update(&pressed_on_photo("m:home", 3)).await;
    settle().await;
    let media = calls(&h, "editMessageMedia").pop().expect("refreshed in place");
    assert_eq!(media["message_id"], 3);
    assert!(media["media"].as_str().unwrap().contains("attach://card"));
    assert!(calls(&h, "deleteMessage").is_empty() && calls(&h, "sendPhoto").is_empty());
}

#[test]
fn a_caption_is_measured_as_telegram_counts_it() {
    use regnerus::bot::telegram::visible_len;
    assert_eq!(visible_len("<b>Hi</b> &amp; <a href=\"https://x.y/very/long\">you</a>"), 8);
    assert_eq!(visible_len("a &lt;b&gt; c"), 7);
    assert_eq!(visible_len("tom & jerry"), 11, "a bare ampersand is one character");
}

#[tokio::test(start_paused = true)]
async fn when_a_picture_cannot_go_the_text_home_does() {
    // CARDS=off keeps home as text.
    let off = harness_with(&[("CARDS", "off")]);
    off.say(ADMIN, "/start").await;
    assert!(calls(&off, "sendPhoto").is_empty());
    assert!(off.tg.last_to(ADMIN).contains("Regnerus"));

    // A transport that cannot upload: the text home is sent instead.
    struct TextOnly(std::sync::Arc<FakeTelegram>);
    #[async_trait::async_trait]
    impl regnerus::bot::telegram::TelegramCall for TextOnly {
        async fn call(&self, method: &str, payload: Value, long_poll: bool) -> regnerus::bot::telegram::TgReply {
            self.0.call(method, payload, long_poll).await
        }
    }
    let on = harness_with(&[("CARDS", "on")]);
    let shown = regnerus::bot::telegram::send_photo(&TextOnly(on.tg.clone()), ADMIN, vec![1, 2, 3], &Card::text("caption")).await;
    assert_eq!(shown, None, "the default upload refuses, so the caller falls back");
    // A caption past Telegram's 1024 characters is not tried as a picture at all.
    assert_eq!(regnerus::bot::telegram::send_photo(on.tg.as_ref(), ADMIN, vec![1], &Card::text("x".repeat(1_100))).await, None);
    assert!(calls(&on, "sendPhoto").is_empty());
}

// ---- questions that expire ----

#[tokio::test(start_paused = true)]
async fn an_unanswered_question_times_out_and_its_screen_comes_back() {
    let h = harness_with(&[("PROMPT_TTL_SECONDS", "300")]);
    h.press(ADMIN, "p:size", 5).await;
    assert!(h.tg.edits().last().unwrap().2.contains("Size per copy"));
    h.tg.clear();
    tokio::time::sleep(Duration::from_secs(301)).await;
    settle().await;
    let back = h.tg.edits().pop().expect("the screen is put back");
    assert!(back.1 == 5 && back.2.starts_with("⌛ That question timed out.") && back.2.contains("Copy settings"), "{back:?}");
    assert!(h.say(ADMIN, "0.3").await[0].contains("Paste a Solana wallet"), "the question is gone");
    assert_eq!(h.app.trade_settings(ADMIN).await.size_lamports, 50_000_000);
}

#[tokio::test(start_paused = true)]
async fn an_answer_in_time_is_taken_and_a_late_one_is_ordinary_text() {
    let h = harness_with(&[("PROMPT_TTL_SECONDS", "300")]);
    h.press(ADMIN, "p:size", 5).await;
    h.advance(120);
    h.say(ADMIN, "0.2").await;
    assert_eq!(h.app.trade_settings(ADMIN).await.size_lamports, 200_000_000);

    // The app's clock says it is late even if no timer fired.
    h.press(ADMIN, "p:size", 5).await;
    h.advance(301);
    assert!(h.say(ADMIN, "0.9").await[0].contains("Paste a Solana wallet"));
    assert_eq!(h.app.trade_settings(ADMIN).await.size_lamports, 200_000_000);
}

// ---- notices that remove themselves ----

#[tokio::test(start_paused = true)]
async fn a_short_notice_goes_at_the_next_message_or_after_its_time() {
    let h = harness_with(&[("EPHEMERAL_TTL_SECONDS", "120")]);
    h.say(ADMIN, "/track").await; // a usage line
    let usage_id = calls(&h, "sendMessage").len() as i64;
    h.say(ADMIN, "/help").await; // a lasting reply
    assert_eq!(calls(&h, "deleteMessage").iter().map(|p| p["message_id"].as_i64().unwrap()).collect::<Vec<_>>(), vec![usage_id], "the next message took it away");

    h.tg.clear();
    h.say(ADMIN, "/nonsense").await;
    tokio::time::sleep(Duration::from_secs(121)).await;
    settle().await;
    assert_eq!(calls(&h, "deleteMessage").len(), 1, "its own time took it away");

    // Lasting replies stay.
    h.tg.clear();
    h.say(ADMIN, "/settings").await;
    h.press(ADMIN, "m:home", 99).await;
    tokio::time::sleep(Duration::from_secs(121)).await;
    settle().await;
    assert!(calls(&h, "deleteMessage").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_button_clears_the_notices_too() {
    let h = harness();
    h.say(ADMIN, "gm").await;
    h.tg.clear();
    h.press(ADMIN, "m:home", 7).await;
    assert_eq!(calls(&h, "deleteMessage").len(), 1);
}
