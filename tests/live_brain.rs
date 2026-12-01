//! The brain for real: the configured model, the configured RPC, an
//! in-memory store. Ignored by default; it needs the network, `.env` with
//! `SOLANA_RPC_URL`, `UL_BASE_URL` and `UL_API_KEY`, and spends a few RPC
//! credits and model tokens:
//!
//!   LIVE_WALLET=ADDRESS cargo test --test live_brain -- --ignored --nocapture

mod common;

use std::collections::HashMap;
use std::sync::Arc;

use common::FakeTelegram;
use regnerus::app::App;
use regnerus::brain::{ChatModel, OpenAiChat};
use regnerus::chain::solana::labels::LabelBook;
use regnerus::chain::solana::rpc::SolanaRpc;
use regnerus::config::{Settings, load_dotenv};
use regnerus::obs::budget::{Budget, BudgetConfig};
use regnerus::store::Store;
use regnerus::store::memory::MemoryStore;
use regnerus::util::system_clock;
use serde_json::Value;

/// Prints each step: the tools the model asked for, or that it answered.
struct Traced(Arc<dyn ChatModel>);

#[async_trait::async_trait]
impl ChatModel for Traced {
    async fn chat(&self, messages: &[Value], tools: &[Value]) -> Result<Value, String> {
        let started = std::time::Instant::now();
        let reply = self.0.chat(messages, tools).await;
        let what = match &reply {
            Ok(m) => match m.get("tool_calls").and_then(Value::as_array) {
                Some(calls) if !calls.is_empty() => {
                    calls.iter().map(|c| format!("{}({})", c["function"]["name"].as_str().unwrap_or("?"), c["function"]["arguments"].as_str().unwrap_or(""))).collect::<Vec<_>>().join(", ")
                }
                _ => "answer".to_string(),
            },
            Err(e) => format!("error: {e}"),
        };
        println!("STEP {:>2}s tools_offered={} -> {what}", started.elapsed().as_secs(), tools.len());
        reply
    }

    fn model(&self) -> String {
        self.0.model()
    }
}

#[tokio::test]
#[ignore = "needs the network, a model key and an RPC key"]
async fn the_brain_investigates_a_real_wallet() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut env: HashMap<String, String> = load_dotenv(".env");
    env.extend(std::env::vars());
    env.insert("AGENT_MAX_STEPS".into(), std::env::var("AGENT_MAX_STEPS").unwrap_or_else(|_| "6".into()));
    let settings = Settings::from_lookup(&|name| env.get(name).cloned());
    assert!(!settings.brain_url.is_empty() && !settings.brain_api_key.is_empty(), "UL_BASE_URL and UL_API_KEY must be set");
    let wallet = std::env::var("LIVE_WALLET").unwrap_or_else(|_| "H4FJeSbhYYnSAMn7UeusTdYqsnEYr9KHdPNKHWVzTUgK".into());

    let clock = system_clock();
    let budget = Arc::new(Budget::new(BudgetConfig::default(), clock.clone()));
    let rpc = SolanaRpc::new(&settings.solana_rpc_url, settings.commitment, budget.clone()).unwrap().with_fallback(&settings.solana_fallback_rpc_url);
    let store = Arc::new(MemoryStore::new());
    let brain: Arc<dyn ChatModel> = Arc::new(Traced(Arc::new(OpenAiChat::new(&settings.brain_url, &settings.brain_api_key, &settings.brain_model).unwrap())));
    println!("MODEL {}", brain.model());
    let app = App::new(settings, store.clone(), Arc::new(rpc), Arc::new(FakeTelegram::default()), Arc::new(LabelBook::seeded()), budget.clone(), clock.clone(), "live".into());
    app.set_brain(brain);

    store.upsert_account(1, "admin", true, clock()).await.unwrap();
    let admin = store.account(1).await.unwrap().unwrap();
    app.run_command(&admin, &wallet).await;

    let question = format!(
        "Investigate {wallet}. Who first funded it, where does its money go, does it cash out to an exchange deposit address, and are there other wallets that look like the same owner? Be specific about what is proven and what is only possible."
    );
    let started = std::time::Instant::now();
    let answer = app.ask_brain(&admin, &question).await;
    println!("\nANSWER after {:.0}s, {} RPC credits:\n{answer}\n", started.elapsed().as_secs_f64(), budget.snapshot().total());
    assert!(!answer.starts_with("The model could not answer"), "{answer}");
    assert!(!answer.is_empty());
}
