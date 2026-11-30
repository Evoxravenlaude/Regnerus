//! The Wallets section: create, import (the pasted key is deleted from
//! the chat), switch, rename, export (a message that
//! deletes itself), remove (typed `delete`, key deleted from the secrets
//! manager) and withdraw (a signed System transfer, checked byte by byte).

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use regnerus::bot::wallets::{EXPORT_SECONDS, WalletBook, looks_like_secret};
use regnerus::store::Store;
use regnerus::trade::sign::{Keypair, decode_base64};
use serde_json::json;

const BLOCKHASH: &str = OTHER;
const DEST: &str = WALLET_2;

/// A friend with a key store that can keep keys.
async fn friend() -> (Harness, Arc<FakeKeys>) {
    let h = harness();
    h.store.upsert_account(FRIEND, "friend", false, T0).await.unwrap();
    let keys = Arc::new(FakeKeys { can_store: true, ..FakeKeys::default() });
    h.app.set_keys(keys.clone());
    (h, keys)
}

async fn book(h: &Harness) -> WalletBook {
    serde_json::from_value(h.store.doc("wallets", &FRIEND.to_string()).await.unwrap().unwrap()).unwrap()
}

fn set_balance(h: &Harness, address: &str, lamports: u64) {
    h.rpc.raw.lock().insert(format!("getBalance:{address}"), json!({ "value": lamports }));
}

/// The text of the last edit, the panel or step a button drew in place.
fn last_edit(h: &Harness) -> String {
    h.tg.edits().last().map(|(_, _, text)| text.clone()).unwrap_or_default()
}

/// Types an answer to the step on screen: it replaces that card in place.
async fn answer(h: &Harness, user: i64, text: &str) -> String {
    assert!(h.say(user, text).await.is_empty(), "an answer edits the question's card; nothing new is sent");
    last_edit(h)
}

fn deleted(h: &Harness) -> Vec<i64> {
    h.tg.of("deleteMessage").iter().map(|p| p["message_id"].as_i64().unwrap()).collect()
}

#[test]
fn only_a_full_private_key_reads_as_one() {
    let key = Keypair::generate().unwrap();
    assert!(looks_like_secret(&key.secret_base58()));
    assert!(looks_like_secret(&format!("{:?}", bs58::decode(key.secret_base58()).into_vec().unwrap())));
    assert!(!looks_like_secret(&key.address()), "an address is not a key");
    assert!(!looks_like_secret("hello there"));
}

#[tokio::test(start_paused = true)]
async fn the_home_screen_opens_wallets_and_wallets_leads_back_home() {
    let (h, _) = friend().await;
    h.say(FRIEND, "/start").await;
    assert!(h.tg.last_buttons(FRIEND).iter().any(|(text, data)| text == "👛 Wallets" && data == "m:wallets"));
    h.press(FRIEND, "m:wallets", 5).await;
    assert!(last_edit(&h).contains("No trading wallet yet"), "{}", last_edit(&h));
    let edit = h.tg.of("editMessageText").last().cloned().unwrap();
    let rows = edit["reply_markup"]["inline_keyboard"].as_array().unwrap().clone();
    assert_eq!(rows[0][0]["callback_data"], "wl:create");
    assert_eq!(rows.last().unwrap()[0]["callback_data"], "m:home", "every screen has a way back");
    // /wallets typed draws the same panel.
    assert!(h.say(FRIEND, "/wallets").await[0].contains("No trading wallet yet"));
}

#[tokio::test(start_paused = true)]
async fn create_then_import_a_second_wallet_whose_pasted_key_is_deleted_at_once() {
    let (h, keys) = friend().await;
    h.press(FRIEND, "wl:panel", 5).await;
    assert!(last_edit(&h).contains("No trading wallet yet"));

    h.press(FRIEND, "wl:create", 5).await;
    let first = book(&h).await.wallets[0].clone();
    assert_eq!((first.name.as_str(), first.secret_ref.clone()), ("W1", format!("REGNERUS_WALLET_{FRIEND}")));
    assert!(last_edit(&h).contains("W1</b> made") && last_edit(&h).contains(&first.address));
    assert!(!last_edit(&h).contains(keys.secrets.lock().values().next().unwrap()), "the key is never shown on creation");
    assert_eq!(h.app.trading_wallet(FRIEND).await.unwrap().address, first.address, "the first wallet is the active one");

    // Import: the next message is the key, deleted from the chat before anything else.
    h.press(FRIEND, "wl:import", 5).await;
    assert!(last_edit(&h).contains("Send its private key"));
    assert!(answer(&h, FRIEND, "not a key").await.contains("That is not a private key"));
    let theirs = Keypair::generate().unwrap();
    h.tg.clear();
    let reply = answer(&h, FRIEND, &theirs.secret_base58()).await;
    assert_eq!(deleted(&h), vec![10], "the message holding the key, once");
    assert!(reply.contains("Imported as <b>W2</b>") && !reply.contains(&theirs.secret_base58()), "{reply}");
    let book = book(&h).await;
    assert_eq!(book.wallets.len(), 2);
    assert_eq!(book.active.as_deref(), Some(first.address.as_str()), "importing does not switch");
    assert_eq!(keys.secrets.lock().get(&format!("REGNERUS_WALLET_{FRIEND}_2")).cloned(), Some(theirs.secret_base58()));

    // The same key again, and the same wallet for someone else.
    h.press(FRIEND, "wl:import", 5).await;
    assert!(answer(&h, FRIEND, &theirs.secret_base58()).await.contains("already one of your wallets"));
    h.store.upsert_account(STRANGER, "s", false, T0).await.unwrap();
    h.press(STRANGER, "wl:import", 5).await;
    assert!(answer(&h, STRANGER, &theirs.secret_base58()).await.contains("belongs to another user"));
}

#[tokio::test(start_paused = true)]
async fn a_private_key_sent_unasked_is_deleted_and_not_used() {
    let (h, keys) = friend().await;
    let reply = h.say(FRIEND, &Keypair::generate().unwrap().secret_base58()).await.remove(0);
    assert_eq!(deleted(&h), vec![10]);
    assert!(reply.contains("I deleted it from the chat"), "{reply}");
    assert!(keys.secrets.lock().is_empty() && h.store.doc("wallets", &FRIEND.to_string()).await.unwrap().is_none());
}

#[tokio::test(start_paused = true)]
async fn switch_and_rename_change_the_wallet_copies_trade_from() {
    let (h, _) = friend().await;
    h.press(FRIEND, "wl:create", 5).await;
    h.press(FRIEND, "wl:create", 5).await;
    let second = book(&h).await.wallets[1].address.clone();

    h.press(FRIEND, "wl:pick:use", 5).await;
    let choices: Vec<String> =
        h.tg.of("editMessageText").last().unwrap()["reply_markup"]["inline_keyboard"].as_array().unwrap().iter().map(|r| r[0]["callback_data"].as_str().unwrap().to_string()).collect();
    assert!(choices.contains(&format!("wl:use:{second}")), "{choices:?}");
    h.press(FRIEND, &format!("wl:use:{second}"), 5).await;
    assert_eq!(h.app.trading_wallet(FRIEND).await.unwrap().address, second, "the engine's wallet follows the active one");
    assert!(h.tg.toasts().iter().any(|t| t == "W2 is active now."));

    h.press(FRIEND, &format!("wl:ren:{second}"), 5).await;
    h.say(FRIEND, "  Sniper  ").await;
    assert_eq!(book(&h).await.wallets[1].name, "Sniper");
    // A command abandons a step that was waiting for text.
    h.press(FRIEND, &format!("wl:ren:{second}"), 5).await;
    h.say(FRIEND, "/settings").await;
    h.say(FRIEND, "Other").await;
    assert_eq!(book(&h).await.wallets[1].name, "Sniper");
}

#[tokio::test(start_paused = true)]
async fn an_exported_key_arrives_hidden_and_deletes_itself() {
    let (h, keys) = friend().await;
    h.press(FRIEND, "wl:create", 5).await;
    let wallet = book(&h).await.wallets[0].clone();
    let secret = keys.secrets.lock().get(&wallet.secret_ref).cloned().unwrap();
    h.tg.clear();
    h.press(FRIEND, &format!("wl:exp:{}", wallet.address), 5).await;
    let sent = h.tg.of("sendMessage");
    assert_eq!(sent.len(), 1);
    let text = sent[0]["text"].as_str().unwrap();
    assert!(text.contains(&format!("<tg-spoiler><code>{secret}</code></tg-spoiler>")), "{text}");
    assert!(book(&h).await.wallets[0].exported);
    assert!(deleted(&h).is_empty());
    tokio::time::sleep(Duration::from_secs(EXPORT_SECONDS + 1)).await;
    settle().await;
    assert_eq!(deleted(&h).len(), 1, "gone after {EXPORT_SECONDS} seconds");
}

#[tokio::test(start_paused = true)]
async fn remove_asks_for_delete_and_never_loses_a_funded_key_nobody_has() {
    let (h, keys) = friend().await;
    h.press(FRIEND, "wl:create", 5).await;
    let made = book(&h).await.wallets[0].clone();
    set_balance(&h, &made.address, 2_000_000_000);
    h.press(FRIEND, &format!("wl:rm:{}", made.address), 5).await;
    assert!(last_edit(&h).contains("exists only in the secrets manager"), "{}", last_edit(&h));
    assert!(keys.secrets.lock().contains_key(&made.secret_ref));

    // An imported wallet goes even with money in it, after a warning and a typed "delete".
    let theirs = Keypair::generate().unwrap();
    h.press(FRIEND, "wl:import", 5).await;
    answer(&h, FRIEND, &theirs.secret_base58()).await;
    set_balance(&h, &theirs.address(), 700_000_000);
    h.press(FRIEND, &format!("wl:rm:{}", theirs.address()), 5).await;
    assert!(last_edit(&h).contains("still holds <b>0.7 SOL</b>") && last_edit(&h).contains("Type <code>delete</code>"), "{}", last_edit(&h));
    assert!(answer(&h, FRIEND, "yes").await.contains("Not removed"));
    let gone = answer(&h, FRIEND, "DELETE").await;
    assert!(gone.contains("removed"), "{gone}");
    assert!(!keys.secrets.lock().contains_key(&format!("REGNERUS_WALLET_{FRIEND}_2")), "the key is deleted from the secrets manager");
    assert_eq!(book(&h).await.wallets.len(), 1);

    // Once its key was exported, the bot's own wallet can go too, and the next one takes over.
    h.press(FRIEND, "wl:create", 5).await;
    h.press(FRIEND, &format!("wl:exp:{}", made.address), 5).await;
    h.press(FRIEND, &format!("wl:rm:{}", made.address), 5).await;
    h.say(FRIEND, "delete").await;
    let book = book(&h).await;
    assert_eq!(book.wallets.len(), 1);
    assert_eq!(h.app.trading_wallet(FRIEND).await.unwrap().address, book.wallets[0].address, "the remaining wallet is active");
}

#[tokio::test(start_paused = true)]
async fn withdraw_sends_one_signed_transfer_of_the_confirmed_amount() {
    let (h, keys) = friend().await;
    h.press(FRIEND, "wl:create", 5).await;
    let wallet = book(&h).await.wallets[0].clone();
    let key = Keypair::from_secret(&keys.secrets.lock()[&wallet.secret_ref]).unwrap();
    set_balance(&h, &wallet.address, 2_000_000_000);
    set_balance(&h, DEST, 1);
    h.rpc.raw.lock().insert("getLatestBlockhash".into(), json!({ "value": { "blockhash": BLOCKHASH, "lastValidBlockHeight": 1 } }));
    h.rpc.raw.lock().insert("sendTransaction".into(), json!("ok"));
    h.rpc.raw.lock().insert("getSignatureStatuses".into(), json!({ "value": [{ "confirmationStatus": "confirmed", "err": null }] }));

    h.press(FRIEND, "wl:withdraw", 5).await;
    assert!(answer(&h, FRIEND, "nowhere").await.contains("not a Solana address"));
    assert!(answer(&h, FRIEND, &wallet.address).await.contains("the wallet itself"));
    assert!(answer(&h, FRIEND, DEST).await.contains("How much?"));
    assert!(answer(&h, FRIEND, "1.9999").await.contains("below the"), "leaving dust behind is refused");
    assert!(answer(&h, FRIEND, "5").await.contains("does not fit"));
    let confirm = answer(&h, FRIEND, "0.5 sol").await;
    assert!(confirm.contains("Confirm withdrawal") && confirm.contains("0.5 SOL"), "{confirm}");
    assert!(!h.rpc.calls.lock().iter().any(|c| c.contains("sendTransaction")), "nothing moves before the press");

    h.press(FRIEND, "wl:wdgo", 7).await;
    assert!(last_edit(&h).contains("Confirmed"), "{}", last_edit(&h));
    let sends: Vec<String> = h.rpc.calls.lock().iter().filter(|c| c.starts_with("raw:sendTransaction:")).cloned().collect();
    assert_eq!(sends.len(), 1);
    let bytes = decode_base64(sends[0].split(':').nth(2).unwrap()).unwrap();
    // [1 signature][64 bytes][header 1 0 1][3 keys][blockhash][1 ix: program 2, accounts 0 1, 12 bytes data]
    let message = &bytes[65..];
    assert_eq!(&message[..4], &[1, 0, 1, 3]);
    assert_eq!(bs58::encode(&message[4..36]).into_string(), wallet.address);
    assert_eq!(bs58::encode(&message[36..68]).into_string(), DEST);
    assert_eq!(bs58::encode(&message[100..132]).into_string(), BLOCKHASH);
    assert_eq!(&message[132..138], &[1, 2, 2, 0, 1, 12]);
    assert_eq!(u32::from_le_bytes(message[138..142].try_into().unwrap()), 2, "System Program Transfer");
    assert_eq!(u64::from_le_bytes(message[142..150].try_into().unwrap()), 500_000_000);
    let signature = Signature::from_bytes(&bytes[1..65].try_into().unwrap());
    VerifyingKey::from_bytes(&key.public_bytes()).unwrap().verify(message, &signature).expect("signed by the wallet");

    // A second press sends nothing.
    h.press(FRIEND, "wl:wdgo", 7).await;
    assert!(last_edit(&h).contains("expired or was already sent"));
    assert_eq!(h.rpc.calls.lock().iter().filter(|c| c.starts_with("raw:sendTransaction:")).count(), 1);

    // Max sends everything but the fee.
    h.press(FRIEND, "wl:withdraw", 5).await;
    answer(&h, FRIEND, DEST).await;
    h.press(FRIEND, "wl:wdmax", 5).await;
    assert!(last_edit(&h).contains("1.999995 SOL"), "{}", last_edit(&h));
}
