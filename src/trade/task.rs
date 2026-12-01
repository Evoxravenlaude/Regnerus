//! Copy tasks: one user's settings for one followed entity, and what sizing
//! them needs from the chain (the SOL price, portfolios, a market cap).
//!
//! Prices come from the swap venue's own quotes, held for a minute, so no
//! outside price feed is involved. Portfolios are SOL, USDC and USDT only:
//! valuing every token a wallet holds would cost a quote per holding.

use serde_json::json;

use super::gate::size_copy;
use super::venue::OrderRequest;
use crate::app::App;
use crate::chain::solana::query::{balance, token_balance, token_supply};
use crate::chain::solana::tx::{USDC_MINT, USDT_MINT, WSOL_MINT};
use crate::model::*;
use crate::obs::budget::Lane;
use crate::store::StoreResult;

/// How long a SOL price or a leader's portfolio is reused.
pub const PRICE_TTL_S: i64 = 60;
/// A leader's portfolio is read from at most this many of its wallets.
const PORTFOLIO_WALLETS: usize = 10;

fn task_key(account: AccountId, entity: EntityId) -> String {
    format!("{account}:{entity}")
}

impl App {
    /// The task for one follow; the default reproduces a plain `/follow ID auto`.
    pub async fn copy_task(&self, account: AccountId, entity: EntityId) -> CopyTask {
        self.store.doc("copytask", &task_key(account, entity)).await.ok().flatten().and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
    }

    pub async fn set_copy_task(&self, account: AccountId, entity: EntityId, task: &CopyTask) -> StoreResult<()> {
        self.store.put_doc("copytask", &task_key(account, entity), &json!(task), self.now()).await
    }

    /// Dollars per SOL, from a venue quote of 1 SOL to USDC.
    pub async fn sol_usd(&self) -> Option<f64> {
        let now = self.now();
        if let Some((at, price)) = *self.sol_price.lock()
            && now - at < PRICE_TTL_S
        {
            return Some(price);
        }
        let venue = self.venue()?;
        let request = OrderRequest { input_mint: WSOL_MINT.to_string(), output_mint: USDC_MINT.to_string(), amount: 1_000_000_000, taker: None, slippage_bps: None };
        let price = venue.order(&request).await.ok().map(|o| o.out_amount as f64 / 1e6).filter(|p| *p > 0.0)?;
        *self.sol_price.lock() = Some((now, price));
        Some(price)
    }

    /// Dollars (6 decimals) in lamports, at the SOL price.
    async fn usd_to_lamports(&self, usd_raw: u64) -> Option<u64> {
        let price = self.sol_usd().await?;
        Some((usd_raw as f64 / 1e6 / price * 1e9) as u64)
    }

    /// What the leader spent on a signal, in lamports.
    pub async fn leader_lamports(&self, signal: &Signal) -> Option<u64> {
        match signal.quote {
            Quote::Sol => Some(signal.quote_amount_raw),
            Quote::Usdc | Quote::Usdt => self.usd_to_lamports(signal.quote_amount_raw).await,
        }
    }

    /// SOL, USDC and USDT held by some wallets, in lamports.
    async fn holdings(&self, wallets: &[String]) -> Option<u64> {
        let mut lamports: u64 = 0;
        let mut dollars: u64 = 0;
        for wallet in wallets.iter().take(PORTFOLIO_WALLETS) {
            lamports = lamports.saturating_add(balance(self.rpc.as_ref(), wallet, Lane::Copy).await.ok()?);
            for mint in [USDC_MINT, USDT_MINT] {
                dollars = dollars.saturating_add(token_balance(self.rpc.as_ref(), wallet, mint, Lane::Copy).await.ok()?);
            }
        }
        let dollars = if dollars > 0 { self.usd_to_lamports(dollars).await? } else { 0 };
        Some(lamports.saturating_add(dollars))
    }

    /// What the entity's linked wallets hold now, after its buy. Kept a minute.
    pub async fn leader_portfolio(&self, entity: EntityId) -> Option<u64> {
        let now = self.now();
        if let Some((at, value)) = self.portfolios.lock().get(&entity).copied()
            && now - at < PRICE_TTL_S
        {
            return Some(value);
        }
        let wallets: Vec<String> = self.store.wallets_of(entity).await.ok()?.into_iter().filter(|w| w.state == WalletState::Linked).map(|w| w.address).collect();
        if wallets.is_empty() {
            return None;
        }
        let value = self.holdings(&wallets).await?;
        self.portfolios.lock().insert(entity, (now, value));
        Some(value)
    }

    /// The follower's portfolio: the trading wallet when live, the paper bankroll otherwise.
    pub async fn follower_portfolio(&self, account: AccountId, settings: &TradeSettings, live: bool) -> Option<u64> {
        if !live {
            return Some(settings.bankroll_lamports);
        }
        let wallet = self.trading_wallet(account).await?;
        self.holdings(&[wallet.address]).await
    }

    /// One copy's size for one follower. `Err` is the reason it is skipped.
    pub async fn size_for(&self, account: AccountId, settings: &TradeSettings, task: &CopyTask, fixed: u64, entity: EntityId, signal: &Signal) -> Result<u64, String> {
        let sizing = task.sizing.unwrap_or(Sizing::Fixed { lamports: fixed });
        let leader = match sizing {
            Sizing::Fixed { .. } => None,
            _ => self.leader_lamports(signal).await,
        };
        let (leader_after, yours) = match sizing {
            Sizing::Weighted { .. } => (self.leader_portfolio(entity).await, self.follower_portfolio(account, settings, settings.live && self.settings.is_live()).await),
            _ => (None, None),
        };
        size_copy(sizing, task.max_lamports, leader, leader_after, yours)
    }

    /// The token's market cap at the leader's price, in dollars.
    pub async fn market_cap_usd(&self, signal: &Signal) -> Option<u64> {
        if signal.token_amount_raw == 0 {
            return None;
        }
        let spent_usd = match signal.quote {
            Quote::Sol => signal.quote_amount_raw as f64 / 1e9 * self.sol_usd().await?,
            Quote::Usdc | Quote::Usdt => signal.quote_amount_raw as f64 / 1e6,
        };
        let supply = token_supply(self.rpc.as_ref(), &signal.mint, Lane::Copy).await.ok().filter(|s| *s > 0)?;
        Some((spent_usd * supply as f64 / signal.token_amount_raw as f64) as u64)
    }
}

/// `$82.1K`, `$1.25M`, `$950`.
pub fn usd_short(usd: u64) -> String {
    let value = usd as f64;
    if value >= 1e9 {
        format!("${:.2}B", value / 1e9)
    } else if value >= 1e6 {
        format!("${:.2}M", value / 1e6)
    } else if value >= 1e3 {
        format!("${:.1}K", value / 1e3)
    } else {
        format!("${usd}")
    }
}

/// `100k`, `1.5m`, `250000`, `$2M`: a dollar amount typed by a user.
pub fn parse_usd(text: &str) -> Option<u64> {
    let text = text.trim().trim_start_matches('$').to_ascii_lowercase().replace(',', "");
    let (number, scale) = match text.chars().last()? {
        'k' => (&text[..text.len() - 1], 1e3),
        'm' => (&text[..text.len() - 1], 1e6),
        'b' => (&text[..text.len() - 1], 1e9),
        _ => (text.as_str(), 1.0),
    };
    let value = number.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)? * scale;
    Some(value as u64)
}
