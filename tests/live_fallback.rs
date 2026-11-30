//! The fallback provider for real: the main RPC is a dead address, so both
//! the HTTP calls and the stream must come through the fallback. Ignored by
//! default; it needs the network and a provider key:
//!
//!   SOLANA_FALLBACK_RPC_URL=https://... SOLANA_FALLBACK_WS_URL=wss://... \
//!     cargo test --test live_fallback -- --ignored --nocapture

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use regnerus::chain::solana::rpc::{ChainRpc, Commitment, SolanaRpc};
use regnerus::chain::solana::stream::{AddressSource, StreamConfig, StreamMsg, run_stream};
use regnerus::obs::budget::{Budget, BudgetConfig, Lane};
use regnerus::obs::health::Health;
use regnerus::util::system_clock;
use tokio::sync::{Notify, mpsc, watch};

/// The pump.fun program: busy enough that a transaction mentions it every few seconds.
const BUSY: &str = "6EF8rrecthR5Dkzon8Nwu78hRvfCKubJ14M5uBEwF6P";

struct Busy;

#[async_trait]
impl AddressSource for Busy {
    async fn addresses(&self) -> Vec<String> {
        vec![BUSY.to_string()]
    }
}

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"))
}

#[tokio::test]
#[ignore = "needs the network and SOLANA_FALLBACK_RPC_URL / SOLANA_FALLBACK_WS_URL"]
async fn with_the_main_provider_down_the_fallback_carries_the_stream_and_the_calls() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (http, ws) = (env("SOLANA_FALLBACK_RPC_URL"), env("SOLANA_FALLBACK_WS_URL"));
    let health = Arc::new(Health::new(system_clock()()));
    let (events_in, mut events) = mpsc::channel(64);
    let (stop, stopped) = watch::channel(false);
    let stream = tokio::spawn(run_stream(
        StreamConfig { ws_url: "ws://127.0.0.1:9/main-is-down".into(), fallback_ws_url: ws, commitment: "confirmed".into() },
        Arc::new(Busy),
        events_in,
        health.clone(),
        system_clock(),
        Arc::new(Notify::new()),
        stopped,
    ));
    let mut signature = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while signature.is_none() {
        match tokio::time::timeout_at(deadline, events.recv()).await.expect("an event within a minute").unwrap() {
            StreamMsg::Connected { wallets } => println!("CONNECTED to the fallback, {wallets} watched, on_fallback={}", health.snapshot().on_fallback),
            StreamMsg::Tx { signature: s, .. } => signature = Some(s),
        }
    }
    assert!(health.snapshot().on_fallback);
    let signature = signature.unwrap();
    println!("EVENT {signature}");

    let budget = Arc::new(Budget::new(BudgetConfig::default(), system_clock()));
    let rpc = SolanaRpc::new("http://127.0.0.1:9/main-is-down", Commitment::Confirmed, budget).unwrap().with_fallback(&http);
    // A just-streamed transaction can take a moment to be served over HTTP.
    let mut tx = None;
    for _ in 0..10 {
        tx = rpc.get_transaction(&signature, Lane::Watch).await.expect("the fallback answers");
        if tx.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let tx = tx.expect("the transaction, read through the fallback");
    println!("FETCHED slot {} version {} on_fallback={}", tx["slot"], tx["version"], rpc.on_fallback());
    assert!(rpc.on_fallback());
    // Nothing reads the busy stream any more: dropping the receiver ends it.
    drop(events);
    stop.send(true).unwrap();
    let _ = stream.await;
}
