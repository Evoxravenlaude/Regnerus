//! Every message the bot sends, rendered by pure functions: data in, a
//! `Card` (HTML text plus buttons) out. Nothing here touches the network.
//!
//! One layout throughout: an icon and a bold title, the facts that matter
//! most right under it, sections under bold headings, long lists folded
//! into expandable quotes, and hints in italics at the foot.

use crate::bot::telegram::{Button, Card};
use crate::model::*;
use crate::obs::budget::{BudgetSnapshot, Lane};
use crate::obs::health::HealthSnapshot;
use crate::store::Counts;
use crate::util::{ago, count, esc, fmt_compact, fmt_units, short};

fn account_url(address: &str) -> String {
    format!("https://solscan.io/account/{address}")
}

fn token_url(mint: &str) -> String {
    format!("https://solscan.io/token/{mint}")
}

fn tx_url(signature: &str) -> String {
    format!("https://solscan.io/tx/{signature}")
}

fn chart_url(mint: &str) -> String {
    format!("https://dexscreener.com/solana/{mint}")
}

fn link(url: &str, text: &str) -> String {
    format!("<a href=\"{url}\">{}</a>", esc(text))
}

fn addr_link(address: &str) -> String {
    link(&account_url(address), &short(address))
}

fn mint_link(mint: &str) -> String {
    link(&token_url(mint), &short(mint))
}

// ---- layout ----

/// `🧭 <b>Title</b>`. `title` is HTML already.
pub(crate) fn head(icon: &str, title: &str) -> String {
    format!("{icon} <b>{title}</b>")
}

pub(crate) fn hint(text: &str) -> String {
    format!("<i>{text}</i>")
}

/// A blank line, then a bold heading.
fn section(lines: &mut Vec<String>, title: &str) {
    lines.push(String::new());
    lines.push(format!("<b>{title}</b>"));
}

/// Lists longer than a glance are folded into an expandable quote, so a
/// card stays short in the chat and opens with a tap. Each line stays whole,
/// so a cut by `fit` never splits a tag.
const FOLD_AFTER: usize = 5;

fn fold(mut lines: Vec<String>) -> Vec<String> {
    if lines.len() > FOLD_AFTER {
        lines[0] = format!("<blockquote expandable>{}", lines[0]);
        if let Some(last) = lines.last_mut() {
            last.push_str("</blockquote>");
        }
    }
    lines
}

/// `▰▰▰▱▱▱▱▱▱▱` for a share of a cap.
fn bar(used: i64, cap: i64) -> String {
    const WIDTH: i64 = 10;
    let filled = if cap <= 0 { 0 } else { ((used.max(0) * WIDTH + cap - 1) / cap).min(WIDTH) };
    format!("{}{}", "▰".repeat(filled as usize), "▱".repeat((WIDTH - filled) as usize))
}

fn grouped(n: i64) -> String {
    let sign = if n < 0 { "−" } else { "" };
    format!("{sign}{}", fmt_units(n.unsigned_abs(), 0, 0))
}

/// The row a screen opened from the menu carries at its foot, as in mntin:
/// « Back to the screen it was opened from, and a redraw when the screen is
/// safe to run again.
pub fn with_nav(mut card: Card, back: &str, refresh: Option<&str>) -> Card {
    let mut row = vec![Button::callback("« Back", format!("m:{back}"))];
    if let Some(screen) = refresh {
        row.push(Button::callback("🔄 Refresh", format!("m:{screen}")));
    }
    card.keyboard.push(row);
    card
}

/// mntin's key/value block: `├` before each line, `└` before the last.
pub fn tree(items: Vec<String>) -> Vec<String> {
    let last = items.len().saturating_sub(1);
    items.into_iter().enumerate().map(|(i, item)| format!("{} {item}", if i == last { '└' } else { '├' })).collect()
}

/// `🕒 Updated 12:04:33 UTC`, the foot of a screen that shows live numbers.
pub fn updated(now: i64) -> String {
    let clock = chrono::DateTime::from_timestamp(now, 0).map(|t| t.format("%H:%M:%S").to_string()).unwrap_or_default();
    format!("🕒 Updated <code>{clock} UTC</code>")
}

/// Items on a list screen's page.
pub const PAGE_SIZE: usize = 10;

/// The page actually shown (clamped) and the page count, for `len` items.
pub fn page_bounds(len: usize, page: usize) -> (usize, usize) {
    let pages = len.div_ceil(PAGE_SIZE).max(1);
    (page.min(pages - 1), pages)
}

/// ⬅️ Prev · n/N · Next ➡️, each only where it applies. `screen` takes the
/// page number (counted from 1) as its argument.
fn page_row(screen: &str, page: usize, pages: usize) -> Vec<Button> {
    let mut row = Vec::new();
    if page > 0 {
        row.push(Button::callback("⬅️ Prev", format!("m:{screen} {page}")));
    }
    if pages > 1 {
        row.push(Button::callback(format!("{}/{pages}", page + 1), format!("m:{screen} {}", page + 1)));
    }
    if page + 1 < pages {
        row.push(Button::callback("Next ➡️", format!("m:{screen} {}", page + 2)));
    }
    row
}

/// Buttons two to a row.
fn pairs(buttons: Vec<Button>) -> Vec<Vec<Button>> {
    buttons.chunks(2).map(<[Button]>::to_vec).collect()
}

/// A reply's text as a plain toast: tags dropped, entities undone, and
/// short enough for Telegram's 200-character limit.
pub fn toast_of(html: &str) -> String {
    let mut plain = String::new();
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            '\n' if !in_tag => plain.push(' '),
            _ if !in_tag => plain.push(ch),
            _ => {}
        }
    }
    let plain = plain.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&");
    let plain = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    if plain.chars().count() > 190 { format!("{}…", plain.chars().take(189).collect::<String>()) } else { plain }
}

// ---- money ----

/// `0.101 SOL` or `$250.5`.
pub fn quote_text(quote: Quote, raw: u64) -> String {
    match quote {
        Quote::Sol => format!("{} SOL", fmt_units(raw, 9, 4)),
        Quote::Usdc | Quote::Usdt => format!("${}", fmt_units(raw, 6, 2)),
    }
}

fn sol_text(lamports: u64) -> String {
    format!("{} SOL", fmt_units(lamports, 9, 6))
}

/// Dollars of USDC or USDT (6 decimals), always with cents: `$1.50`.
fn usd_text(raw: u64) -> String {
    let cents = raw / 10_000;
    format!("${}.{:02}", fmt_units(cents / 100, 0, 0), cents % 100)
}

/// SOL, dollars, or both.
fn amount_text(amount: crate::trail::walk::Amount) -> String {
    match (amount.lamports, amount.usd_raw) {
        (lamports, 0) => sol_text(lamports),
        (0, usd) => usd_text(usd),
        (lamports, usd) => format!("{} + {}", sol_text(lamports), usd_text(usd)),
    }
}

fn signed_sol(lamports: i64) -> String {
    format!("{}{} SOL", if lamports >= 0 { "+" } else { "−" }, fmt_units(lamports.unsigned_abs(), 9, 4))
}

fn result_dot(lamports: i64) -> &'static str {
    match lamports.signum() {
        1 => "🟢",
        -1 => "🔴",
        _ => "⚪",
    }
}

fn side_mark(side: Side) -> &'static str {
    match side {
        Side::Buy => "🟢",
        Side::Sell => "🔴",
    }
}

/// `0.101 SOL → 3.5M 2cHN…2c8W` for a buy; the other way round for a sell.
fn swap_line(side: Side, quote: Quote, quote_raw: u64, token_raw: u64, decimals: u8, mint: &str) -> String {
    let token = format!("{} {}", fmt_compact(token_raw, decimals), mint_link(mint));
    let money = quote_text(quote, quote_raw);
    match side {
        Side::Buy => format!("{money} → {token}"),
        Side::Sell => format!("{token} → {money}"),
    }
}

// ---- the watcher ----

/// How the transaction was built, in the few words that tell wallets apart.
/// Empty when there is nothing to say.
pub fn fingerprint_line(print: &Fingerprint) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(app) = &print.app {
        parts.push(format!("app {}", esc(app)));
    }
    if print.tip_lamports > 0 {
        let family = print.tip_family.as_deref().map(|f| format!(" ({})", esc(f))).unwrap_or_default();
        parts.push(format!("tip {}{family}", sol_text(print.tip_lamports)));
    }
    if print.priority_fee_lamports > 0 {
        parts.push(format!("priority {}", sol_text(print.priority_fee_lamports)));
    }
    if !print.self_paid && !print.fee_payer.is_empty() {
        parts.push(format!("fee paid by {}", addr_link(&print.fee_payer)));
    }
    parts.join(" · ")
}

/// The card followers get when an entity buys or sells. `trade` is the
/// newest trade in the signal; a signal of several trades says so.
pub fn signal_card(entity: &Entity, signal: &Signal, trade: &Trade) -> Card {
    let verb = if signal.side == Side::Buy { "BUY" } else { "SELL" };
    let mut lines = vec![
        format!("{} <b>{verb}</b> · <b>{}</b>", side_mark(signal.side), esc(&entity.tag())),
        swap_line(signal.side, signal.quote, signal.quote_amount_raw, signal.token_amount_raw, signal.decimals, &signal.mint),
    ];
    let mut where_line = format!("{} · wallet {}", signal.venue.title(), addr_link(&trade.wallet));
    if signal.trades > 1 {
        let noun = if signal.side == Side::Buy { "buys" } else { "sells" };
        let wallets = if signal.wallets.len() == 1 { "1 wallet".to_string() } else { format!("{} wallets", signal.wallets.len()) };
        where_line = format!("{} · {} {noun} by {wallets} in {}s", signal.venue.title(), signal.trades, (signal.last_at - signal.first_at).max(0));
    }
    lines.push(where_line);
    // The detail line: how it was built and how fast it was seen.
    let mut detail = Vec::new();
    let print = fingerprint_line(&trade.fingerprint);
    if !print.is_empty() {
        detail.push(print);
    }
    if let Some(block_time) = trade.block_time {
        detail.push(format!("seen {}s after the block", (trade.seen_at - block_time).max(0)));
    }
    if !detail.is_empty() {
        lines.push(hint(&detail.join(" · ")));
    }
    lines.push(format!("<code>{}</code>", esc(&signal.mint)));
    Card {
        ephemeral: false,
        text: lines.join("\n"),
        keyboard: vec![vec![
            Button::url("Transaction", tx_url(&trade.signature)),
            Button::url("Chart", chart_url(&signal.mint)),
            Button::callback(format!("E#{}", entity.id), format!("e:{}", entity.id)),
        ]],
    }
}

/// The same card with a Copy button, for buys once a swap venue is configured.
pub fn with_copy_button(mut card: Card, signal: &Signal) -> Card {
    if signal.side == Side::Buy
        && let Some(row) = card.keyboard.first_mut()
    {
        row.push(Button::callback("Copy", format!("b:{}", signal.id)).success());
    }
    card
}

fn trade_line(trade: &Trade, now: i64) -> String {
    let when = trade.block_time.unwrap_or(trade.seen_at);
    format!(
        "{} {} · {} · {} ago",
        side_mark(trade.side),
        swap_line(trade.side, trade.quote, trade.quote_amount_raw, trade.token_amount_raw, trade.decimals, &trade.mint),
        trade.venue.title(),
        ago(now - when)
    )
}

fn wallet_line(wallet: &Wallet) -> String {
    let how = match (wallet.state, wallet.linked_by) {
        (WalletState::Linked, Some(by)) => format!("linked ({by})"),
        (state, _) => state.to_string(),
    };
    format!("{} · {how}", addr_link(&wallet.address))
}

fn follow_icon(follow: FollowMode) -> &'static str {
    match follow {
        FollowMode::Off => "🔕",
        FollowMode::Cards => "🔔",
        FollowMode::Auto => "⚡",
    }
}

/// One entity: its wallets, whether this user follows it, its latest trades.
pub fn entity_card(entity: &Entity, wallets: &[Wallet], follow: FollowMode, trades: &[Trade], now: i64) -> Card {
    let standing = if entity.bait {
        " · 🚩 flagged as bait"
    } else if entity.copyable {
        " · ✅ copyable"
    } else {
        ""
    };
    let mut lines = vec![format!("👤 <b>{}</b> · {}{standing}", esc(&entity.tag()), entity.status)];
    lines.push(format!(
        "{} {}",
        follow_icon(follow),
        match follow {
            FollowMode::Off => "You are not following it.",
            FollowMode::Cards => "You follow it: a card for every buy and sell.",
            FollowMode::Auto => "You follow it on auto: a card for every trade, and its buys are copied with your /settings once it is copyable.",
        }
    ));
    section(&mut lines, &format!("Wallets ({})", wallets.len()));
    if wallets.is_empty() {
        lines.push(hint("None."));
    }
    lines.extend(fold(tree(wallets.iter().map(wallet_line).collect())));
    section(&mut lines, "Recent trades");
    if trades.is_empty() {
        lines.push(hint("None seen yet."));
    }
    lines.extend(fold(trades.iter().map(|t| trade_line(t, now)).collect()));

    let mut row = match follow {
        FollowMode::Off => vec![Button::callback("Follow", format!("f:{}:cards", entity.id)).success()],
        FollowMode::Cards => vec![Button::callback("Mute", format!("f:{}:off", entity.id)), Button::callback("Auto-copy", format!("f:{}:auto", entity.id)).success()],
        FollowMode::Auto => vec![Button::callback("Mute", format!("f:{}:off", entity.id)), Button::callback("Cards only", format!("f:{}:cards", entity.id))],
    };
    row.push(Button::callback("Refresh", format!("r:{}", entity.id)));
    let more = vec![Button::callback("« Entities", "m:entities"), Button::callback("🧾 Paper results", "m:paper")];
    let mut keyboard = vec![row];
    if follow == FollowMode::Auto {
        keyboard.push(vec![Button::callback("⚙️ Copy settings", format!("cp:{}", entity.id))]);
    }
    keyboard.push(more);
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

fn wallets_short(n: usize) -> String {
    format!("{n}w")
}

/// `/entities`: every entity that is not retired, with this user's follow
/// state, a page at a time; a tap opens one. `query` is set for Find.
pub fn entities_card(rows: &[(Entity, usize, FollowMode)], page: usize, query: Option<&str>) -> Card {
    let find_row = vec![Button::callback("🔎 Find", "p:find"), Button::callback("➕ Track", "p:track")];
    if rows.is_empty() {
        let text = match query {
            Some(q) => format!("{}\n{}", head("🔎", &format!("Entities found · {}", esc(q))), hint("Nothing matches. Try fewer letters, an id like E#3, or one of its wallets.")),
            None => format!("{}\n{}", head("📋", "Entities"), hint("No entities yet. Paste a wallet address, or send <code>/track ADDRESS label</code>.")),
        };
        return Card { ephemeral: false, text, keyboard: vec![find_row] };
    }
    let (page, pages) = page_bounds(rows.len(), page);
    let following = rows.iter().filter(|(_, _, f)| *f != FollowMode::Off).count();
    let title = match query {
        Some(q) => head("🔎", &format!("Entities found · {}", esc(q))),
        None => head("📋", &format!("Entities ({})", rows.len())),
    };
    let mut lines = vec![title, hint(&format!("{following} followed · 🔔 cards · ⚡ auto · 🔕 muted · tap one to open it")), String::new()];
    let shown = &rows[page * PAGE_SIZE..((page + 1) * PAGE_SIZE).min(rows.len())];
    let mut buttons = Vec::new();
    for (entity, wallets, follow) in shown {
        let noun = if *wallets == 1 { "wallet" } else { "wallets" };
        let state = match follow {
            FollowMode::Off => "muted",
            FollowMode::Cards => "following",
            FollowMode::Auto => "following · auto",
        };
        let status = if entity.status == EntityStatus::Tracking { String::new() } else { format!(" · {}", entity.status) };
        let flag = if entity.bait {
            " · 🚩"
        } else if entity.copyable {
            " · ✅"
        } else {
            ""
        };
        lines.push(format!("{} <b>{}</b> · {wallets} {noun} · {state}{status}{flag}", follow_icon(*follow), esc(&entity.tag())));
        let label: String = entity.tag().chars().take(22).collect();
        buttons.push(Button::callback(format!("{} {label} · {}", follow_icon(*follow), wallets_short(*wallets)), format!("e:{}", entity.id)));
    }
    let mut keyboard = pairs(buttons);
    let nav = page_row("entities", page, pages);
    if !nav.is_empty() && query.is_none() {
        keyboard.push(nav);
    }
    keyboard.push(find_row);
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

/// What `/wallet` shows about one transfer's other side.
pub struct TransferRow<'a> {
    pub transfer: &'a Transfer,
    /// The label on the counterparty, if it is a known service.
    pub label: Option<Label>,
}

/// Everything `/wallet` shows about one address.
pub struct WalletView<'a> {
    pub address: &'a str,
    pub wallet: Option<&'a Wallet>,
    pub entity: Option<&'a Entity>,
    /// Set when the address itself is a labelled service.
    pub label: Option<&'a Label>,
    pub evidence: &'a [Evidence],
    pub trades: &'a [Trade],
    pub transfers: &'a [TransferRow<'a>],
}

fn state_icon(state: WalletState) -> &'static str {
    match state {
        WalletState::Linked => "🔗",
        WalletState::Candidate => "🟡",
        WalletState::Rejected => "✕",
        _ => "⚪",
    }
}

/// `/wallet`: the case file. State, entity, every evidence row, recent
/// trades and transfers.
pub fn wallet_card(view: &WalletView<'_>, now: i64) -> Card {
    let WalletView { address, wallet, entity, label, evidence, trades, transfers } = *view;
    let icon = wallet.map(|w| state_icon(w.state)).unwrap_or("🔎");
    let mut lines = vec![format!("{icon} <b>Wallet</b> {}", addr_link(address)), format!("<code>{}</code>", esc(address))];
    if let Some(label) = label {
        lines.push(format!("🏷 Labelled as a service: {} ({})", esc(&label.name), label.class));
    }
    match (wallet, entity) {
        (Some(wallet), Some(entity)) => {
            let how = wallet.linked_by.map(|by| format!(" by {by}")).unwrap_or_default();
            let relation = if wallet.state == WalletState::Linked { "Linked to".to_string() } else { format!("{} for", capitalised(&wallet.state.to_string())) };
            lines.push(format!("{relation} <b>{}</b>{how} · score <b>{}</b>", esc(&entity.tag()), wallet.score));
            lines.push(hint(&format!("first seen {} ago", ago(now - wallet.first_seen))));
        }
        (Some(wallet), None) => lines.push(format!("{} · not attached to an entity", capitalised(&wallet.state.to_string()))),
        (None, _) => lines.push(hint("Not known to the bot. Tap Track, or send <code>/track</code> with this address, to follow it.")),
    }
    if !evidence.is_empty() {
        section(&mut lines, "Evidence");
        let rows = evidence
            .iter()
            .take(12)
            .map(|row| {
                let points = if row.voided { format!("<s>{}</s> (voided)", signed(row.points)) } else { format!("<b>{}</b>", signed(row.points)) };
                format!("• {} {points} · {} · {}", esc(describe(&row.kind)), esc(&row.family), esc(&row.source))
            })
            .collect();
        lines.extend(fold(rows));
    }
    if !trades.is_empty() {
        section(&mut lines, "Recent trades");
        lines.extend(fold(trades.iter().map(|t| trade_line(t, now)).collect()));
    }
    if !transfers.is_empty() {
        section(&mut lines, "Recent transfers");
        let rows = transfers
            .iter()
            .map(|row| {
                let t = row.transfer;
                let amount = match &t.mint {
                    None => format!("{} SOL", fmt_units(t.amount_raw, 9, 4)),
                    Some(mint) => format!("{} {}", fmt_compact(t.amount_raw, t.decimals), mint_link(mint)),
                };
                let named = row.label.as_ref().map(|l| format!(" ({}, {})", esc(&l.name), l.class)).unwrap_or_default();
                let (arrow, way) = if t.direction == Direction::In { ("↘", "in from") } else { ("↗", "out to") };
                let when = t.block_time.map(|at| format!(" · {} ago", ago(now - at))).unwrap_or_default();
                format!("{arrow} {amount} {way} {}{named}{when}", addr_link(&t.counterparty))
            })
            .collect();
        lines.extend(fold(rows));
    }
    let mut row = Vec::new();
    match entity {
        Some(entity) => row.push(Button::callback(format!("E#{}", entity.id), format!("e:{}", entity.id))),
        None if label.is_none() => row.push(Button::callback("Track", format!("a:{address}"))),
        None => {}
    }
    if label.is_none() {
        row.push(Button::callback("Trail", format!("t:{address}")));
    }
    row.push(Button::url("Solscan", account_url(address)));
    Card { ephemeral: false, text: lines.join("\n"), keyboard: vec![row] }
}

fn capitalised(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

// ---- status ----

pub fn health_card(health: &HealthSnapshot, counts: &Counts, rpc_host: &str, commitment: &str, now: i64) -> Card {
    let (dot, stream) = match (health.connected, health.on_fallback) {
        (true, false) => ("🟢", "connected"),
        (true, true) => ("🟡", "on the fallback (main provider down)"),
        (false, _) => ("🔴", "DOWN"),
    };
    let last_event = if health.last_event_at == 0 { "none yet".to_string() } else { format!("{} ago", ago(now - health.last_event_at)) };
    let delay = match (health.delay_median_s, health.delay_p90_s) {
        (Some(median), Some(p90)) => format!("median {median}s, 9 in 10 within {p90}s ({} trades)", health.delay_samples),
        _ => "no live trades measured yet".to_string(),
    };
    let lines = [
        head("🩺", "Health"),
        hint(&format!("up {}", ago(now - health.started_at))),
        String::new(),
        format!("{dot} Stream: {stream} · {} · {}", count(health.subscriptions, "wallet", "wallets"), count(health.connects, "connect", "connects")),
        format!("├ RPC: {} · {commitment}", esc(rpc_host)),
        format!("├ Last event: {last_event}"),
        format!("└ Block to seen: {delay}"),
        String::new(),
        "<b>Since start</b>".to_string(),
        format!(
            "{} · {} · {} · {}",
            count(health.events, "event", "events"),
            count(health.trades, "trade", "trades"),
            count(health.transfers, "transfer", "transfers"),
            count(health.cards, "card", "cards")
        ),
        format!("Missed lookups: {} · errors: {}", health.tx_missing, health.errors),
        format!(
            "Stored: {} · {} · {} · {}",
            count(counts.entities, "entity", "entities"),
            count(counts.wallets, "wallet", "wallets"),
            count(counts.trades, "trade", "trades"),
            count(counts.transfers, "transfer", "transfers")
        ),
        String::new(),
        updated(now),
    ];
    Card::text(lines.join("\n"))
}

pub fn budget_card(budget: &BudgetSnapshot) -> Card {
    let mut lines = vec![
        head("⛽", "RPC budget"),
        hint(&format!("{} UTC", budget.day)),
        String::new(),
        format!("{} Today: {} of {} credits", bar(budget.total(), budget.daily_credits), grouped(budget.total()), grouped(budget.daily_credits)),
    ];
    for (lane, spent) in Lane::ALL.iter().zip(budget.spent) {
        if *lane == Lane::Forensics {
            lines.push(format!("• {}: {} of {} {}", lane.as_str(), grouped(spent), grouped(budget.forensics_cap), bar(spent, budget.forensics_cap)));
        } else {
            lines.push(format!("• {}: {}", lane.as_str(), grouped(spent)));
        }
    }
    lines.push(format!("Rate: {} of {} requests a minute", grouped(budget.rate_per_min.round() as i64), grouped(budget.max_rate.round() as i64)));
    if budget.banned_for_s > 0.0 {
        lines.push(format!("⏸ Standing down for {:.0}s after a rate limit.", budget.banned_for_s));
    }
    lines.push(hint(&format!("Since start: {} requests · {} rate limits", grouped(budget.requests as i64), grouped(budget.rate_limits as i64))));
    Card::text(lines.join("\n"))
}

// ---- home and help ----

/// What the home screen shows about one user.
pub struct HomeView {
    pub is_admin: bool,
    /// The user chose live and the server allows it.
    pub live: bool,
    /// The user chose live but the server's switch is off.
    pub live_blocked: bool,
    pub paused: bool,
    pub killed: bool,
    pub entities: usize,
    pub following: usize,
    pub auto: usize,
    pub open: usize,
    pub candidates: usize,
    pub now: i64,
}

fn counted(label: &str, n: usize) -> String {
    if n > 0 { format!("{label} ({n})") } else { label.to_string() }
}

/// `/start`: mntin's dashboard. A short status block, and the sections as
/// buttons two to a row, each carrying its count or state.
pub fn home_card(view: &HomeView) -> Card {
    let mode = if view.live {
        "🔴 LIVE"
    } else if view.live_blocked {
        "📄 Paper (live chosen, server switch off)"
    } else {
        "📄 Paper"
    };
    let mut lines = vec![head("🛡", "Regnerus")];
    let plural = |n: usize, one: &str, many: &str| if n == 1 { one.to_string() } else { many.to_string() };
    lines.extend(tree(vec![
        format!("Mode: <b>{mode}</b>"),
        format!("Forensics: <b>{}</b> {} · <b>{}</b> {}", view.entities, plural(view.entities, "entity", "entities"), view.candidates, plural(view.candidates, "candidate", "candidates")),
        format!("Copy: <b>{}</b> {} on auto · <b>{}</b> open {}", view.auto, plural(view.auto, "task", "tasks"), view.open, plural(view.open, "copy", "copies")),
    ]));
    if view.paused {
        lines.push("⏸ Paused: no cards or copies until you resume.".to_string());
    }
    if view.killed {
        lines.push("⛔ New copies are stopped by an admin.".to_string());
    }
    lines.push(String::new());
    lines.push("Paste any Solana wallet to track it, or send <code>/track ADDRESS label</code>.".to_string());
    lines.push(updated(view.now));

    let nav = |text: String, screen: &str| Button::callback(text, format!("m:{screen}"));
    let mut keyboard = vec![
        vec![nav("🔎 Forensics".into(), "forensics"), nav("📈 Copy trading".into(), "copy")],
        vec![nav("👛 Wallets".into(), "wallets"), nav("🩺 Status".into(), "status"), if view.paused { nav("▶️ Resume".into(), "resume") } else { nav("⏸ Pause".into(), "pause") }],
    ];
    if view.is_admin {
        keyboard.push(vec![nav("🛠 Admin".into(), "admin")]);
    }
    keyboard.push(vec![nav("🔄 Refresh".into(), "home"), Button::callback("✖️ Close", "m:close").danger()]);
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

/// The Tools screen: everything that starts from an address you send.
pub fn tools_card() -> Card {
    let ask = |text: &str, key: &str| Button::callback(text, format!("p:{key}"));
    Card {
        ephemeral: false,
        text: [head("🔎", "Tools"), hint("Tap one, then send the address.")].join("\n"),
        keyboard: vec![
            vec![ask("➕ Track a wallet", "track"), ask("🔎 Find an entity", "find")],
            vec![ask("🔍 Look up a wallet", "wallet"), ask("🧭 Trail to an exchange", "trail")],
            vec![ask("🫧 Holder map", "map")],
        ],
    }
}

/// The Status screen's own buttons, under the health card.
pub fn status_buttons(mut card: Card) -> Card {
    let nav = |text: &str, screen: &str| Button::callback(text, format!("m:{screen}"));
    card.keyboard.push(vec![nav("⛽ Budget", "budget"), nav("⚖️ Weights", "weights")]);
    card.keyboard.push(vec![nav("🧾 Paper results", "paper"), nav("❔ Commands", "help")]);
    card
}

/// The Admin screen.
pub fn admin_card(killed: bool) -> Card {
    let nav = |text: &str, screen: &str| Button::callback(text, format!("m:{screen}"));
    let mut lines = vec![head("🛠", "Admin")];
    lines.extend(tree(vec![format!("Copies: <b>{}</b>", if killed { "⛔ stopped" } else { "▶️ running" })]));
    lines.push(hint("Corrections to who is who stay commands: /link, /unlink, /confirm, /merge, /split, /review, /label, /copyable."));
    Card {
        ephemeral: false,
        text: lines.join("\n"),
        keyboard: vec![
            vec![nav("🏷 Labels", "labels"), nav("👥 Users", "users")],
            vec![nav("🎟 Invite code", "code"), if killed { nav("▶️ Restart copies", "unkill").success() } else { nav("⛔ Stop all copies", "kill").danger() }],
        ],
    }
}

/// What a prompt asks, and the screen its Cancel returns to.
pub fn prompt_text(key: &str) -> Option<(&'static str, &'static str, &'static str)> {
    // (title, what to send, back to)
    Some(match key {
        "size" => ("💰 Size per copy", "Send the SOL to spend on each copy, like <code>0.1</code>.", "settings"),
        "tp" => ("🎯 Take profit", "Send a gain in percent, like <code>150</code>, or <code>off</code>.", "settings"),
        "sl" => ("🛑 Stop loss", "Send a loss in percent, like <code>25</code>, or <code>off</code>.", "settings"),
        "hold" => ("⏰ Max hold", "Send minutes, like <code>90</code>, or <code>off</code>.", "settings"),
        "maxopen" => ("📦 Open positions limit", "Send a number, like <code>5</code>, or <code>off</code>.", "settings"),
        "daily" => ("📅 Daily budget", "Send SOL a day, like <code>2</code>, or <code>off</code>.", "settings"),
        "minsource" => ("🪙 Ignore entity buys under", "Send SOL, like <code>0.5</code>. <code>0</code> copies every size.", "settings"),
        "slippage" => ("💧 Slippage", "Send basis points, like <code>300</code>, or <code>auto</code>.", "settings"),
        "entities" => ("🤝 Consensus entities", "Send how many entities must agree, from <code>2</code> to <code>20</code>.", "settings"),
        "window" => ("⏱ Consensus window", "Send minutes, from <code>1</code> to <code>1440</code>.", "settings"),
        "track" => ("➕ Track a wallet", "Send the address, then a label if you like: <code>ADDRESS whale</code>.", "tools"),
        "find" => ("🔎 Find an entity", "Send part of its label, its id like <code>E#3</code>, or one of its wallets.", "tools"),
        "wallet" => ("🔍 Look up a wallet", "Send the address.", "tools"),
        "trail" => ("🧭 Trail to an exchange", "Send <code>ADDRESS [days] [min SOL]</code>.", "tools"),
        "map" => ("🫧 Holder map", "Send the token's mint address.", "tools"),
        "ask" => ("🧠 Ask", "Ask anything in plain words, like <code>who funded E#1, and where does it cash out?</code>", "forensics"),
        // A custom amount in the "Follow a trader" wizard.
        key if key.starts_with("wz:") => match key.rsplit(':').next() {
            Some("fixed") => ("💲 Fixed amount", "Send the SOL for every copy, like <code>0.1</code>.", "copy"),
            Some("pct") => ("📈 % of leader's buy", "Send a percent, like <code>10</code>.", "copy"),
            Some("weight") => ("⚖️ Portfolio weighted", "Send a multiplier, like <code>1.5</code>.", "copy"),
            _ => return None,
        },
        // A copy setting typed after its button: the key carries the entity and the field.
        key if key.starts_with("copy:") => match key.rsplit(':').next() {
            Some("size") => ("💲 Fixed size", "Send the SOL to spend on every copy, like <code>0.1</code>.", "home"),
            Some("pct") => ("📈 Share of the leader's buy", "Send a percent, like <code>10</code> for a tenth of what they spend.", "home"),
            Some("weight") => ("⚖️ Portfolio weighted", "Send a multiplier, like <code>1</code> to match their share of portfolio, <code>0.5</code> for half.", "home"),
            Some("max") => ("🔝 Most per copy", "Send SOL, like <code>0.5</code>, or <code>off</code>.", "home"),
            Some("mincap") => ("💎 Minimum market cap", "Send dollars, like <code>100k</code> or <code>1m</code>, or <code>off</code>.", "home"),
            _ => return None,
        },
        // Naming an exchange from a deposit-address question: the key carries the hot wallet.
        key if key.starts_with("exname:") => ("🏦 Name the exchange", "Send the exchange's name, like <code>Bitvavo</code>.", "home"),
        _ => return None,
    })
}

/// The card a prompt replaces the screen with. `now` is the setting's
/// current value, `problem` why the last answer was not taken.
pub fn prompt_card(key: &str, now: Option<&str>, problem: Option<&str>) -> Card {
    let Some((title, ask, back)) = prompt_text(key) else { return Card::text("Unknown setting.") };
    let mut lines = vec![format!("<b>{title}</b>")];
    if let Some(now) = now {
        lines.push(format!("Now: <b>{now}</b>"));
    }
    if let Some(problem) = problem {
        lines.push(format!("⚠️ {problem}"));
    }
    lines.push(String::new());
    lines.push(ask.to_string());
    Card { ephemeral: false, text: lines.join("\n"), keyboard: vec![vec![Button::callback("✖ Cancel", format!("m:{back}"))]] }
}

pub fn help_card(is_admin: bool) -> Card {
    let mut lines = vec![
        head("🛡", "Regnerus · commands"),
        hint("Paste a Solana wallet to track it. Each tracked trader is an entity with a permanent id; the bot works out which other wallets are the same trader."),
        String::new(),
        "<b>Tracking</b>".to_string(),
        "<code>/track ADDRESS label</code> start tracking a wallet".to_string(),
        "<code>/entities</code> · <code>/entity ID</code> · <code>/wallet ADDRESS</code>".to_string(),
        "<code>/candidates</code> wallets waiting for a decision".to_string(),
        "<code>/trail ADDRESS [days] [min SOL]</code> follow the money to an exchange".to_string(),
        "<code>/map MINT</code> a token's largest holders, grouped".to_string(),
        "<code>/rename ID label</code> · <code>/retire ID</code> · <code>/revive ID</code>".to_string(),
        String::new(),
        "<b>Copying</b>".to_string(),
        "<code>/follow ID off</code>, <code>cards</code> or <code>auto [SOL]</code>".to_string(),
        "<code>/copy ID</code> one entity's copy settings: size, what to copy, filters".to_string(),
        "<code>/settings</code> · <code>/set KEY VALUE</code> · <code>/live on</code> or <code>off</code>".to_string(),
        "<code>/positions</code> · <code>/close ID</code> · <code>/pnl</code> · <code>/paper</code>".to_string(),
        "<code>/wallets</code> · <code>/newwallet</code> · <code>/usewallet NAME</code>".to_string(),
        "<code>/pause</code> · <code>/resume</code> your cards and copies".to_string(),
        String::new(),
        "<b>Status</b>".to_string(),
        "<code>/start</code> home · <code>/weights</code> · <code>/health</code> · <code>/budget</code>".to_string(),
    ];
    if is_admin {
        lines.push(String::new());
        lines.push("<b>Admin</b>".to_string());
        lines.push("<code>/link ADDRESS ID</code> · <code>/unlink ADDRESS</code> · <code>/confirm ADDRESS</code>".to_string());
        lines.push("<code>/merge FROM INTO</code> · <code>/split ADDRESS</code> · <code>/review ADDRESS</code>".to_string());
        lines.push("<code>/label ADDRESS class name</code> · <code>/unlabel ADDRESS</code> · <code>/labels</code>".to_string());
        lines.push(hint(&format!("classes: {}", LabelClass::all().iter().map(|c| c.as_str()).collect::<Vec<_>>().join(", "))));
        lines.push("<code>/copyable ID on</code>, <code>off</code> or <code>auto</code> · <code>/weights apply</code>".to_string());
        lines.push("<code>/kill</code> · <code>/unkill</code> stop and restart all new copies".to_string());
        lines.push("<code>/code uses</code> make an invite code · <code>/users</code>".to_string());
    }
    Card::text(lines.join("\n"))
}

pub fn labels_card(labels: &[Label]) -> Card {
    if labels.is_empty() {
        return Card::text(format!("{}\n{}", head("🏷", "Labels"), hint("No labels. Add one with <code>/label ADDRESS class name</code>.")));
    }
    let mut lines = vec![head("🏷", &format!("Labels ({})", labels.len())), String::new()];
    let rows = labels.iter().take(60).map(|label| format!("{} · {} · {} · {}", label.class, esc(&label.name), addr_link(&label.address), esc(&label.source))).collect();
    lines.extend(fold(rows));
    if labels.len() > 60 {
        lines.push(hint(&format!("and {} more", labels.len() - 60)));
    }
    Card::text(lines.join("\n"))
}

pub fn users_card(accounts: &[Account]) -> Card {
    let mut lines = vec![head("👥", &format!("Users ({})", accounts.len())), String::new()];
    for account in accounts {
        let mut flags = Vec::new();
        if account.is_admin {
            flags.push("admin");
        }
        if account.paused {
            flags.push("paused");
        }
        let flags = if flags.is_empty() { String::new() } else { format!(" · {}", flags.join(", ")) };
        lines.push(format!("<code>{}</code> {}{flags}", account.id, esc(&account.name)));
    }
    Card::text(lines.join("\n"))
}

// ---- identity: candidates, links, trails ----

use crate::cluster::bubble::MapReport;
use crate::identity::score::{CANDIDATE_AT, LINK_AT, Verdict, describe, family_cap};
use crate::review::calibration::Table;
use crate::trade::gate::Copyability;
use crate::trail::walk::WalkReport;

fn signed(points: i32) -> String {
    if points >= 0 { format!("+{points}") } else { format!("−{}", points.abs()) }
}

/// One row of evidence, with its points.
fn evidence_line(row: &Evidence) -> String {
    let mut line = format!("• {} <b>{}</b>", describe(&row.kind), signed(row.points));
    if let Some(signature) = row.signatures.first().filter(|s| !s.is_empty()) {
        line.push_str(&format!(" · {}", link(&tx_url(signature), "tx")));
    }
    line
}

/// The arithmetic behind a score: every row, then each family after its cap.
fn arithmetic(rows: &[Evidence], verdict: &Verdict) -> Vec<String> {
    let mut lines: Vec<String> = fold(rows.iter().filter(|r| !r.voided).map(evidence_line).collect());
    let families: Vec<String> = verdict
        .families
        .iter()
        .map(|(name, points)| match family_cap(name) {
            Some(cap) => format!("{name} {} (cap {cap})", signed(*points)),
            None => format!("{name} {}", signed(*points)),
        })
        .collect();
    if !families.is_empty() {
        lines.push(hint(&families.join(" · ")));
    }
    lines
}

/// `▰▰▰▰▰▰▱▱▱▱ 57`: a score against the link line.
fn score_meter(score: i32) -> String {
    bar(score.clamp(0, 100) as i64, 100)
}

/// "Possible new wallet": a wallet reached the candidate threshold.
pub fn candidate_card(entity: &Entity, wallet: &Wallet, rows: &[Evidence], verdict: &Verdict) -> Card {
    let mut lines = vec![
        format!("🟡 <b>Possible new wallet</b> for <b>{}</b>", esc(&entity.tag())),
        format!("{} · score <b>{}</b> {}", addr_link(&wallet.address), verdict.score, score_meter(verdict.score)),
        hint(&format!("candidate at {CANDIDATE_AT}, linked at {LINK_AT}")),
        String::new(),
    ];
    lines.extend(arithmetic(rows, verdict));
    lines.push(String::new());
    lines.push(if verdict.funding {
        "It is watched from now on. Its trades send no cards until it is linked.".to_string()
    } else {
        "No funding signal yet: behaviour alone never links a wallet.".to_string()
    });
    lines.push(format!("<code>{}</code>", esc(&wallet.address)));
    let a = &wallet.address;
    Card {
        ephemeral: false,
        text: lines.join("\n"),
        keyboard: vec![
            vec![Button::callback("Confirm", format!("c:{a}")).success(), Button::callback("Not them", format!("n:{a}")).danger()],
            vec![Button::callback("Review", format!("v:{a}")), Button::callback("Watch only", format!("w:{a}"))],
        ],
    }
}

/// "New wallet linked": proof, a score or an admin attached a wallet.
pub fn linked_card(entity: &Entity, wallet: &Wallet, rows: &[Evidence], verdict: &Verdict) -> Card {
    let how = match wallet.linked_by {
        Some(LinkedBy::Proof) => "by proof: it paid into the entity's own exchange deposit address".to_string(),
        Some(LinkedBy::Score) => format!("by score ({})", verdict.score),
        Some(LinkedBy::Review) => format!("by score with the reviewer's vote ({}); cards only until something else agrees", verdict.score),
        Some(LinkedBy::Admin) => "by an admin".to_string(),
        _ => "as its root".to_string(),
    };
    let mut lines = vec![format!("🔗 <b>New wallet linked</b> to <b>{}</b>", esc(&entity.tag())), format!("{} · {how}", addr_link(&wallet.address)), String::new()];
    lines.extend(arithmetic(rows, verdict));
    lines.push(String::new());
    lines.push("Its trades now count as the entity's.".to_string());
    lines.push(format!("<code>{}</code>", esc(&wallet.address)));
    let a = &wallet.address;
    Card {
        ephemeral: false,
        text: lines.join("\n"),
        keyboard: vec![vec![
            Button::callback("Why", format!("y:{a}")),
            Button::callback("Unlink", format!("n:{a}")).danger(),
            Button::callback(format!("E#{}", entity.id), format!("e:{}", entity.id)),
        ]],
    }
}

/// Wallets waiting for a decision, highest score first, a page at a time;
/// a tap opens the case file.
pub fn candidates_card(rows: &[(Wallet, Option<Entity>)], page: usize) -> Card {
    if rows.is_empty() {
        return Card::text(format!("{}\n{}", head("🟡", "Candidates"), hint("No candidates. A wallet becomes one when its evidence adds up to 40.")));
    }
    let (page, pages) = page_bounds(rows.len(), page);
    let mut lines = vec![head("🟡", &format!("Candidates ({})", rows.len())), hint("highest score first · tap one to open its case file"), String::new()];
    let mut buttons = Vec::new();
    for (wallet, entity) in &rows[page * PAGE_SIZE..((page + 1) * PAGE_SIZE).min(rows.len())] {
        let owner = entity.as_ref().map(|e| esc(&e.tag())).unwrap_or_else(|| "no entity".to_string());
        lines.push(format!("• {} · {} · {owner} {}", addr_link(&wallet.address), wallet.score, score_meter(wallet.score)));
        let to = wallet.entity_id.map(|id| format!(" → E#{id}")).unwrap_or_default();
        buttons.push(Button::callback(format!("🟡 {} · {}{to}", short(&wallet.address), wallet.score), format!("y:{}", wallet.address)));
    }
    let mut keyboard = pairs(buttons);
    let nav = page_row("candidates", page, pages);
    if !nav.is_empty() {
        keyboard.push(nav);
    }
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

/// "Entity lost": quiet for days and no successor in sight.
pub fn lost_card(entity: &Entity, quiet_days: i64) -> Card {
    Card {
        ephemeral: false,
        text: format!(
            "⚪ <b>{}</b> has gone quiet\nIt has been quiet for {quiet_days} days and no candidate wallet has turned up.\n{}",
            esc(&entity.tag()),
            hint("It may have moved somewhere the trail does not reach.")
        ),
        keyboard: vec![vec![Button::callback("Retire", format!("x:{}", entity.id)).danger(), Button::callback("Keep watching", format!("k:{}", entity.id))]],
    }
}

pub fn deposits_lines(deposits: &[DepositAddr]) -> Vec<String> {
    if deposits.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![format!("<b>Deposit addresses ({})</b>", deposits.len())];
    for deposit in deposits.iter().take(8) {
        let (icon, what) = match deposit.status {
            DepositStatus::Qualified => ("🪤", "tripwire"),
            DepositStatus::Pending => ("🧭", "lead from a walk"),
            DepositStatus::Rejected => ("✕", "too many senders"),
        };
        lines.push(format!("{icon} {} · {} · {} · {what}", addr_link(&deposit.address), esc(&deposit.exchange), count(deposit.senders, "sender", "senders")));
    }
    lines
}

/// The brain's answer to a question. Its words are escaped, never read as HTML.
pub fn brain_card(answer: &str) -> Card {
    let answer: String = answer.chars().take(3_500).collect();
    let text = format!("🧠 {}\n\n{}", esc(&answer), hint("Investigation notes, not evidence: links come only from funding evidence, proof or an admin."));
    Card { ephemeral: false, text, keyboard: vec![vec![Button::callback("🏠 Home", "m:home")]] }
}

/// Exchanges offered as buttons when a deposit address needs its exchange
/// named. A button's data carries the index, so the order is fixed.
pub const EXCHANGES: &[&str] = &["Binance", "Bybit", "OKX", "Coinbase", "Kraken", "KuCoin", "Bitget", "Gate", "MEXC"];

/// Asks the admins which exchange a deposit address belongs to. The answer
/// labels the address it sweeps to (the exchange's hot wallet, nobody's
/// wallet), and the deposit address (the trader's own) becomes a tripwire.
pub fn label_ask_card(service: &str, deposit: &str, entity: EntityId) -> Card {
    let text = [
        "🏦 <b>Which exchange is this deposit address at?</b>".to_string(),
        format!("E#{entity}'s money went into {}. That address sweeps everything it gets on to {}, which is busy and pays many wallets: the way an exchange deposit address empties into the exchange's hot wallet.", addr_link(deposit), addr_link(service)),
        String::new(),
        format!("Pick the exchange and {} becomes E#{entity}'s tripwire: whoever pays into it later is linked. The hot wallet is labelled as the exchange's and is never anyone's wallet.", addr_link(deposit)),
        hint(&format!("Check both on Solscan first. Until then the deposit address is a lead: its senders get evidence, not links. Typed: /label {service} cex_hot NAME")),
    ]
    .join("\n");
    let mut keyboard: Vec<Vec<Button>> =
        EXCHANGES.chunks(3).enumerate().map(|(row, names)| names.iter().enumerate().map(|(i, name)| Button::callback(*name, format!("lx:{service}:{}", row * 3 + i))).collect()).collect();
    keyboard.push(vec![Button::callback("✏️ Other…", format!("lo:{service}")), Button::callback("🚫 Not an exchange", format!("ln:{service}"))]);
    keyboard.push(vec![Button::url("Deposit on Solscan", account_url(deposit)), Button::url("Hot wallet on Solscan", account_url(service))]);
    keyboard.push(vec![Button::callback(format!("E#{entity}"), format!("e:{entity}"))]);
    Card { ephemeral: false, text, keyboard }
}

/// The result of a grandfunder walk.
pub fn walk_card(report: &WalkReport, entity: Option<EntityId>, tagged: usize, proposed: usize) -> Card {
    let filter = if report.min_lamports == 0 { "volume-weighted flows".to_string() } else { format!("flows of {} and up", sol_text(report.min_lamports)) };
    let title = if report.scan { "🔎 <b>Scan of" } else { "🧭 <b>Trail of" };
    let mut lines = vec![
        format!("{title} {}</b>", addr_link(&report.target)),
        hint(&format!("{} days · {filter} · {} read · {} spent", report.days, count(report.visited, "wallet", "wallets"), count(report.credits, "credit", "credits"))),
    ];
    if let Some(why) = &report.cut_short {
        lines.push(format!("⚠️ Stopped at {why}: the trail may go further."));
    }
    if report.deposits.is_empty() && report.withdrawals.is_empty() {
        lines.push(String::new());
        lines.push("No exchange was reached inside these limits.".to_string());
    }
    if !report.deposits.is_empty() {
        section(&mut lines, "Exchange deposit addresses reached");
        for found in report.deposits.iter().take(10) {
            let (icon, personal) = if found.personal { ("🎯", "personal") } else { ("👥", "too many senders to be one person's") };
            let exchange = if found.unnamed.is_some() { "an unnamed service".to_string() } else { esc(&found.exchange) };
            lines.push(format!("{icon} {} · {exchange} · {} away · {} · {personal}", addr_link(&found.address), count(found.hops, "hop", "hops"), count(found.senders.len(), "sender", "senders")));
        }
    }
    if !report.withdrawals.is_empty() {
        section(&mut lines, "Funded from an exchange");
        for (wallet, exchange, amount) in report.withdrawals.iter().take(10) {
            lines.push(format!("• {} ← {} · {}", addr_link(wallet), esc(exchange), amount_text(*amount)));
        }
    }
    if !report.successors.is_empty() {
        section(&mut lines, "Wallets it funded first");
        for (wallet, _, amount) in report.successors.iter().take(10) {
            lines.push(format!("🆕 {} · {} · its first funds ever", addr_link(wallet), amount_text(*amount)));
        }
        if proposed > 0 {
            lines.push(hint(&format!("{} proposed as {}: successors or the trader's other wallets.", count(proposed, "wallet", "wallets"), if proposed == 1 { "a candidate" } else { "candidates" })));
        }
    }
    if !report.untouched.is_empty() {
        section(&mut lines, "Funded first, untouched");
        for (address, _, amount, _) in report.untouched.iter().take(10) {
            lines.push(format!("⏳ {} · {} · nothing has left it", addr_link(address), amount_text(*amount)));
        }
        lines.push(hint("A wallet not used yet, or a deposit address its exchange has not swept: watching, and the first movement decides."));
    }
    if !report.edges.is_empty() {
        section(&mut lines, "Largest flows followed");
        // Nearest first, then largest: the target's own flows lead.
        let mut edges = report.edges.clone();
        edges.sort_by_key(|(_, _, amount, hops)| (*hops, std::cmp::Reverse((amount.lamports, amount.usd_raw))));
        lines.extend(fold(edges.iter().take(8).map(|(from, to, amount, _)| format!("• {} → {} · {}", addr_link(from), addr_link(to), amount_text(*amount))).collect()));
    }
    lines.push(String::new());
    lines.push(match (entity, tagged) {
        (Some(id), 0) => format!("The wallet belongs to E#{id}. Nothing new was tagged."),
        (Some(id), n) => format!(
            "✅ Tagged {} for E#{id}. An address the wallet paid into itself is a tripwire; ones further along the trail are leads, and their senders became evidence, not links.",
            count(n, "deposit address", "deposit addresses")
        ),
        (None, _) => hint("The wallet is not linked to an entity, so nothing was tagged. Track it first to turn deposit addresses into tripwires."),
    });
    let mut row = vec![Button::url("Solscan", account_url(&report.target))];
    match entity {
        Some(id) => row.push(Button::callback(format!("E#{id}"), format!("e:{id}"))),
        None => row.push(Button::callback("Track", format!("a:{}", report.target))),
    }
    Card { ephemeral: false, text: lines.join("\n"), keyboard: vec![row] }
}

fn share(amount: u64, supply: u64) -> String {
    if supply == 0 { "?".to_string() } else { format!("{:.1}%", amount as f64 * 100.0 / supply as f64) }
}

/// `/map`: a token's largest holders and the groups among them.
pub fn map_card(report: &MapReport) -> Card {
    let mut lines = vec![
        format!("🫧 <b>Holder map</b> · {}", mint_link(&report.mint)),
        hint(&format!("{} · {} spent", count(report.holders.len(), "largest holder", "largest holders"), count(report.credits, "credit", "credits"))),
    ];
    if report.clusters.is_empty() {
        lines.push(String::new());
        lines.push("No two of them are tied by anything the bot can see.".to_string());
    }
    for (i, cluster) in report.clusters.iter().take(5).enumerate() {
        lines.push(String::new());
        lines.push(format!("<b>Cluster {}</b> · {} · {} of supply", i + 1, count(cluster.members.len(), "wallet", "wallets"), share(cluster.amount, report.supply)));
        lines.push(cluster.members.iter().take(6).map(|m| addr_link(m)).collect::<Vec<_>>().join(", "));
        for tie in cluster.ties.iter().take(4) {
            lines.push(format!("  ↳ {}", esc(tie)));
        }
    }
    section(&mut lines, "Largest holders");
    let holders = report
        .holders
        .iter()
        .take(10)
        .map(|holder| {
            let who = match (&holder.service, holder.entity) {
                (Some(service), _) => esc(service),
                (None, Some(entity)) => format!("E#{entity}"),
                (None, None) => "wallet".to_string(),
            };
            format!("• {} · {} · {who}", addr_link(&holder.owner), share(holder.amount, report.supply))
        })
        .collect();
    lines.extend(fold(holders));
    lines.push(String::new());
    lines.push(hint("A cluster is a question, not a verdict: the ties are a shared funder, a transfer, or the same entity."));
    Card { ephemeral: false, text: lines.join("\n"), keyboard: vec![vec![Button::url("Chart", chart_url(&report.mint)), Button::url("Solscan", token_url(&report.mint))]] }
}

/// A token reached a user's consensus threshold.
pub fn consensus_card(mint: &str, entities: &[(Entity, usize)], independent: usize, window_min: u32) -> Card {
    let names: Vec<String> = entities.iter().map(|(entity, wallets)| if *wallets > 1 { format!("{} through {wallets} wallets", esc(&entity.tag())) } else { esc(&entity.tag()) }).collect();
    let text = format!(
        "🤝 <b>Consensus</b> · {}\n{}, {independent} independent, within {window_min} min\n{}\n<code>{}</code>",
        mint_link(mint),
        count(entities.len(), "entity", "entities"),
        names.join(", "),
        esc(mint)
    );
    Card { ephemeral: false, text, keyboard: vec![vec![Button::url("Chart", chart_url(mint)), Button::url("Solscan", token_url(mint))]] }
}

// ---- trader ----

fn mode_word(mode: PositionMode) -> &'static str {
    match mode {
        PositionMode::Shadow => "shadow",
        PositionMode::Paper => "paper",
        PositionMode::Live => "LIVE",
    }
}

fn pnl_text(position: &Position) -> String {
    let pnl = position.pnl_lamports();
    let pct = if position.entry_lamports > 0 { pnl as f64 * 100.0 / position.entry_lamports as f64 } else { 0.0 };
    format!("{} ({pct:+.1}%)", signed_sol(pnl))
}

/// One followed entity's copy settings (its "task"), with a button per choice.
/// A task's size in words, with its cap and, for weighted, whose portfolio.
pub fn size_summary(task: &CopyTask, fixed: u64, settings: &TradeSettings, server_live: bool) -> String {
    let cap = |default: bool| match (task.max_lamports, default) {
        (Some(max), _) => format!(", at most {}", sol_text(max)),
        (None, true) => format!(", at most {}", sol_text(crate::trade::gate::DEFAULT_MAX_COPY_LAMPORTS)),
        (None, false) => String::new(),
    };
    let live = settings.live && server_live;
    match task.sizing {
        None => format!("Fixed {}{}", sol_text(fixed), cap(false)),
        Some(Sizing::Fixed { lamports }) => format!("Fixed {}{}", sol_text(lamports), cap(false)),
        Some(Sizing::Percent { bps }) => format!("{}% of the leader's buy{}", fmt_units(bps as u64, 2, 2), cap(true)),
        Some(Sizing::Weighted { multiplier_pct }) => format!(
            "Portfolio weighted {:.2}x{} · yours: {}",
            multiplier_pct as f64 / 100.0,
            cap(true),
            if live { "your trading wallet".to_string() } else { format!("a {} paper bankroll (/set bankroll)", sol_text(settings.bankroll_lamports)) }
        ),
    }
}

/// A task's size in a few words, for lists.
fn size_short(task: &CopyTask, fixed: u64) -> String {
    match task.sizing {
        None => format!("Fixed {}", sol_text(fixed)),
        Some(Sizing::Fixed { lamports }) => format!("Fixed {}", sol_text(lamports)),
        Some(Sizing::Percent { bps }) => format!("{}% of leader", fmt_units(bps as u64, 2, 2)),
        Some(Sizing::Weighted { multiplier_pct }) => format!("Weighted {:.2}x", multiplier_pct as f64 / 100.0),
    }
}

pub fn copy_task_card(entity: &Entity, task: &CopyTask, fixed: u64, settings: &TradeSettings, follow: FollowMode, server_live: bool) -> Card {
    let live = settings.live && server_live;
    let size = size_summary(task, fixed, settings, server_live);
    let following = match follow {
        FollowMode::Auto => format!("auto-copy · {}", if live { "live" } else { "paper" }),
        FollowMode::Cards => "cards only: these settings apply once you turn on Auto-copy".to_string(),
        FollowMode::Off => "not followed".to_string(),
    };
    let lines = [
        format!("⚙️ <b>Copy settings · E#{} {}</b>", entity.id, esc(&entity.label)),
        hint(&following),
        String::new(),
        "<b>Size</b>".to_string(),
        format!("└ {size}"),
        "<b>What to copy</b>".to_string(),
        format!("└ {}", task.mode.0.describe()),
        "<b>Filters</b>".to_string(),
        format!("└ Min market cap: {}", task.min_mc_usd.map(crate::trade::task::usd_short).unwrap_or_else(|| "off".to_string())),
        String::new(),
        hint("Stop loss, take profit, max hold and slippage are your /settings, for every entity. Every wallet proven to be this trader's is copied with these settings."),
    ];
    let id = entity.id;
    let mark = |mode: CopyMode, text: &str| if task.mode.0 == mode { format!("✓ {text}") } else { text.to_string() };
    let keyboard = vec![
        vec![Button::callback("💲 Fixed", format!("cq:{id}:size")), Button::callback("📈 % of leader", format!("cq:{id}:pct")), Button::callback("⚖️ Weighted", format!("cq:{id}:weight"))],
        vec![Button::callback(mark(CopyMode::Buys, "Buys only"), format!("cm:{id}:buys")), Button::callback(mark(CopyMode::Mirror, "Buys + Sells"), format!("cm:{id}:mirror"))],
        vec![Button::callback(mark(CopyMode::HoldDown, "Hold when down"), format!("cm:{id}:hold")), Button::callback(mark(CopyMode::Breakeven, "Break-even exit"), format!("cm:{id}:breakeven"))],
        vec![Button::callback("🔝 Max per copy", format!("cq:{id}:max")), Button::callback("💎 Min market cap", format!("cq:{id}:mincap"))],
        vec![Button::callback(format!("« E#{id}"), format!("e:{id}"))],
    ];
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

// ---- sections: forensics, copy trading, the wizard, a task's page ----

pub struct ForensicsView {
    pub entities: usize,
    pub candidates: usize,
    pub tripwires: usize,
    /// Deposit addresses held until their exchange is named.
    pub unnamed: usize,
    pub brain: bool,
}

/// Forensics: everything about who is who.
pub fn forensics_card(view: &ForensicsView) -> Card {
    let mut lines = vec![head("🔎", "Forensics"), hint("Paste a wallet to track it, or ask anything in plain words.")];
    lines.extend(tree(vec![
        format!("Entities: <b>{}</b> · Candidates: <b>{}</b>", view.entities, view.candidates),
        format!("Deposit addresses: <b>{}</b> tripwires · <b>{}</b> waiting for a name", view.tripwires, view.unnamed),
    ]));
    let ask = |text: &str, key: &str| Button::callback(text, format!("p:{key}"));
    let nav = |text: String, screen: &str| Button::callback(text, format!("m:{screen}"));
    let mut last = vec![ask("🔎 Find an entity", "find")];
    if view.brain {
        last.push(ask("🧠 Ask", "ask"));
    }
    let keyboard = vec![
        vec![nav(counted("📋 Entities", view.entities), "entities"), nav(counted("🟡 Candidates", view.candidates), "candidates")],
        vec![ask("➕ Track a wallet", "track"), ask("🔍 Look up a wallet", "wallet")],
        vec![ask("🧭 Trail to an exchange", "trail"), ask("🫧 Holder map", "map")],
        last,
    ];
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

/// One copy task in the Copy trading list.
pub struct TaskRow {
    pub entity: Entity,
    pub follow: FollowMode,
    pub task: CopyTask,
    pub fixed: u64,
}

fn task_dot(follow: FollowMode) -> &'static str {
    match follow {
        FollowMode::Auto => "🟢",
        FollowMode::Cards => "⏸",
        FollowMode::Off => "⚪",
    }
}

/// Copy trading: Dawn's Copytrade home, with the user's tasks.
pub fn copy_home_card(rows: &[TaskRow], live: bool, open: usize) -> Card {
    let auto = rows.iter().filter(|r| r.follow == FollowMode::Auto).count();
    let mut lines = vec![head("📈", "Copy trading"), format!("Your tasks · <b>{auto}</b> on auto · {}", if live { "live" } else { "paper" })];
    if rows.is_empty() {
        lines.push(hint("No tasks yet. Follow a trader below and their next buy is yours too."));
    } else {
        lines.extend(tree(rows.iter().map(|r| format!("{} E#{} {} · {} · {}", task_dot(r.follow), r.entity.id, esc(&r.entity.label), size_short(&r.task, r.fixed), r.task.mode.0.short())).collect()));
    }
    let nav = |text: String, screen: &str| Button::callback(text, format!("m:{screen}"));
    let mut keyboard: Vec<Vec<Button>> =
        rows.iter().take(8).map(|r| vec![Button::callback(format!("{} E#{} {}", task_dot(r.follow), r.entity.id, r.entity.label), format!("tk:{}", r.entity.id))]).collect();
    keyboard.push(vec![Button::callback("➕ Follow a trader", "wz:start").success()]);
    keyboard.push(vec![nav(counted("📂 Positions", open), "positions"), nav("📊 Results".into(), "pnl")]);
    keyboard.push(vec![nav("🧾 Paper results".into(), "paper"), nav(format!("⚙️ Defaults · {}", if live { "Live" } else { "Paper" }), "settings")]);
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

fn wizard_nav(back: Option<u8>) -> Vec<Button> {
    let mut row = Vec::new();
    if let Some(step) = back {
        row.push(Button::callback("« Back", format!("wz:b:{step}")));
    }
    row.push(Button::callback("✖ Cancel", "wz:x"));
    row
}

/// Step 1: who to copy.
pub fn wizard_trader_card(entities: &[Entity]) -> Card {
    let mut lines = vec![head("👤", "Step 1/5 · Trader"), "Who do you want to copy? Each is an entity: every wallet proven to be theirs is copied too.".to_string()];
    if entities.is_empty() {
        lines.push(String::new());
        lines.push(hint("Nobody tracked yet. Paste a wallet to track it, then come back."));
    } else {
        lines.push(hint("Not here? Paste their wallet to track it, then come back."));
    }
    let mut keyboard: Vec<Vec<Button>> = entities.iter().map(|e| vec![Button::callback(format!("E#{} {}", e.id, e.label), format!("wz:e:{}", e.id))]).collect();
    keyboard.push(wizard_nav(None));
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

/// Step 2: how copies are sized, with Dawn's worked examples.
pub fn wizard_kind_card() -> Card {
    let text = [
        head("💲", "Step 2/5 · Buy size"),
        "How should your copies be sized?".to_string(),
        String::new(),
        "<b>💲 Fixed amount</b>".to_string(),
        "The same amount on every copied buy. If you set $50:".to_string(),
        "• they buy $100 → you buy $50".to_string(),
        "• they buy $10,000 → you buy $50".to_string(),
        String::new(),
        "<b>📈 % of leader's buy</b>".to_string(),
        "Your buy scales with what the leader spends. If you set 10%:".to_string(),
        "• they buy $100 → you buy $10".to_string(),
        "• they buy $10,000 → you buy $1,000".to_string(),
        String::new(),
        "<b>⚖️ Portfolio weighted</b>".to_string(),
        "Your buy scales with your portfolio compared with the leader's. If yours is 10% the size of theirs:".to_string(),
        "• they buy $100 → you buy $10".to_string(),
        "• they buy $10,000 → you buy $1,000".to_string(),
        hint("Amounts are in SOL; the dollars are only the example."),
    ]
    .join("\n");
    let keyboard = vec![
        vec![Button::callback("💲 Fixed amount", "wz:s:fixed")],
        vec![Button::callback("📈 % of leader's buy", "wz:s:pct")],
        vec![Button::callback("⚖️ Portfolio weighted", "wz:s:weight")],
        wizard_nav(Some(1)),
    ];
    Card { ephemeral: false, text, keyboard }
}

/// Step 3: the amount, as presets or typed.
pub fn wizard_amount_card(kind: &str, problem: Option<&str>) -> Card {
    let (title, body, presets): (&str, Vec<&str>, Vec<(&str, &str)>) = match kind {
        "pct" => (
            "Step 3/5 · % of leader's buy",
            vec!["What share of each leader buy do you copy?", "If they spend 2 SOL and you set 10%, you spend 0.2 SOL. A leader paying in USDC is converted at the SOL price."],
            vec![("5%", "5"), ("10%", "10"), ("25%", "25"), ("50%", "50")],
        ),
        "weight" => (
            "Step 3/5 · Portfolio weighted",
            vec![
                "Your buy scales automatically with your portfolio compared with the leader's: if the leader uses 5% of their portfolio, you use 5% of yours.",
                "Example at 1.00x: leader buys $2,000 from a $40,000 portfolio → you buy $40 from an $800 portfolio.",
                "0.50x = half · 1.00x = matched · 2.00x = double. On paper your portfolio is your bankroll (/set bankroll).",
            ],
            vec![("0.50x", "0.5"), ("1.00x", "1"), ("2.00x", "2")],
        ),
        _ => ("Step 3/5 · Fixed amount", vec!["How much SOL on every copied buy?"], vec![("0.05 SOL", "0.05"), ("0.1 SOL", "0.1"), ("0.25 SOL", "0.25"), ("0.5 SOL", "0.5")]),
    };
    let mut lines = vec![head("💲", title)];
    lines.extend(body.iter().map(|b| b.to_string()));
    if let Some(problem) = problem {
        lines.push(format!("⚠️ {problem}"));
    }
    lines.push(hint("Tap one, or Custom to type your own."));
    let mut row: Vec<Button> = presets.iter().map(|(label, value)| Button::callback(*label, format!("wz:v:{kind}:{value}"))).collect();
    row.push(Button::callback("Custom", format!("wz:q:{kind}")));
    let keyboard = vec![row, wizard_nav(Some(2))];
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

/// Step 4: what a leader's sell does, in Dawn's words.
pub fn wizard_mode_card() -> Card {
    let text = [
        head("⚙️", "Step 4/5 · What to copy"),
        "Choose what happens after the leader buys.".to_string(),
        String::new(),
        "<b>Buys Only</b>".to_string(),
        "Copy their buys, but you decide when to sell.".to_string(),
        String::new(),
        "<b>Buys + Sells</b>".to_string(),
        "Copy both their buys and sells. If they sell 50% of their position, you sell 50% of yours.".to_string(),
        String::new(),
        "<b>🤝 Buys + Sells, Hold When Down</b>".to_string(),
        "Copy their buys and sells, unless their sell would close your position at a loss. If you're down when they sell, you keep holding and can sell later yourself.".to_string(),
        String::new(),
        "<b>🔁 Hold When Down, Exit at Break-even</b>".to_string(),
        "The same, and once the price recovers to what you paid, fees included, your copy sells the share the leader sold, so you exit at break-even instead of holding on.".to_string(),
        String::new(),
        hint("Note: your Stop Loss and Max hold can still sell your position."),
    ]
    .join("\n");
    let keyboard = vec![
        vec![Button::callback("Buys Only", "wz:m:buys")],
        vec![Button::callback("Buys + Sells", "wz:m:mirror")],
        vec![Button::callback("🤝 Buys + Sells, Hold When I'm Down", "wz:m:hold")],
        vec![Button::callback("🔁 Hold When Down, Exit at Break-even", "wz:m:breakeven")],
        wizard_nav(Some(3)),
    ];
    Card { ephemeral: false, text, keyboard }
}

/// Step 5: the minimum market cap.
pub fn wizard_mincap_card() -> Card {
    let text = [head("💎", "Step 5/5 · Min market cap"), "Skip buys into tokens smaller than this, at the leader's price. Tap one, or skip.".to_string()].join("\n");
    let keyboard = vec![
        vec![Button::callback("$50.0K", "wz:c:50000"), Button::callback("$100.0K", "wz:c:100000"), Button::callback("$250.0K", "wz:c:250000"), Button::callback("$1.00M", "wz:c:1000000")],
        vec![Button::callback("⏭️ Skip · No minimum", "wz:c:0")],
        wizard_nav(Some(4)),
    ];
    Card { ephemeral: false, text, keyboard }
}

/// The review before a task is created.
pub fn wizard_review_card(entity: Option<&Entity>, task: &CopyTask, fixed: u64, settings: &TradeSettings, server_live: bool) -> Card {
    let trader = entity.map(|e| format!("E#{} {}", e.id, esc(&e.label))).unwrap_or_else(|| "not chosen".to_string());
    let text = [
        head("🧾", "Review"),
        String::new(),
        format!("Trader: <b>{trader}</b>"),
        format!("Size: <b>{}</b>", size_summary(task, fixed, settings, server_live)),
        format!("What to copy: <b>{}</b>", task.mode.0.describe()),
        format!("Min market cap: <b>{}</b>", task.min_mc_usd.map(crate::trade::task::usd_short).unwrap_or_else(|| "off".to_string())),
        format!("Copies: <b>{}</b>", if settings.live && server_live { "Live" } else { "Paper" }),
        String::new(),
        hint("Change anything later on the task page. Stop loss, take profit and max hold are your Defaults."),
    ]
    .join("\n");
    let keyboard = vec![vec![Button::callback("✓ Create task", "wz:go").success()], wizard_nav(Some(5))];
    Card { ephemeral: false, text, keyboard }
}

/// What a task has done for the user.
pub struct TaskStats {
    pub invested: u64,
    pub realised: i64,
    pub copies: usize,
    pub open: usize,
}

/// A copy task's page, after Dawn's.
#[allow(clippy::too_many_arguments)]
pub fn task_page_card(entity: &Entity, follow: FollowMode, task: &CopyTask, fixed: u64, settings: &TradeSettings, server_live: bool, linked: usize, stats: &TaskStats) -> Card {
    let status = match follow {
        FollowMode::Auto => format!("🟢 Running · {}", if settings.live && server_live { "live" } else { "paper" }),
        FollowMode::Cards => "⏸ Paused: cards keep coming, no copies".to_string(),
        FollowMode::Off => "⚪ Not following".to_string(),
    };
    let lines = [
        format!("📈 <b>E#{} {}</b>", entity.id, esc(&entity.label)),
        String::new(),
        "<b>Status</b>".to_string(),
        format!("└ {status}"),
        "<b>Trader</b>".to_string(),
        format!("└ {} · every wallet proven to be theirs is copied", count(linked, "linked wallet", "linked wallets")),
        "<b>Size</b>".to_string(),
        format!("├ {}", size_summary(task, fixed, settings, server_live)),
        format!("└ What to copy: {}", task.mode.0.describe()),
        "<b>Filters</b>".to_string(),
        format!("└ Min market cap: {}", task.min_mc_usd.map(crate::trade::task::usd_short).unwrap_or_else(|| "off".to_string())),
        "<b>Your performance</b>".to_string(),
        format!("├ Invested: {}", sol_text(stats.invested)),
        format!("├ Realised: {}", signed_sol(stats.realised)),
        format!("└ Copies: {} · {} open", stats.copies, stats.open),
    ];
    let id = entity.id;
    let pause = if follow == FollowMode::Auto { Button::callback("⏸ Pause", format!("tp:{id}:pause")).danger() } else { Button::callback("▶️ Resume", format!("tp:{id}:resume")).success() };
    let keyboard = vec![
        vec![pause, Button::callback("⚙️ Settings", format!("cp:{id}"))],
        vec![Button::callback("🎯 Target wallets", format!("e:{id}")), Button::callback("📋 Activity", format!("ta:{id}"))],
        vec![Button::callback("🗑 Delete", format!("td:{id}")).danger()],
        vec![Button::callback("« Copy trading", "m:copy")],
    ];
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

/// A task's copies, newest first.
pub fn task_activity_card(entity: EntityId, positions: &[Position]) -> Card {
    let mut lines = vec![head("📋", &format!("Activity · E#{entity}"))];
    if positions.is_empty() {
        lines.push(hint(&format!("No copies of E#{entity} yet.")));
    }
    for p in positions {
        let result = match p.status {
            PositionStatus::Closed => signed_sol(p.pnl_lamports()),
            PositionStatus::Failed => "failed".to_string(),
            _ => "open".to_string(),
        };
        lines.push(format!("#{} · {} · {} · in {} · {}", p.id, mint_link(&p.mint), mode_word(p.mode), sol_text(p.entry_lamports), result));
    }
    Card { ephemeral: false, text: lines.join("\n"), keyboard: vec![vec![Button::callback("« Task", format!("tk:{entity}"))]] }
}

/// Asks before a task is deleted.
pub fn task_delete_card(entity: EntityId) -> Card {
    let text =
        [head("🗑", &format!("Delete the task for E#{entity}?")), "Copies of it stop, cards stop, and its settings are removed. Copies already open stay open until their own exits.".to_string()]
            .join("\n");
    Card { ephemeral: false, text, keyboard: vec![vec![Button::callback("Yes, delete", format!("td:{entity}:yes")).danger(), Button::callback("« Back", format!("tk:{entity}"))]] }
}

/// What the leader spent on a signal: `0.101 SOL` or `$16.75`.
fn spent_text(signal: &Signal) -> String {
    match signal.quote {
        Quote::Sol => format!("{} SOL", fmt_units(signal.quote_amount_raw, 9, 4)),
        Quote::Usdc | Quote::Usdt => usd_text(signal.quote_amount_raw),
    }
}

/// A buy the follower's copy left alone, and why.
pub fn skip_card(entity: EntityId, label: &str, why: &str, signal: Option<&Signal>, market_cap: Option<u64>) -> Card {
    let mut lines = vec![format!("⏭️ <b>Copy skipped</b> · E#{entity} {}", esc(label)), format!("├ Reason: {}", esc(why))];
    if let Some(signal) = signal {
        let cap = market_cap.map(|c| format!(" · Entry MC: <b>{}</b>", crate::trade::task::usd_short(c))).unwrap_or_default();
        lines.push(format!("└ {}{cap} · Leader bought: <b>{}</b> · {}", mint_link(&signal.mint), spent_text(signal), fmt_compact(signal.token_amount_raw, signal.decimals)));
    }
    let keyboard = vec![vec![Button::callback("⚙️ Copy settings", format!("cp:{entity}")), Button::callback(format!("E#{entity}"), format!("e:{entity}"))]];
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

/// What happened to a copy when it was opened.
pub fn copy_card(position: &Position) -> Card {
    let token = mint_link(&position.mint);
    let note = if position.note.is_empty() { String::new() } else { format!("\n{}", hint(&esc(&position.note))) };
    let text = match position.status {
        PositionStatus::Open => format!(
            "✅ <b>Copied ({})</b> · E#{} · #{}\n{} → {} {token}{note}",
            mode_word(position.mode),
            position.entity_id,
            position.id,
            sol_text(position.entry_lamports),
            fmt_compact(position.tokens_raw, position.decimals),
        ),
        PositionStatus::Unconfirmed => {
            format!("⏳ <b>Copy sent ({})</b> · E#{} · #{}\n{} for {token}{note}", mode_word(position.mode), position.entity_id, position.id, sol_text(position.entry_lamports))
        }
        _ => format!("⚠️ <b>Not copied ({})</b> · E#{}\n{token}{note}", mode_word(position.mode), position.entity_id),
    };
    let mut row = vec![Button::url("Chart", chart_url(&position.mint))];
    if position.status == PositionStatus::Open {
        row.push(Button::callback("Close", format!("z:{}", position.id)).danger());
    }
    if let Some(signature) = &position.open_signature {
        row.push(Button::url("Transaction", tx_url(signature)));
    }
    Card { ephemeral: false, text, keyboard: vec![row] }
}

fn reason_text(reason: &str) -> &'static str {
    match reason {
        "take_profit" => "🎯 Take profit",
        "stop_loss" => "🛑 Stop loss",
        "max_hold" => "⏰ Max hold",
        "source_exit" => "🚪 The entity sold",
        "breakeven" => "⚖️ Break-even: the share held while down",
        "manual" => "✂️ Closed by you",
        _ => "✂️ Closed",
    }
}

/// A sell of part or all of a position.
pub fn exit_card(position: &Position, reason: &str) -> Card {
    let token = mint_link(&position.mint);
    let text = if position.status == PositionStatus::Closed {
        format!(
            "{} · #{} ({})\n{token} · E#{}\nin {} · out {}\n{} <b>{}</b>",
            reason_text(reason),
            position.id,
            mode_word(position.mode),
            position.entity_id,
            sol_text(position.entry_lamports),
            sol_text(position.exit_lamports),
            result_dot(position.pnl_lamports()),
            pnl_text(position)
        )
    } else {
        format!(
            "{} · part of #{} ({})\n{token} · {} left · {} back so far",
            reason_text(reason),
            position.id,
            mode_word(position.mode),
            fmt_compact(position.tokens_left, position.decimals),
            sol_text(position.exit_lamports)
        )
    };
    let mut row = vec![Button::url("Chart", chart_url(&position.mint))];
    if position.is_open() {
        row.push(Button::callback("Close the rest", format!("z:{}", position.id)).danger());
    }
    Card { ephemeral: false, text, keyboard: vec![row] }
}

pub fn bait_card(entity: &Entity, wallet: &str, mint: &str) -> Card {
    Card {
        ephemeral: false,
        text: format!(
            "🚩 <b>{}</b> is flagged as <b>bait</b>\nA wallet tied to it, {}, sold {} minutes after the entity bought it. Auto-copy of this entity is stopped.\n{}",
            esc(&entity.tag()),
            addr_link(wallet),
            mint_link(mint),
            hint(&format!("An admin can clear the flag with <code>/copyable {} auto</code>.", entity.id))
        ),
        keyboard: vec![vec![Button::callback(format!("E#{}", entity.id), format!("e:{}", entity.id)), Button::url("Chart", chart_url(mint))]],
    }
}

pub fn positions_card(positions: &[Position], now: i64) -> Card {
    let open: Vec<&Position> = positions.iter().filter(|p| p.is_open()).collect();
    if open.is_empty() {
        return Card::text(format!("{}\n{}\n{}", head("📂", "Positions"), hint("No open positions."), updated(now)));
    }
    let staked: u64 = open.iter().map(|p| p.entry_lamports).sum();
    let mut lines = vec![head("📂", &format!("Open positions ({})", open.len())), hint(&format!("{} in · tap Close to sell", sol_text(staked))), String::new()];
    let mut keyboard: Vec<Vec<Button>> = Vec::new();
    for position in open.iter().take(30) {
        lines.push(format!(
            "<b>#{}</b> · {} · E#{} · {} · {} in · {} · {} ago",
            position.id,
            mode_word(position.mode),
            position.entity_id,
            mint_link(&position.mint),
            sol_text(position.entry_lamports),
            position.status,
            ago(now - position.opened_at),
        ));
        if position.status == PositionStatus::Open {
            if keyboard.last().is_none_or(|row| row.len() >= 3) {
                keyboard.push(Vec::new());
            }
            if let Some(row) = keyboard.last_mut() {
                row.push(Button::callback(format!("Close #{}", position.id), format!("z:{}", position.id)).danger());
            }
        }
    }
    lines.push(String::new());
    lines.push(updated(now));
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

pub fn pnl_card(positions: &[Position]) -> Card {
    let mut lines = vec![head("📊", "Results"), String::new()];
    for mode in [PositionMode::Live, PositionMode::Paper] {
        let closed: Vec<&Position> = positions.iter().filter(|p| p.mode == mode && p.status == PositionStatus::Closed).collect();
        let pnl: i64 = closed.iter().map(|p| p.pnl_lamports()).sum();
        let wins = closed.iter().filter(|p| p.pnl_lamports() > 0).count();
        let spent: u64 = closed.iter().map(|p| p.entry_lamports).sum();
        let rate = if closed.is_empty() { String::new() } else { format!(" ({:.0}%)", wins as f64 * 100.0 / closed.len() as f64) };
        lines.push(format!("{} {}: {} closed · {} won{rate} · {} in · <b>{}</b>", result_dot(pnl), mode_word(mode), closed.len(), wins, sol_text(spent), signed_sol(pnl)));
    }
    let failed = positions.iter().filter(|p| p.status == PositionStatus::Failed).count();
    let open = positions.iter().filter(|p| p.is_open()).count();
    lines.push(hint(&format!("{open} open · {failed} not filled")));
    let recent: Vec<String> = positions
        .iter()
        .filter(|p| p.status == PositionStatus::Closed)
        .take(8)
        .map(|p| format!("{} #{} {} {} · {}", result_dot(p.pnl_lamports()), p.id, mode_word(p.mode), mint_link(&p.mint), pnl_text(p)))
        .collect();
    if !recent.is_empty() {
        section(&mut lines, "Latest closed");
        lines.extend(fold(recent));
    }
    Card { ephemeral: false, text: lines.join("\n"), keyboard: vec![vec![Button::callback("📂 Positions", "m:positions"), Button::callback("🧾 Paper by entity", "m:paper")]] }
}

/// `/paper`: how a delayed copy of each entity would have done.
pub fn paper_card(rows: &[(Entity, Copyability)]) -> Card {
    if rows.is_empty() {
        return Card::text(format!("{}\n{}", head("🧾", "Paper copies"), hint("No entities yet.")));
    }
    let mut lines =
        vec![head("🧾", "Paper copies by entity"), hint("Every buy is copied on paper at the price the bot could have got. An entity becomes copyable when it passes every check."), String::new()];
    for (entity, c) in rows.iter().take(30) {
        let failures = c.failures();
        let (icon, verdict) = if entity.copyable {
            ("✅", "copyable".to_string())
        } else if failures.is_empty() {
            ("🟢", "passes; promoted at the next check".to_string())
        } else {
            ("⏳", failures.join("; "))
        };
        lines.push(format!("{icon} <b>{}</b> · {} closed · {} · median hold {}\n  {}", esc(&entity.tag()), c.closed, signed_sol(c.pnl_lamports), ago(c.median_hold_s), hint(&esc(&verdict))));
    }
    Card::text(lines.join("\n"))
}

fn opt<T: std::fmt::Display>(value: Option<T>, unit: &str) -> String {
    value.map(|v| format!("{v}{unit}")).unwrap_or_else(|| "off".to_string())
}

/// mntin's Mint Config, for copying: the card is a short summary, and every
/// setting is a button that says its value. A tap asks for a new value,
/// which can be anything `/set` takes; toggles flip on the tap.
pub fn settings_card(settings: &TradeSettings, live_enabled: bool, wallet: Option<&TradingWallet>) -> Card {
    let mode = match (settings.live, live_enabled) {
        (true, true) => "🔴 Mode: LIVE: real orders",
        (true, false) => "📄 Mode: paper (you chose live, but the server's live switch is off)",
        (false, _) => "📄 Mode: paper",
    };
    let size = sol_text(settings.size_lamports);
    let daily = settings.daily_cap_lamports.map(sol_text).unwrap_or_else(|| "off".to_string());
    let slippage = settings.slippage_bps.map(|b| format!("{b} bps")).unwrap_or_else(|| "auto".to_string());
    let entities = settings.min_entities.max(2);
    let window = settings.window_min.max(1);
    let mut lines = vec![head("⚙️", "Copy settings"), mode.to_string()];
    lines.extend(tree(vec![
        format!("Size per copy: {size}"),
        format!("Take profit: {} · stop loss: {} · max hold: {}", opt(settings.tp_pct, "%"), opt(settings.sl_pct, "%"), opt(settings.max_hold_min, " min")),
        format!("Open positions limit: {} · daily budget: {daily}", opt(settings.max_open, "")),
        format!("Ignore entity buys under: {}", sol_text(settings.min_source_lamports)),
        format!("Slippage: {slippage}"),
        format!("Consensus: {entities} entities within {window} min · required to copy: {}", if settings.require_consensus { "yes" } else { "no" }),
        match wallet {
            Some(wallet) => format!("Trading wallet: {}", addr_link(&wallet.address)),
            None => "Trading wallet: none".to_string(),
        },
    ]));
    lines.push(String::new());
    lines.push(hint("Tap a setting to change it. <code>/set KEY VALUE</code> works too. Copying is per entity: <code>/follow ID auto</code>, or <code>/follow ID auto 0.1</code> for its own size."));

    let tick = |on: bool| if on { "✅ " } else { "" };
    let ask = |text: String, key: &str| Button::callback(text, format!("p:{key}"));
    let mut live = Button::callback(format!("{}🔴 Live", tick(settings.live)), "s:live:on");
    if !settings.live {
        live = live.danger();
    }
    let keyboard = vec![
        vec![Button::callback(format!("{}📄 Paper", tick(!settings.live)), "s:live:off"), live],
        vec![ask(format!("💰 Size: {size}"), "size"), ask(format!("🎯 TP: {}", opt(settings.tp_pct, "%")), "tp")],
        vec![ask(format!("🛑 SL: {}", opt(settings.sl_pct, "%")), "sl"), ask(format!("⏰ Hold: {}", opt(settings.max_hold_min, " min")), "hold")],
        vec![ask(format!("📦 Max open: {}", opt(settings.max_open, "")), "maxopen"), ask(format!("📅 Daily: {daily}"), "daily")],
        vec![ask(format!("🪙 Min buy: {}", sol_text(settings.min_source_lamports)), "minsource"), ask(format!("💧 Slippage: {slippage}"), "slippage")],
        vec![ask(format!("🤝 Entities: {entities}"), "entities"), ask(format!("⏱ Window: {window} min"), "window")],
        vec![Button::callback(format!("{}Consensus required", tick(settings.require_consensus)), format!("s:consensus:{}", if settings.require_consensus { "off" } else { "on" }))],
        vec![Button::callback(
            match wallet {
                Some(wallet) => format!("👛 Wallet: {}", short(&wallet.address)),
                None => "👛 Wallet: none".to_string(),
            },
            "m:wallets",
        )],
    ];
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

/// The current value of a setting, as its prompt shows it.
pub fn setting_now(settings: &TradeSettings, key: &str) -> Option<String> {
    Some(match key {
        "size" => sol_text(settings.size_lamports),
        "tp" => opt(settings.tp_pct, "%"),
        "sl" => opt(settings.sl_pct, "%"),
        "hold" => opt(settings.max_hold_min, " min"),
        "maxopen" => opt(settings.max_open, ""),
        "daily" => settings.daily_cap_lamports.map(sol_text).unwrap_or_else(|| "off".to_string()),
        "minsource" => sol_text(settings.min_source_lamports),
        "slippage" => settings.slippage_bps.map(|b| format!("{b} bps")).unwrap_or_else(|| "auto".to_string()),
        "entities" => settings.min_entities.max(2).to_string(),
        "window" => format!("{} min", settings.window_min.max(1)),
        "bankroll" => sol_text(settings.bankroll_lamports),
        _ => return None,
    })
}

/// `/weights`: how often each score band and each signal turned out right.
pub fn weights_card(table: &Table, is_admin: bool) -> Card {
    let mut lines = vec![
        head("⚖️", "Calibration"),
        hint(&format!("{} settled by proof or an admin · {} still open · {} proofs (score-linked wallets are copied from 30)", table.settled, table.open, table.proofs)),
    ];
    if table.settled == 0 {
        lines.push(String::new());
        lines.push("Nothing to grade yet. A candidate is graded when proof or an admin settles it.".to_string());
    }
    let rate = |right: u32, wrong: u32| if right + wrong == 0 { String::new() } else { format!(" · {:.0}%", right as f64 * 100.0 / (right + wrong) as f64) };
    if !table.bands.is_empty() {
        section(&mut lines, "By score when first proposed");
        for line in &table.bands {
            lines.push(format!("• {}: {} right, {} wrong{}", line.name, line.right, line.wrong, rate(line.right, line.wrong)));
        }
    }
    if !table.kinds.is_empty() {
        section(&mut lines, "By signal");
        let rows = table
            .kinds
            .iter()
            .map(|line| {
                let points = match (line.current, line.proposed) {
                    (Some(now), Some(next)) if now != next => format!(" · now {} → measured {}", signed(now), signed(next)),
                    (Some(now), Some(_)) => format!(" · {} (measured the same)", signed(now)),
                    (Some(now), None) => format!(" · {} (too few to measure)", signed(now)),
                    _ => String::new(),
                };
                format!("• {}: {} right, {} wrong{points}", line.name, line.right, line.wrong)
            })
            .collect();
        lines.extend(fold(rows));
    }
    let changes = table.kinds.iter().any(|l| matches!((l.current, l.proposed), (Some(a), Some(b)) if a != b));
    if changes && is_admin {
        lines.push(String::new());
        lines.push(hint("<code>/weights apply</code> puts the measured points in force. Each signal is measured on its own, not fitted jointly."));
        return Card { ephemeral: false, text: lines.join("\n"), keyboard: vec![vec![Button::callback("Apply measured points", "m:weights apply")]] };
    }
    Card::text(lines.join("\n"))
}
