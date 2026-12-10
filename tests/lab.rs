//! The lab: the bot's own forensics run against the real chain on one
//! wallet, with nothing sent anywhere. The real RPC behind a disk cache (a
//! second run costs nothing), an in-memory store, a fake Telegram that
//! keeps every card. It pastes the wallet as an admin would, runs the job
//! queue until it is quiet, prints every screen, and says which of the
//! wallets it was told to expect it found.
//!
//! Ignored by default; it needs the network and `.env` with `SOLANA_RPC_URL`:
//!
//!   LAB_WALLET=ADDRESS cargo test --test lab -- --ignored --nocapture
//!
//! `LAB_EXPECT=a,b,c` lists wallets it should come to (linked or to check),
//! `LAB_DEPOSITS=a,b` the deposit addresses, `LAB_ASK="question"` asks the
//! brain at the end (needs `UL_BASE_URL` and `UL_API_KEY`), `LAB_CACHE` is
//! the cache folder (default `target/lab-cache`), `LAB_ROUNDS` how long to
//! keep running the queue (each round moves the clock two minutes),
//! `LAB_RPM` the RPC requests a minute it may make (default 480).

mod common;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use async_trait::async_trait;
use common::{FakeTelegram, message, settle};
use regnerus::app::App;
use regnerus::brain::{ChatModel, OpenAiChat};
use regnerus::chain::solana::labels::LabelBook;
use regnerus::chain::solana::rpc::{ChainRpc, RpcError, SignatureInfo, SolanaRpc};
use regnerus::config::{Settings, load_dotenv};
use regnerus::model::*;
use regnerus::obs::budget::{Budget, BudgetConfig, Lane};
use regnerus::store::Store;
use regnerus::store::memory::MemoryStore;
use serde_json::{Value, json};

const ADMIN: i64 = 1;

/// The real node, with every answer kept on disk.
struct CachedRpc {
    inner: SolanaRpc,
    dir: PathBuf,
    hits: AtomicU64,
    misses: AtomicU64,
}

fn fnv(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

impl CachedRpc {
    fn read(&self, folder: &str, name: &str) -> Option<Value> {
        let text = std::fs::read_to_string(self.dir.join(folder).join(format!("{name}.json"))).ok()?;
        let value = serde_json::from_str(&text).ok()?;
        self.hits.fetch_add(1, Ordering::Relaxed);
        Some(value)
    }

    fn write(&self, folder: &str, name: &str, value: &Value) {
        self.misses.fetch_add(1, Ordering::Relaxed);
        let dir = self.dir.join(folder);
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join(format!("{name}.json")), value.to_string());
    }
}

#[async_trait]
impl ChainRpc for CachedRpc {
    async fn get_transaction(&self, signature: &str, lane: Lane) -> Result<Option<Value>, RpcError> {
        if let Some(found) = self.read("tx", signature).filter(|v| !v.is_null()) {
            return Ok(Some(found));
        }
        let got = self.inner.get_transaction(signature, lane).await?;
        if let Some(tx) = &got {
            self.write("tx", signature, tx);
        }
        Ok(got)
    }

    async fn get_signatures(&self, address: &str, until: Option<&str>, limit: usize, lane: Lane) -> Result<Vec<SignatureInfo>, RpcError> {
        let name = format!("{address}-{}-{limit}", until.map(|u| &u[..u.len().min(12)]).unwrap_or("x"));
        let rows = match self.read("list", &name) {
            Some(rows) => rows,
            None => {
                let rows = self.inner.get_signatures(address, until, limit, lane).await?;
                let rows = json!(rows.iter().map(|r| json!({ "signature": r.signature, "slot": r.slot, "failed": r.failed, "blockTime": r.block_time })).collect::<Vec<_>>());
                self.write("list", &name, &rows);
                rows
            }
        };
        Ok(rows
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| SignatureInfo {
                signature: r["signature"].as_str().unwrap_or("").to_string(),
                slot: r["slot"].as_u64().unwrap_or(0),
                failed: r["failed"].as_bool().unwrap_or(false),
                block_time: r["blockTime"].as_i64(),
            })
            .collect())
    }

    async fn raw(&self, method: &str, params: Value, lane: Lane) -> Result<Value, RpcError> {
        let name = format!("{method}-{}", fnv(&params.to_string()));
        if let Some(found) = self.read("raw", &name) {
            return Ok(found);
        }
        let got = self.inner.raw(method, params, lane).await?;
        self.write("raw", &name, &got);
        Ok(got)
    }
}

fn plain(html: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in html.chars() {
        match c {
            '<' => tag = true,
            '>' => tag = false,
            c if !tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// Presses a button on a message of the admin's and returns what the message became.
async fn press(app: &Arc<App>, tg: &FakeTelegram, data: &str, message_id: i64) -> String {
    let before = tg.edits().len();
    app.on_update(
        &json!({ "update_id": 1, "callback_query": { "id": "cb", "from": { "id": ADMIN }, "data": data, "message": { "message_id": message_id, "chat": { "id": ADMIN, "type": "private" } } } }),
    )
    .await;
    settle().await;
    tg.edits().into_iter().skip(before).filter(|(_, id, _)| *id == message_id).map(|(_, _, text)| text).next_back().unwrap_or_else(|| "(the button changed nothing)".to_string())
}

fn list_env(name: &str) -> Vec<String> {
    std::env::var(name).unwrap_or_default().split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the network and an RPC key"]
async fn the_bot_investigates_a_real_wallet() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut env: HashMap<String, String> = load_dotenv(".env");
    env.extend(std::env::vars());
    for (key, value) in [("ADMIN_IDS", "1"), ("TELEGRAM_CHAT_INTERVAL", "0"), ("CARDS", "off"), ("PROMPT_TTL_SECONDS", "0"), ("EPHEMERAL_TTL_SECONDS", "0"), ("DRY_RUN", "true")] {
        env.insert(key.into(), value.into());
    }
    let settings = Settings::from_lookup(&|name| env.get(name).cloned());
    let Ok(wallet) = std::env::var("LAB_WALLET") else {
        println!("Set LAB_WALLET to the wallet to investigate.");
        return;
    };
    let rounds: usize = std::env::var("LAB_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(40);
    let per_min: f64 = std::env::var("LAB_RPM").ok().and_then(|v| v.parse().ok()).unwrap_or(480.0);
    let cache = PathBuf::from(std::env::var("LAB_CACHE").unwrap_or_else(|_| "target/lab-cache".into()));

    let now = Arc::new(AtomicI64::new(regnerus::util::system_clock()()));
    let clock_now = now.clone();
    let clock: regnerus::util::Clock = Arc::new(move || clock_now.load(Ordering::Relaxed));
    let budget = Arc::new(Budget::new(BudgetConfig { requests_per_min: per_min, burst: 40.0, daily_credits: 1_000_000, forensics_share: 0.5 }, clock.clone()));
    let node = SolanaRpc::new(&settings.solana_rpc_url, settings.commitment, budget.clone()).unwrap().with_fallback(&settings.solana_fallback_rpc_url);
    let rpc = Arc::new(CachedRpc { inner: node, dir: cache, hits: AtomicU64::new(0), misses: AtomicU64::new(0) });
    let store = Arc::new(MemoryStore::new());
    let tg = Arc::new(FakeTelegram::default());
    let brain_ready = !settings.brain_url.is_empty() && !settings.brain_api_key.is_empty();
    let brain: Option<Arc<dyn ChatModel>> =
        brain_ready.then(|| Arc::new(OpenAiChat::new(&settings.brain_url, &settings.brain_api_key, &settings.brain_model).unwrap().with_max_tokens(settings.brain_max_tokens)) as Arc<dyn ChatModel>);
    let app = App::new(settings, store.clone(), rpc.clone(), tg.clone(), Arc::new(LabelBook::seeded()), budget.clone(), clock.clone(), "lab".into());
    if let Some(brain) = brain {
        app.set_brain(brain);
    }
    store.upsert_account(ADMIN, "admin", true, clock()).await.unwrap();
    let admin = store.account(ADMIN).await.unwrap().unwrap();

    // The paste, as a user makes it.
    let started = std::time::Instant::now();
    app.on_update(&message(ADMIN, &wallet)).await;
    settle().await;
    println!("\n===== THE PASTE GOT =====\n{}", plain(&tg.last_to(ADMIN)));

    // The queue, until it has been quiet for three rounds.
    let (mut ran, mut quiet) = (0, 0);
    let mut said = std::time::Instant::now();
    for round in 0..rounds {
        let mut pass = 0;
        loop {
            let did = app.drain_jobs(10).await;
            settle().await;
            if did == 0 {
                break;
            }
            pass += did;
            if said.elapsed().as_secs() >= 60 {
                said = std::time::Instant::now();
                let linked = store.wallets_of(1).await.unwrap().iter().filter(|w| w.state == WalletState::Linked).count();
                println!("  … round {round}: {} jobs, {} credits, {linked} wallets linked, {:.0}s", ran + pass, budget.snapshot().total(), started.elapsed().as_secs_f64());
            }
        }
        ran += pass;
        quiet = if pass == 0 { quiet + 1 } else { 0 };
        if pass > 0 {
            println!("round {round}: {pass} jobs, {} credits so far, {:.0}s", budget.snapshot().total(), started.elapsed().as_secs_f64());
        }
        if quiet >= 3 {
            break;
        }
        now.fetch_add(120, Ordering::Relaxed);
    }
    let spent = budget.snapshot();
    println!(
        "\n===== RAN {ran} jobs in {:.0}s: {} credits ({} forensics), cache {} hits / {} misses =====",
        started.elapsed().as_secs_f64(),
        spent.total(),
        spent.spent[2],
        rpc.hits.load(Ordering::Relaxed),
        rpc.misses.load(Ordering::Relaxed)
    );

    // Everything the admin was sent, as it stands after the edits.
    let mut texts: Vec<(i64, String)> = Vec::new();
    for (i, text) in tg.sent_to(ADMIN).into_iter().enumerate() {
        texts.push((i as i64 + 1, text));
    }
    for (_, id, text) in tg.edits() {
        if let Some(slot) = texts.iter_mut().find(|(m, _)| *m == id) {
            slot.1 = text;
        }
    }
    for (id, text) in &texts {
        println!("\n===== MESSAGE {id} =====\n{}", plain(text));
    }

    // The case, from the store.
    let Some(root) = store.wallet(&wallet).await.unwrap() else {
        println!("the wallet was not tracked");
        return;
    };
    let entity = root.entity_id.unwrap();
    let wallets = store.wallets_of(entity).await.unwrap();
    println!("\n===== WALLETS OF E#{entity} =====");
    for w in &wallets {
        let kinds: Vec<String> = store.evidence_of_wallet(&w.address).await.unwrap().into_iter().filter(|e| e.entity_id == entity && !e.voided).map(|e| format!("{}({})", e.kind, e.points)).collect();
        println!("{:<44} {:<9} {:>3}  {}", w.address, w.state.as_str(), w.score, kinds.join(" "));
    }
    println!("\n===== HISTORIES READ =====");
    for ledger in app.ledgers_of(entity).await {
        println!("{:<44} {:>5} read of {:>5} listed  {}  {} counterparties", ledger.wallet, ledger.read, ledger.listed, if ledger.whole { "all of it " } else { "newest part" }, ledger.parties.len());
    }
    for service in app.one_times_of(entity).await {
        println!("one-time addresses: {} of them passed to {}", service.count, service.service);
    }
    println!("\n===== DEPOSIT ADDRESSES =====");
    let deposits = store.deposits_of(entity).await.unwrap();
    for d in &deposits {
        println!("{:<44} {:<12} {:<10} senders {}", d.address, d.exchange, d.status.as_str(), d.senders);
    }

    // The screens a user would open.
    let anchor = 1;
    for (title, data) in [
        ("TRADER PAGE", format!("ev:{entity}")),
        ("MONEY IN AND OUT", format!("mt:{entity}")),
        ("MONEY: ITS OWN WALLETS", format!("mt:{entity}:o")),
        ("MONEY: EXCHANGES", format!("mt:{entity}:x")),
        ("MONEY: BOTH WAYS", format!("mt:{entity}:b")),
        ("MONEY: PAID OUT ONLY, PAGE 2", format!("mt:{entity}:p:2")),
        ("TO CHECK", format!("tc:{entity}")),
        ("TO CHECK, PAGE 2", format!("tc:{entity}:2")),
        ("LINKED WALLETS", format!("lw:{entity}")),
        ("CASH-OUTS", format!("xc:{entity}")),
    ] {
        println!("\n===== {title} ({data}) =====\n{}", plain(&press(&app, &tg, &data, anchor).await));
    }
    for d in deposits.iter().filter(|d| d.status != DepositStatus::Rejected).take(6) {
        let data = format!("dp:{}:v:e{entity}", d.address);
        println!("\n===== DEPOSIT {} =====\n{}", d.address, plain(&press(&app, &tg, &data, anchor).await));
    }

    // The score against what was expected.
    let expect = list_env("LAB_EXPECT");
    if !expect.is_empty() {
        let mut found = 0;
        println!("\n===== EXPECTED WALLETS =====");
        for address in &expect {
            let state = wallets.iter().find(|w| &w.address == address).map(|w| w.state);
            let hit = matches!(state, Some(WalletState::Linked | WalletState::Candidate));
            found += hit as usize;
            println!("{} {address} {}", if hit { "FOUND " } else { "MISSED" }, state.map(|s| s.as_str()).unwrap_or("unknown"));
        }
        println!("{found} of {} wallets found", expect.len());
    }
    let expect = list_env("LAB_DEPOSITS");
    if !expect.is_empty() {
        let mut found = 0;
        println!("\n===== EXPECTED DEPOSIT ADDRESSES =====");
        for address in &expect {
            let hit = deposits.iter().find(|d| &d.address == address);
            found += hit.is_some() as usize;
            println!("{} {address} {}", if hit.is_some() { "FOUND " } else { "MISSED" }, hit.map(|d| format!("{} {}", d.exchange, d.status.as_str())).unwrap_or_default());
        }
        println!("{found} of {} deposit addresses found", expect.len());
    }

    if let Ok(question) = std::env::var("LAB_ASK") {
        let question = if question.trim().is_empty() { format!("Which wallets belong to the same trader as {wallet}, and which exchanges does it use? Addresses and amounts.") } else { question };
        let asked = std::time::Instant::now();
        let answer = app.ask_brain(&admin, &question).await;
        println!("\n===== THE BRAIN, after {:.0}s =====\nQ: {question}\n\n{answer}", asked.elapsed().as_secs_f64());
    }
}
