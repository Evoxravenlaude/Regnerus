//! The forensics screens, in the order a case is worked:
//!
//! ```text
//! paste a wallet ─▶ trader page ─▶ deposit address ─▶ its payers ─▶ one wallet
//!                       │  (cash-outs: exchange ▸ deposit address)        │
//!                       ├▶ to check: possible wallets, funded-not-used    ├▶ behaviour
//!                       ├▶ linked wallets                                 └▶ history
//!                       ├▶ money in & out: everyone it paid or was paid by
//!                       └▶ trades
//! ```
//!
//! Pure functions: data in, a `Card` out. Every card says what it is on its
//! first line, then the few facts that matter, at most one italic line of
//! explanation, and buttons for the rest. Plain words throughout: a trader
//! (E#1), a linked or possible wallet, a deposit address at an exchange,
//! watched. Points and families stay behind the wallet card.
//!
//! A screen opened from a list carries a short `from` tag in its button
//! data, so « Back returns there without the bot remembering anything:
//! `t` traders, `c` to check (all), `u` exchanges to name, `b<id>` an
//! audit, `e<id>` a trader page, `x<id>` its cash-outs, `k<id>` its to-check
//! list, `l<id>` its wallets, `f<id>` its money in & out, `d<prefix>` a
//! deposit address (its first eight characters: an address and a tag must
//! fit Telegram's 64 bytes).

use std::collections::BTreeMap;

use crate::bot::cards::{
    PAGE_SIZE, account_url, addr_link, capitalised, fold, head, hint, link, mint_link, page_bounds, page_row, pager, pairs, sol_text, swap_line, trade_line, tree, tx_url, usd_text,
};
use crate::bot::telegram::{Button, Card};
use crate::identity::remove::Removal;
use crate::identity::score::{LINK_AT, Verdict, describe, kind};
use crate::model::*;
use crate::trail::UNNAMED;
use crate::trail::payers::{Born, Payer, Profile};
use crate::trail::walk::WalkReport;
use crate::util::{ago, count, esc, fmt_compact, fmt_units, is_solana_address, short};

/// Exchanges offered as buttons when a deposit address needs its exchange
/// named. A button's data carries the index, so the order is fixed.
pub const EXCHANGES: &[&str] = &["Binance", "Bybit", "OKX", "Coinbase", "Kraken", "KuCoin", "Bitget", "Gate", "MEXC"];

/// Characters of a deposit address a `d` tag keeps.
pub const PREFIX: usize = 8;

// ---- words ----

/// An exchange's name as people write it: `bybit` is Bybit, `okx 2` is OKX.
pub fn exchange_title(name: &str) -> String {
    let first = name.split_whitespace().next().unwrap_or("");
    if first.is_empty() || first == UNNAMED {
        return "Unknown exchange".to_string();
    }
    EXCHANGES.iter().copied().find(|known| known.eq_ignore_ascii_case(first)).or_else(|| crate::chain::solana::exchanges::written(first)).map(str::to_string).unwrap_or_else(|| capitalised(first))
}

/// SOL in a list: at most three decimals, and never a bare zero.
fn sol_short(lamports: u64) -> String {
    let text = fmt_units(lamports, 9, 3);
    if text == "0" && lamports > 0 { "<0.001 SOL".to_string() } else { format!("{text} SOL") }
}

/// What was paid: `2.1 SOL`, `$15.00`, both, or nothing when only tokens moved.
pub fn money(lamports: u64, usd_raw: u64) -> String {
    match (lamports, usd_raw) {
        (0, 0) => String::new(),
        (lamports, 0) => sol_short(lamports),
        (0, usd) => usd_text(usd),
        (lamports, usd) => format!("{} + {}", sol_short(lamports), usd_text(usd)),
    }
}

/// `3d old`, or `busy` for a wallet with more history than one listing.
pub fn age_text(born: Option<&Born>, now: i64) -> Option<String> {
    let born = born?;
    match born.age(now) {
        Some(age) => Some(format!("{} old", ago(age))),
        None if born.full => Some("busy".to_string()),
        None => None,
    }
}

/// A deposit address's standing, as an icon and a word.
pub fn deposit_state(status: DepositStatus, unnamed: bool) -> (&'static str, &'static str) {
    match (status, unnamed) {
        (DepositStatus::Qualified, _) => ("👁", "watched"),
        (DepositStatus::Pending, true) => ("❓", "needs a name"),
        (DepositStatus::Pending, false) => ("🧭", "lead"),
        (DepositStatus::Rejected, _) => ("✕", "shared"),
        (DepositStatus::Unwatched, _) => ("🚫", "not watched"),
        (DepositStatus::Removed, _) => ("🗑", "removed"),
    }
}

/// Asked before a deposit address is removed from a trader: what goes with it.
pub fn remove_deposit_card(address: &str, entity: EntityId, proofs: usize, from: Option<&str>) -> Card {
    let from = tail(from);
    let lines = [
        format!("🗑 <b>Remove this deposit address from E#{entity}?</b>"),
        addr_link(address),
        String::new(),
        "It leaves the stream and the trader's pages, and is not picked up again.".to_string(),
        match proofs {
            0 => "No wallet is linked for paying into it.".to_string(),
            n => format!("{} linked for paying into it {} judged again without it: one with nothing else to go on is unlinked.", count(n, "wallet", "wallets"), if n == 1 { "is" } else { "are" }),
        },
        hint("To only stop new links and keep what was found, use 🚫 Stop watching. A removed address can be put back."),
    ];
    let keyboard = vec![vec![Button::callback("🗑 Yes, remove it", format!("ud:{address}{from}")).danger(), Button::callback("« Back", format!("dp:{address}:v{from}"))]];
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

/// One reason, in the few words a list has room for.
pub fn reason(kind_name: &str) -> &'static str {
    match kind_name {
        kind::ROOT => "the wallet it started from",
        kind::ADMIN_LINK | kind::ADMIN_CONFIRM => "an admin said so",
        kind::DEPOSIT_PROOF => "paid into its deposit address",
        kind::TOKEN_HANDOFF => "got its tokens and sold them",
        kind::DIRECT_FUNDING => "first funds came from it",
        kind::FUNDED_LINKED => "gave it its first funds",
        kind::SHARED_SINK => "pays the same address",
        kind::TWO_WAY => "money went both ways with it",
        kind::CEX_HOP_TIGHT | kind::CEX_HOP_LOOSE | kind::CEX_HOP_WEAK => "exchange withdrawal fits its deposit",
        kind::HABIT => "funded the same way",
        kind::COBUY_SLOTS | kind::COBUY_MINUTE => "buys alongside it",
        kind::ROTATION => "started as an old wallet stopped",
        kind::FINGERPRINT => "builds transactions the same way",
        kind::OTHER_DEPOSIT => "has its own deposit address",
        kind::AI_REVIEW => "the AI reviewer's vote",
        _ => "evidence",
    }
}

/// How a linked wallet came to be linked.
fn how_linked(by: Option<LinkedBy>, score: i32) -> String {
    match by {
        Some(LinkedBy::Root) => "the wallet it was started from".to_string(),
        Some(LinkedBy::Proof) => "linked by proof: it paid into the trader's deposit address".to_string(),
        Some(LinkedBy::Score) => format!("linked by score ({score})"),
        Some(LinkedBy::Review) => format!("linked by score ({score}) with the AI reviewer's vote: alerts only, no copies, until more evidence agrees"),
        Some(LinkedBy::Admin) => "linked by an admin".to_string(),
        None => "linked".to_string(),
    }
}

/// « Back for a screen opened with this `from` tag: its words and its data.
pub fn back_of(from: &str) -> Option<(String, String)> {
    let mut chars = from.chars();
    let tag = chars.next()?;
    let rest: String = chars.collect();
    Some(match tag {
        't' => ("« Traders".to_string(), "m:entities".to_string()),
        'c' => ("« To check".to_string(), "m:candidates".to_string()),
        'u' => ("« To name".to_string(), "m:unnamed".to_string()),
        'b' if !rest.is_empty() => ("« Audit".to_string(), format!("bt:{rest}")),
        'e' if !rest.is_empty() => (format!("« E#{rest}"), format!("ev:{rest}")),
        'x' if !rest.is_empty() => ("« Cash-outs".to_string(), format!("xc:{rest}")),
        // A page of a list is `id.page`, a list of the Money page `id.list.page`:
        // dots, since a colon ends the tag in button data.
        'k' if !rest.is_empty() => ("« To check".to_string(), format!("tc:{}", rest.replace('.', ":"))),
        'l' if !rest.is_empty() => ("« Wallets".to_string(), format!("lw:{rest}")),
        'f' if !rest.is_empty() => ("« Money".to_string(), format!("mt:{}", rest.replace('.', ":"))),
        'd' if !rest.is_empty() => ("« Deposit".to_string(), format!("dp:{rest}:v")),
        _ => return None,
    })
}

fn back_row(from: Option<&str>) -> Option<Vec<Button>> {
    from.and_then(back_of).map(|(text, data)| vec![Button::callback(text, data)])
}

/// `:from`, or nothing.
fn tail(from: Option<&str>) -> String {
    from.map(|f| format!(":{f}")).unwrap_or_default()
}

/// The `d` tag of a deposit address.
pub fn deposit_tag(deposit: &str) -> String {
    format!("d{}", deposit.chars().take(PREFIX).collect::<String>())
}

/// Every Solana address in a text, in order, once each.
pub fn addresses_in(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for token in text.split(|c: char| !c.is_ascii_alphanumeric()) {
        if is_solana_address(token) && !found.iter().any(|f| f == token) {
            found.push(token.to_string());
        }
    }
    found
}

// ---- the trader page ----

/// One deposit address, as the cash-out lists show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DepositRow {
    pub address: String,
    pub status: DepositStatus,
    pub unnamed: bool,
    pub payers: usize,
    pub lamports: u64,
    pub usd_raw: u64,
}

/// An exchange (or a busy service nobody has named) and the trader's deposit addresses there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cashout {
    /// As people write it, or "Unknown exchange".
    pub exchange: String,
    /// Where its deposit addresses empty: the hot wallet, or the unnamed service.
    pub hub: Option<String>,
    pub named: bool,
    pub deposits: Vec<DepositRow>,
}

fn deposit_line(row: &DepositRow, last: bool) -> String {
    let (icon, word) = deposit_state(row.status, row.unnamed);
    let paid = money(row.lamports, row.usd_raw);
    let paid = if paid.is_empty() { String::new() } else { format!(" · {paid}") };
    format!("{} 📥 {} · {icon} {word} · {}{paid}", if last { '└' } else { '├' }, addr_link(&row.address), count(row.payers, "payer", "payers"))
}

/// The cash-outs grouped by exchange: a bold line per exchange, its deposit addresses under it.
fn cashout_lines(cashouts: &[Cashout]) -> Vec<String> {
    let mut lines = Vec::new();
    for cashout in cashouts {
        let hub = cashout.hub.as_deref().map(|h| format!(" · {}", addr_link(h))).unwrap_or_default();
        let name = if cashout.named { format!("<b>{}</b>", esc(&cashout.exchange)) } else { "<b>❓ Unknown exchange</b>".to_string() };
        lines.push(format!("{name}{hub}"));
        let n = cashout.deposits.len();
        for (i, row) in cashout.deposits.iter().enumerate() {
            lines.push(deposit_line(row, i + 1 == n));
        }
    }
    lines
}

/// A deposit address's button: what it is, where, and which one.
fn deposit_button(cashout: &Cashout, row: &DepositRow, from: &str) -> Button {
    let (icon, _) = deposit_state(row.status, row.unnamed);
    let place = if cashout.named { format!("{} · ", cashout.exchange) } else { String::new() };
    Button::callback(format!("{icon} {place}{}", short(&row.address)), format!("dp:{}:v:{from}", row.address))
}

pub struct TraderView {
    pub entity: Entity,
    pub follow: FollowMode,
    pub linked: usize,
    /// The root wallet, where its trail starts.
    pub root: Option<String>,
    /// "Funded by …" as HTML; `None` while it is being looked up.
    pub funder: Option<String>,
    pub cashouts: Vec<Cashout>,
    /// Deposit addresses with too many payers to be the trader's own.
    pub shared: usize,
    /// A trail has been walked from its root.
    pub scanned: bool,
    /// The scan queued when it was tracked has not finished.
    pub scanning: bool,
    /// Its whole history is being read, or what that queued is still running.
    pub reading: bool,
    /// The reading is switched on: the Money page has something to show.
    pub money: bool,
    pub to_check: usize,
    pub unused: usize,
    pub last_trade: Option<Trade>,
    pub brain: bool,
    /// An admin is looking: they can remove the trader.
    pub is_admin: bool,
    pub banner: Option<String>,
    pub from: Option<String>,
    pub now: i64,
}

/// A trader (an entity): who funded it, where it cashes out, what is left
/// to check. The page a pasted wallet opens, and the hub of its case.
pub fn trader_card(view: &TraderView) -> Card {
    let entity = &view.entity;
    let mut lines = Vec::new();
    if let Some(banner) = &view.banner {
        lines.push(banner.clone());
        lines.push(String::new());
    }
    let status = if entity.status == EntityStatus::Tracking { " · tracking".to_string() } else { format!(" · {}", entity.status) };
    let flag = if entity.bait {
        " · 🚩 bait"
    } else if entity.copyable {
        " · ✅ copyable"
    } else {
        ""
    };
    let follow = match view.follow {
        FollowMode::Off => "🔕 not followed",
        FollowMode::Cards => "🔔 followed",
        FollowMode::Auto => "⚡ auto-copy",
    };
    lines.push(format!("👤 <b>{}</b>{status} · {follow}{flag}", esc(&entity.tag())));
    let root = view.root.as_deref().map(|r| format!(" · started from {}", addr_link(r))).unwrap_or_default();
    lines.push(format!("🔗 {}{root}", count(view.linked, "wallet", "wallets")));
    lines.push(format!("💸 {}", view.funder.as_deref().unwrap_or("Funded by: being looked up")));
    if view.scanning {
        lines.push(hint("⏳ Scanning its trail. The result lands on this card."));
    } else if view.reading {
        lines.push(hint("⏳ Reading its whole history for its other wallets. What it finds lands on this card."));
    }
    lines.push(String::new());
    if view.cashouts.is_empty() {
        if !view.scanning {
            lines.push(if view.scanned { "🏦 Cash-outs: none found yet".to_string() } else { "🏦 Cash-outs: not scanned yet · tap 🧭 Trail".to_string() });
        }
    } else {
        lines.push("<b>🏦 Cash-outs</b>".to_string());
        lines.extend(cashout_lines(&view.cashouts));
    }
    if view.shared > 0 {
        lines.push(hint(&format!("+ {} paid by too many wallets to be its own", count(view.shared, "address", "addresses"))));
    }
    let unused = if view.unused > 0 { format!(" · ⏳ funded, not used: {}", view.unused) } else { String::new() };
    lines.push(format!("🟡 To check: <b>{}</b>{unused}", view.to_check));
    if let Some(trade) = &view.last_trade {
        let when = trade.block_time.unwrap_or(trade.seen_at);
        let side = if trade.side == Side::Buy { "🟢" } else { "🔴" };
        lines.push(format!("📈 Last trade {} ago: {side} {}", ago(view.now - when), swap_line(trade.side, trade.quote, trade.quote_amount_raw, trade.token_amount_raw, trade.decimals, &trade.mint)));
    }

    let id = entity.id;
    let mut keyboard = Vec::new();
    let all: Vec<(&Cashout, &DepositRow)> = view.cashouts.iter().flat_map(|c| c.deposits.iter().map(move |d| (c, d))).collect();
    let here = format!("e{id}");
    keyboard.extend(pairs(all.iter().take(4).map(|(c, d)| deposit_button(c, d, &here)).collect()));
    if all.len() > 4 || view.shared > 0 {
        keyboard.push(vec![Button::callback(format!("🏦 All cash-outs ({})", all.len() + view.shared), format!("xc:{id}"))]);
    }
    keyboard.push(vec![Button::callback(crate::bot::cards::counted("🟡 To check", view.to_check), format!("tc:{id}")), Button::callback(format!("🔗 Wallets ({})", view.linked), format!("lw:{id}"))]);
    let mut row = vec![Button::callback("📈 Trades", format!("tr:{id}"))];
    if view.money {
        row.push(Button::callback("🧾 Money", format!("mt:{id}")));
    }
    if let Some(root) = &view.root {
        row.push(Button::callback("🧭 Trail", format!("t:{root}")));
    }
    if view.brain {
        row.push(Button::callback("🧠 Ask", format!("p:ask:{id}")));
    }
    keyboard.push(row);
    keyboard.push(match view.follow {
        FollowMode::Off => vec![Button::callback("🔔 Follow", format!("f:{id}:cards")).success()],
        FollowMode::Cards => vec![Button::callback("🔕 Mute", format!("f:{id}:off")), Button::callback("⚡ Auto-copy", format!("f:{id}:auto")).success()],
        FollowMode::Auto => {
            vec![Button::callback("🔕 Mute", format!("f:{id}:off")), Button::callback("🔔 Alerts only", format!("f:{id}:cards")), Button::callback("⚙️ Copy settings", format!("cp:{id}"))]
        }
    });
    let refresh = match &view.from {
        Some(from) => Button::callback("🔄 Refresh", format!("ev:{id}:{from}")),
        None => Button::callback("🔄 Refresh", format!("r:{id}")),
    };
    // A trader opened from a pasted wallet or an alert has no screen behind
    // it: Back goes to the list of traders, so the page is never a dead end.
    let mut last = back_row(view.from.as_deref()).unwrap_or_else(|| vec![Button::callback("« Traders", "m:entities")]);
    last.push(refresh);
    if view.is_admin {
        last.push(Button::callback("🗑 Remove", format!("rq:{id}{}", tail(view.from.as_deref()))).danger());
    }
    keyboard.push(last);
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

/// Asked before a trader is removed for good: what goes with it. While
/// real money is in a copy of it, there is nothing to confirm.
pub fn remove_trader_card(removal: &Removal, from: Option<&str>) -> Card {
    let id = removal.entity.id;
    let mut lines = vec![format!("🗑 <b>Remove {} for good?</b>", esc(&removal.entity.tag())), String::new(), "Everything the bot keeps about it goes:".to_string()];
    let possible = if removal.possible > 0 { format!(" and {} to check", removal.possible) } else { String::new() };
    lines.push(format!("• 🔗 {}{possible}, off the stream", count(removal.linked, "wallet", "wallets")));
    if removal.deposits > 0 {
        lines.push(format!("• 🏦 {} and who pays into {}", count(removal.deposits, "deposit address", "deposit addresses"), if removal.deposits == 1 { "it" } else { "them" }));
    }
    if removal.followers > 0 {
        lines.push(format!("• 🔔 {} and their copy settings for it", count(removal.followers, "follower", "followers")));
    }
    lines.push("• its trades, signals, money history and every proof".to_string());
    if removal.paper_open > 0 {
        lines.push(format!("• 📄 {} still open: closed at the price now", count(removal.paper_open, "paper copy is", "paper copies are")));
    }
    lines.push(String::new());
    let back = Button::callback(
        "« Back",
        match from {
            Some(from) => format!("ev:{id}:{from}"),
            None => format!("e:{id}"),
        },
    );
    if removal.live_open > 0 {
        lines.push(format!(
            "⚠️ <b>{} still open</b> on this trader. Close {} first (/positions): with the trader gone, nothing would follow its sells.",
            count(removal.live_open, "live copy is", "live copies are"),
            if removal.live_open == 1 { "it" } else { "them" }
        ));
        return Card { ephemeral: false, text: lines.join("\n"), keyboard: vec![vec![back]] };
    }
    lines.push(hint(&format!("Its wallets become unknown to the bot: paste one to start the case again from nothing. To only stop watching and keep the case, use /retire {id}. Copies already closed stay in their owners' history.")));
    Card { ephemeral: false, text: lines.join("\n"), keyboard: vec![vec![Button::callback("🗑 Yes, remove it", format!("rd:{id}")).danger(), back]] }
}

/// What the confirm card becomes once the trader is gone.
pub fn removed_trader_card(removal: &Removal) -> Card {
    let mut went = vec![count(removal.linked + removal.possible, "wallet", "wallets")];
    if removal.deposits > 0 {
        went.push(count(removal.deposits, "deposit address", "deposit addresses"));
    }
    if removal.followers > 0 {
        went.push(count(removal.followers, "follower", "followers"));
    }
    let lines = [format!("🗑 <b>{} is removed.</b>", esc(&removal.entity.tag())), format!("Gone with it: {}.", went.join(", ")), hint("Paste one of its wallets to start the case again from nothing.")];
    Card { ephemeral: false, text: lines.join("\n"), keyboard: vec![vec![Button::callback("🏠 Home", "m:home")]] }
}

/// Every cash-out of a trader, grouped by exchange.
pub fn cashouts_card(entity: &Entity, cashouts: &[Cashout], shared: usize, is_admin: bool) -> Card {
    let mut lines = vec![head("🏦", &format!("Cash-outs · {}", esc(&entity.tag())))];
    if cashouts.is_empty() {
        lines.push(hint("None found yet. 🧭 Trail on its page walks its money to the exchanges."));
    } else {
        lines.push(hint("Its own deposit addresses at exchanges. Tap one to see every wallet that pays in."));
        lines.extend(cashout_lines(cashouts));
    }
    if shared > 0 {
        lines.push(hint(&format!("+ {} paid by too many wallets to be its own, left out", count(shared, "address", "addresses"))));
    }
    let from = format!("x{}", entity.id);
    let mut buttons: Vec<Button> = cashouts.iter().flat_map(|c| c.deposits.iter().map(move |d| (c, d))).take(20).map(|(c, d)| deposit_button(c, d, &from)).collect();
    if is_admin {
        for cashout in cashouts.iter().filter(|c| !c.named) {
            if let Some(hub) = &cashout.hub {
                buttons.push(Button::callback(format!("🏷 Name {}", short(hub)), format!("la:{hub}")));
            }
        }
    }
    let mut keyboard = pairs(buttons);
    keyboard.push(vec![Button::callback(format!("« E#{}", entity.id), format!("ev:{}", entity.id))]);
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

// ---- a deposit address and its payers ----

/// Where a payer stands, as the deposit screen shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    /// Linked to this deposit address's trader.
    Theirs,
    /// Linked to another trader.
    Other(EntityId),
    Possible(EntityId, i32),
    Weak(EntityId, i32),
    RuledOut(EntityId),
    /// A labelled service.
    Service(String),
    Unknown,
}

impl Standing {
    fn icon(&self) -> &'static str {
        match self {
            Standing::Theirs => "🔗",
            Standing::Other(_) => "👤",
            Standing::Possible(..) => "🟡",
            Standing::RuledOut(_) => "❌",
            Standing::Service(_) => "🏦",
            Standing::Weak(..) | Standing::Unknown => "⚪",
        }
    }

    fn words(&self) -> String {
        match self {
            Standing::Theirs => String::new(),
            Standing::Other(id) => format!(" · E#{id}'s"),
            Standing::Possible(id, score) => format!(" · maybe E#{id} ({score})"),
            Standing::Weak(_, _) | Standing::Unknown => String::new(),
            Standing::RuledOut(id) => format!(" · not E#{id}'s"),
            Standing::Service(name) => format!(" · {}", esc(name)),
        }
    }
}

pub struct PayerRow {
    pub payer: Payer,
    pub standing: Standing,
    pub born: Option<Born>,
}

pub struct DepositView {
    pub address: String,
    /// As people write it, or "Unknown exchange".
    pub exchange: String,
    pub hub: Option<String>,
    /// The saved deposit address, when its trail was followed from a tracked wallet.
    pub record: Option<DepositAddr>,
    pub entity: Option<Entity>,
    /// The busy address it empties into, while that waits for a name.
    pub held_for: Option<String>,
    /// Already in the order asked for.
    pub rows: Vec<PayerRow>,
    pub newest_first: bool,
    pub is_admin: bool,
    pub from: Option<String>,
    pub now: i64,
}

/// A deposit address: the exchange it belongs to, the trader it belongs to,
/// and every wallet that pays in, by volume or newest first.
pub fn deposit_card(view: &DepositView) -> Card {
    let mut lines = vec![format!("📥 <b>Deposit address</b> {}", addr_link(&view.address))];
    let owner = view.entity.as_ref().map(|e| format!(" · <b>{}</b>", esc(&e.tag()))).unwrap_or_default();
    let hub = view.hub.as_deref().map(|h| format!(" ({})", addr_link(h))).unwrap_or_default();
    let unnamed = view.held_for.is_some() || view.record.as_ref().is_some_and(|r| r.exchange == UNNAMED);
    let (icon, word) = match &view.record {
        Some(record) => deposit_state(record.status, unnamed),
        None => ("⚪", "not saved"),
    };
    lines.push(format!("🏦 {}{hub}{owner} · {icon} {word}", esc(&view.exchange)));
    let who = view.entity.as_ref().map(|e| format!("E#{}", e.id)).unwrap_or_else(|| "its trader".to_string());
    lines.push(hint(&match (view.record.as_ref().map(|r| r.status), unnamed) {
        (Some(DepositStatus::Qualified), _) => format!("Watched: any new wallet that pays in is linked to {who}."),
        (Some(DepositStatus::Pending), true) => "Waiting for the exchange's name. Until then payers get points, not links.".to_string(),
        (Some(DepositStatus::Pending), false) => "A lead further along the trail: payers get points, not links.".to_string(),
        (Some(DepositStatus::Rejected), _) => "Too many payers to be one person's: not used as evidence.".to_string(),
        (Some(DepositStatus::Unwatched), _) => "Not watched: an admin switched it off. New payers are not linked; what was found before stands.".to_string(),
        (Some(DepositStatus::Removed), _) => "Removed by an admin: not counted as this trader's, and the links it had proved were taken back.".to_string(),
        (None, _) => "Not saved to a trader. Track the wallet that paid in to watch it.".to_string(),
    }));
    lines.push(String::new());
    if view.rows.is_empty() {
        lines.push(hint("No payers recorded yet. Tap 🔄 Update to read it now."));
    } else {
        lines.push(format!("<b>Payers ({})</b> · {}", view.rows.len(), if view.newest_first { "newest first" } else { "by volume" }));
        for (i, row) in view.rows.iter().take(PAGE_SIZE).enumerate() {
            let mut parts = vec![format!("{}. {} {}", i + 1, row.standing.icon(), addr_link(&row.payer.wallet))];
            let paid = money(row.payer.lamports, row.payer.usd_raw);
            if !paid.is_empty() {
                parts.push(paid);
            }
            parts.push(count(row.payer.txs.max(1), "payment", "payments"));
            if let Some(age) = age_text(row.born.as_ref(), view.now) {
                parts.push(age);
            }
            lines.push(format!("{}{}", parts.join(" · "), row.standing.words()));
        }
        if view.rows.len() > PAGE_SIZE {
            lines.push(hint(&format!("and {} more", view.rows.len() - PAGE_SIZE)));
        }
        // Every address in full, folded: tap to open, then copy.
        let full: Vec<String> = view.rows.iter().take(PAGE_SIZE).map(|r| format!("<code>{}</code>", r.payer.wallet)).collect();
        lines.push(format!("<blockquote expandable>📋 Addresses\n{}</blockquote>", full.join("\n")));
    }

    let address = &view.address;
    let from = tail(view.from.as_deref());
    let mark = |on: bool, text: &str| if on { format!("✓ {text}") } else { text.to_string() };
    let mut keyboard =
        vec![vec![Button::callback(mark(!view.newest_first, "💰 Volume"), format!("dp:{address}:v{from}")), Button::callback(mark(view.newest_first, "🆕 Newest"), format!("dp:{address}:n{from}"))]];
    let tag = deposit_tag(address);
    let buttons: Vec<Button> =
        view.rows.iter().take(PAGE_SIZE).enumerate().map(|(i, r)| Button::callback(format!("{} · {}", i + 1, short(&r.payer.wallet)), format!("wc:{}:{tag}", r.payer.wallet))).collect();
    keyboard.extend(pairs(buttons));
    if view.is_admin
        && let Some(service) = &view.held_for
    {
        keyboard.push(vec![Button::callback("🏷 Name the exchange", format!("la:{service}:{tag}")).success()]);
    }
    // An admin can take a tripwire off the stream, and put it back.
    if view.is_admin {
        let remove = Button::callback("🗑 Remove", format!("ua:{address}{from}")).danger();
        match view.record.as_ref().map(|r| r.status) {
            Some(DepositStatus::Qualified) => keyboard.push(vec![Button::callback("🚫 Stop watching", format!("uw:{address}{from}")), remove]),
            Some(DepositStatus::Unwatched) => keyboard.push(vec![Button::callback("👁 Watch again", format!("rw:{address}{from}")).success(), remove]),
            Some(DepositStatus::Removed) => keyboard.push(vec![Button::callback("↩️ Put back and watch", format!("rw:{address}{from}")).success()]),
            _ => {}
        }
    }
    keyboard.push(vec![Button::callback("🔄 Update", format!("dr:{address}")), Button::url("↗ Solscan", account_url(address))]);
    if let Some(row) = back_row(view.from.as_deref()) {
        keyboard.push(row);
    } else if let Some(entity) = &view.entity {
        keyboard.push(vec![Button::callback(format!("« E#{}", entity.id), format!("ev:{}", entity.id))]);
    }
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

/// Asks which exchange a deposit address belongs to. The answer labels the
/// address it empties into (the exchange's hot wallet, nobody's wallet), and
/// the deposit address (the trader's own) is watched from then on.
pub fn name_exchange_card(service: &str, deposit: &str, entity: EntityId, label: &str, from: Option<&str>) -> Card {
    let owner = if label.is_empty() { format!("E#{entity}") } else { format!("E#{entity} {}", esc(label)) };
    let text = [
        "🏦 <b>Which exchange is this deposit address at?</b>".to_string(),
        format!("📥 {} ({owner}) empties into {}: a busy address that pays many wallets.", addr_link(deposit), addr_link(service)),
        hint(&format!("Pick it and the deposit address is watched: anyone new who pays in is linked to E#{entity}. Check both on Solscan first.")),
    ]
    .join("\n");
    let mut keyboard: Vec<Vec<Button>> =
        EXCHANGES.chunks(3).enumerate().map(|(row, names)| names.iter().enumerate().map(|(i, name)| Button::callback(*name, format!("lx:{service}:{}", row * 3 + i))).collect()).collect();
    keyboard.push(vec![Button::callback("✏️ Other…", format!("lo:{service}")), Button::callback("🚫 Not an exchange", format!("ln:{service}"))]);
    keyboard.push(vec![Button::url("↗ Deposit", account_url(deposit)), Button::url("↗ Hot wallet", account_url(service))]);
    let mut last = vec![Button::callback("📥 Payers", format!("dp:{deposit}:v"))];
    if let Some((text, data)) = from.and_then(back_of) {
        last.insert(0, Button::callback(text, data));
    }
    keyboard.push(last);
    Card { ephemeral: false, text, keyboard }
}

/// What naming an exchange did, in place of the question.
pub fn named_card(exchange: &str, service: &str, watched: usize, deposits: &[String]) -> Card {
    let mut lines = vec![format!("✅ <b>{}</b> · {} is its hot wallet", esc(&exchange_title(exchange)), addr_link(service))];
    lines.push(match watched {
        0 => hint("No deposit address of a tracked wallet was waiting on this name."),
        n => format!("{} now watched: anyone new who pays in is linked.", count(n, "deposit address is", "deposit addresses are")),
    });
    let keyboard = pairs(deposits.iter().take(4).map(|d| Button::callback(format!("📥 {}", short(d)), format!("dp:{d}:v"))).collect());
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

/// Busy addresses that deposit addresses empty into, waiting for a name.
pub struct UnnamedRow {
    pub service: String,
    pub deposits: usize,
    pub entities: Vec<EntityId>,
}

pub fn unnamed_card(rows: &[UnnamedRow]) -> Card {
    let mut lines = vec![head("❓", &format!("Exchanges to name ({})", rows.len()))];
    if rows.is_empty() {
        lines.push(hint("Nothing waiting. When a deposit address empties into a busy address with no name, it shows up here."));
        return Card { ephemeral: false, text: lines.join("\n"), keyboard: Vec::new() };
    }
    lines.push(hint("Deposit addresses empty into these busy addresses. Name one to watch its deposit addresses."));
    for (i, row) in rows.iter().enumerate().take(PAGE_SIZE) {
        let who: Vec<String> = row.entities.iter().take(4).map(|e| format!("E#{e}")).collect();
        lines.push(format!("{}. {} · {} · {}", i + 1, addr_link(&row.service), count(row.deposits, "deposit address", "deposit addresses"), who.join(", ")));
    }
    let buttons = rows.iter().enumerate().take(PAGE_SIZE).map(|(i, r)| Button::callback(format!("{} · {}", i + 1, short(&r.service)), format!("la:{}:u", r.service))).collect();
    Card { ephemeral: false, text: lines.join("\n"), keyboard: pairs(buttons) }
}

// ---- one wallet ----

pub struct WalletCardView {
    pub address: String,
    pub wallet: Option<Wallet>,
    pub entity: Option<Entity>,
    pub label: Option<Label>,
    /// The address is itself a deposit address: its record and exchange.
    pub deposit: Option<(DepositAddr, String)>,
    /// Live evidence tying it to its trader, the strongest first.
    pub evidence: Vec<Evidence>,
    /// Deposit addresses it paid into, with their exchange.
    pub paid_into: Vec<(String, String)>,
    pub born: Option<Born>,
    pub profile: Option<Profile>,
    /// Short names for addresses the profile mentions: "Bybit", "E#1".
    pub names: BTreeMap<String, String>,
    /// The AI reviewer's verdict, in one line.
    pub review: Option<String>,
    pub is_admin: bool,
    pub reviewer: bool,
    pub banner: Option<String>,
    pub from: Option<String>,
    pub now: i64,
}

fn named(address: &str, names: &BTreeMap<String, String>) -> String {
    match names.get(address) {
        Some(name) => format!("{} ({})", addr_link(address), esc(name)),
        None => addr_link(address),
    }
}

/// One wallet: where it stands, why, how old it is and what it does.
pub fn wallet_card(view: &WalletCardView) -> Card {
    let address = &view.address;
    let mut lines = Vec::new();
    if let Some(banner) = &view.banner {
        lines.push(banner.clone());
        lines.push(String::new());
    }
    lines.push(format!("👛 <b>Wallet</b> {}", addr_link(address)));
    lines.push(format!("<code>{}</code>", esc(address)));
    let tag = |e: &Entity| format!("<b>{}</b>", esc(&e.tag()));
    match (&view.label, &view.deposit, &view.wallet, &view.entity) {
        (Some(label), ..) if label.class == LabelClass::CexHot => lines.push(format!("🏦 <b>{}</b> hot wallet · never anyone's wallet", esc(&exchange_title(&label.name)))),
        (Some(label), ..) => lines.push(format!("🏷 A service ({}, {}) · never anyone's wallet", esc(&label.name), label.class)),
        (None, Some((record, exchange)), ..) => {
            let (icon, word) = deposit_state(record.status, record.exchange == UNNAMED);
            lines.push(format!("📥 Deposit address at <b>{}</b> · E#{}'s · {icon} {word}", esc(exchange), record.entity_id));
        }
        (None, None, Some(wallet), Some(entity)) => lines.push(match wallet.state {
            WalletState::Linked => format!("🔗 {}'s wallet · {}", tag(entity), how_linked(wallet.linked_by, wallet.score)),
            WalletState::Candidate => format!("🟡 Maybe {} · score <b>{}</b> of {LINK_AT}", tag(entity), wallet.score),
            WalletState::Rejected => format!("❌ Not {}'s · ruled out by an admin", tag(entity)),
            WalletState::Seen => format!("⚪ Weak tie to {} · score {} of {LINK_AT}", tag(entity), wallet.score),
        }),
        _ => lines.push("⚪ Not tracked".to_string()),
    }
    let shown: Vec<&Evidence> = view.evidence.iter().take(5).collect();
    if !shown.is_empty() && view.wallet.as_ref().is_some_and(|w| w.state != WalletState::Rejected) {
        let rows: Vec<String> = shown
            .iter()
            .map(|row| {
                let tx = row.signatures.first().filter(|s| !s.is_empty()).map(|s| format!(" · {}", link(&tx_url(s), "tx"))).unwrap_or_default();
                format!("{}{} · <b>{}</b>{tx}", esc(describe(&row.kind)), two_way_amounts(row), crate::bot::cards::signed(row.points))
            })
            .collect();
        lines.extend(tree(rows));
        if view.evidence.len() > shown.len() {
            lines.push(hint(&format!("and {} more", view.evidence.len() - shown.len())));
        }
    }
    for (deposit, exchange) in view.paid_into.iter().take(2) {
        lines.push(format!("📥 Paid into {} ({})", addr_link(deposit), esc(exchange)));
    }
    match (&view.born, age_text(view.born.as_ref(), view.now)) {
        (Some(born), Some(age)) if born.full => lines.push(format!("🕒 {age}: {}+ transactions", fmt_units(born.count as u64, 0, 0))),
        (Some(born), Some(age)) => lines.push(format!("🕒 {age} · {}", count(born.count, "transaction", "transactions"))),
        _ => {}
    }
    if let Some(profile) = &view.profile {
        lines.extend(profile_lines(profile, &view.names, view.now));
    }
    if let Some(review) = &view.review {
        lines.push(format!("🤖 {}", esc(review)));
    }
    if view.label.is_none() && view.wallet.is_none() && view.deposit.is_none() {
        lines.push(hint("Tap ➕ Track to follow it, or 🧭 Trail to see where its money went."));
    }

    let from = tail(view.from.as_deref());
    let mut keyboard = Vec::new();
    if view.is_admin
        && let Some(wallet) = &view.wallet
        && view.entity.is_some()
    {
        match wallet.state {
            WalletState::Candidate | WalletState::Seen => {
                keyboard.push(vec![Button::callback("✅ It's them", format!("ok:{address}{from}")).success(), Button::callback("❌ Not them", format!("no:{address}{from}")).danger()]);
            }
            WalletState::Rejected => keyboard.push(vec![Button::callback("✅ It's them after all", format!("ok:{address}{from}"))]),
            WalletState::Linked if wallet.linked_by != Some(LinkedBy::Root) => keyboard.push(vec![Button::callback("❌ Unlink", format!("no:{address}{from}")).danger()]),
            WalletState::Linked => {}
        }
    }
    if view.label.is_none() {
        let mut row = vec![Button::callback("🔬 Behaviour", format!("pf:{address}{from}")), Button::callback("📜 History", format!("wh:{address}{from}"))];
        if view.wallet.is_none() && view.deposit.is_none() {
            row.push(Button::callback("➕ Track", format!("a:{address}")).success());
        }
        keyboard.push(row);
        let mut row = vec![Button::callback("🧭 Trail", format!("t:{address}"))];
        if view.is_admin && view.reviewer && view.wallet.as_ref().is_some_and(|w| w.state == WalletState::Candidate) {
            row.push(Button::callback("🤖 AI review", format!("v:{address}")));
        }
        keyboard.push(row);
    }
    let mut row = Vec::new();
    if let Some((record, _)) = &view.deposit {
        row.push(Button::callback("📥 Payers", format!("dp:{}:v", record.address)));
    }
    if let Some(entity) = &view.entity {
        row.push(Button::callback(format!("👤 E#{}", entity.id), format!("ev:{}", entity.id)));
    }
    row.push(Button::url("↗ Solscan", account_url(address)));
    keyboard.push(row);
    if let Some(back) = back_row(view.from.as_deref()) {
        keyboard.push(back);
    }
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

/// For money-both-ways evidence, how much each way: `(got 89.6 SOL in 20, sent back 12.3 SOL in 10)`.
fn two_way_amounts(row: &Evidence) -> String {
    if row.kind != kind::TWO_WAY {
        return String::new();
    }
    let side = |key: &str| {
        let part = row.details.get(key)?;
        let paid = money(part.get("lamports")?.as_u64()?, part.get("usd_raw")?.as_u64()?);
        Some((paid, part.get("txs")?.as_u64()?))
    };
    match (side("sent"), side("got")) {
        (Some((sent, sent_n)), Some((got, got_n))) => format!(" (got {sent} in {sent_n}, sent back {got} in {got_n})"),
        _ => String::new(),
    }
}

/// What an address on the Money page is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Party {
    /// One of this trader's linked wallets.
    Own,
    /// A possible wallet of this trader, with its score.
    Possible(i32),
    RuledOut,
    /// Another trader's wallet.
    Other(EntityId),
    /// A labelled exchange wallet, by exchange.
    Exchange(String),
    /// Any other labelled service, by its label.
    Service(String),
    /// A deposit address at an exchange, and whether it is watched.
    Deposit(String, DepositStatus),
    Unknown,
}

/// One counterparty on the Money page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowRow {
    pub who: String,
    pub standing: Party,
    /// What the trader's wallets sent it: lamports, dollars (raw), payments.
    pub sent: (u64, u64, u32),
    /// What it sent them.
    pub got: (u64, u64, u32),
    pub last: Option<i64>,
}

impl FlowRow {
    fn both_ways(&self) -> bool {
        self.sent.2 > 0 && self.got.2 > 0
    }

    fn line(&self) -> String {
        let icon = match &self.standing {
            Party::Own => "🔗".to_string(),
            Party::Possible(score) => format!("🟡 {score} ·"),
            Party::RuledOut => "❌".to_string(),
            Party::Other(entity) => format!("👤 E#{entity} ·"),
            Party::Exchange(name) => format!("🏦 <b>{}</b> ·", esc(name)),
            Party::Service(name) => format!("🏷 {} ·", esc(name)),
            Party::Deposit(name, status) => format!("📥 <b>{}</b>{} ·", esc(name), if *status == DepositStatus::Qualified { " 👁" } else { "" }),
            Party::Unknown => "⚪".to_string(),
        };
        let side = |word: &str, (lamports, usd, txs): (u64, u64, u32)| if txs == 0 { String::new() } else { format!(" · {word} {txs}× {}", money(lamports, usd)) };
        format!("{icon} {}{}{}", addr_link(&self.who), side("out", self.sent), side("in", self.got))
    }
}

/// A service that gave the trader a new address for every payment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OneTimeRow {
    pub service: String,
    pub count: usize,
    pub lamports: u64,
    pub usd_raw: u64,
}

/// Raw characters a Money overview may take. Telegram holds 4,096 a message
/// and a card is cut at 3,900: an address row is a link, about 170 of them.
const MONEY_CHARS: usize = 3_700;
/// What a list is sure of on the overview: its title, its first row and its
/// "and N more".
const LIST_CHARS: usize = 270;
/// An "and N more" line.
const MORE_CHARS: usize = 60;

/// The lists a Money page sorts counterparties into, in the order shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoneyList {
    Own,
    Exchanges,
    BothWays,
    PaidOut,
    PaidIn,
    Services,
}

impl MoneyList {
    pub const ALL: [MoneyList; 6] = [MoneyList::Own, MoneyList::Exchanges, MoneyList::BothWays, MoneyList::PaidOut, MoneyList::PaidIn, MoneyList::Services];

    /// The list a counterparty belongs to.
    fn of(row: &FlowRow) -> MoneyList {
        match row.standing {
            Party::Own => MoneyList::Own,
            Party::Exchange(_) | Party::Deposit(..) => MoneyList::Exchanges,
            Party::Service(_) => MoneyList::Services,
            _ if row.both_ways() => MoneyList::BothWays,
            _ if row.sent.2 > 0 => MoneyList::PaidOut,
            _ => MoneyList::PaidIn,
        }
    }

    /// Its letter in button data.
    pub fn tag(self) -> char {
        match self {
            MoneyList::Own => 'o',
            MoneyList::Exchanges => 'x',
            MoneyList::BothWays => 'b',
            MoneyList::PaidOut => 'p',
            MoneyList::PaidIn => 'i',
            MoneyList::Services => 's',
        }
    }

    pub fn from_tag(tag: &str) -> Option<MoneyList> {
        let mut letters = tag.chars();
        let letter = letters.next().filter(|_| letters.next().is_none())?;
        MoneyList::ALL.into_iter().find(|list| list.tag() == letter)
    }

    fn title(self) -> &'static str {
        match self {
            MoneyList::Own => "🔗 Its own wallets",
            MoneyList::Exchanges => "🏦 Exchanges",
            MoneyList::BothWays => "↔️ Both ways",
            MoneyList::PaidOut => "➡️ Paid out only",
            MoneyList::PaidIn => "⬅️ Paid in only",
            MoneyList::Services => "🏷 Services",
        }
    }

    /// Its button on the overview.
    fn button(self) -> &'static str {
        match self {
            MoneyList::Own => "🔗 Own",
            MoneyList::Exchanges => "🏦 Exchanges",
            MoneyList::BothWays => "↔️ Both ways",
            MoneyList::PaidOut => "➡️ Paid out",
            MoneyList::PaidIn => "⬅️ Paid in",
            MoneyList::Services => "🏷 Services",
        }
    }

    /// Rows of it the overview shows at most.
    fn shown(self) -> usize {
        match self {
            MoneyList::Own => 10,
            MoneyList::Exchanges => 6,
            MoneyList::BothWays => 4,
            MoneyList::PaidOut => 3,
            MoneyList::PaidIn | MoneyList::Services => 2,
        }
    }

    /// What it holds, in a line.
    fn about(self) -> &'static str {
        match self {
            MoneyList::Own => "Wallets linked to this trader that its other wallets paid or were paid by.",
            MoneyList::Exchanges => "Exchange wallets, and its deposit addresses at an exchange (👁 is watched for new payers).",
            MoneyList::BothWays => "Money went out and came back. Short of a shared deposit address, that is the strongest sign of one owner.",
            MoneyList::PaidOut => "Paid by the trader and never paid back: other people, or wallets it funded and left.",
            MoneyList::PaidIn => "Paid the trader and got nothing back: funders, buyers, airdrops.",
            MoneyList::Services => "Labelled programs and services, not people.",
        }
    }
}

pub struct MoneyView {
    pub entity: Entity,
    /// The reading is switched on.
    pub enabled: bool,
    /// Wallets of the trader whose history was read, of how many linked.
    pub wallets_read: usize,
    pub wallets_linked: usize,
    /// Transactions read, all wallets together.
    pub read: usize,
    /// A reading is under way, or what it queued is still running.
    pub reading: bool,
    /// Every wallet read was read back to its first transaction.
    pub whole: bool,
    /// How many of the wallets read were.
    pub wallets_whole: usize,
    pub oldest_at: Option<i64>,
    pub rows: Vec<FlowRow>,
    pub one_times: Vec<OneTimeRow>,
    pub banner: Option<String>,
    pub now: i64,
}

/// Money in & out: everyone a trader's wallets paid or were paid by, over
/// their whole history, sorted into what each one is.
pub fn money_card(view: &MoneyView) -> Card {
    let id = view.entity.id;
    let mut lines = Vec::new();
    if let Some(banner) = &view.banner {
        lines.push(banner.clone());
        lines.push(String::new());
    }
    lines.push(head("🧾", &format!("Money in &amp; out · {}", esc(&view.entity.tag()))));
    let back = vec![Button::callback(format!("« E#{id}"), format!("ev:{id}"))];
    if !view.enabled {
        lines.push(hint("Reading whole histories is switched off here (LEDGER_MAX_TXS=0)."));
        return Card { ephemeral: false, text: lines.join("\n"), keyboard: vec![back] };
    }
    if view.wallets_read == 0 {
        lines.push(hint(if view.reading {
            "⏳ Reading its history. Open this page again in a few minutes."
        } else {
            "Its history has not been read yet. 📖 Read it finds every wallet it paid or was paid by, however long ago."
        }));
        let mut keyboard = Vec::new();
        if !view.reading {
            keyboard.push(vec![Button::callback("📖 Read its history", format!("mu:{id}")).success()]);
        }
        keyboard.push(back);
        return Card { ephemeral: false, text: lines.join("\n"), keyboard };
    }
    let since = view.oldest_at.map(|at| format!(", going back {} ", ago(view.now - at))).unwrap_or_else(|| " ".to_string());
    let reach = if view.whole {
        "all of it".to_string()
    } else if view.wallets_whole == 0 || view.wallets_read <= 1 {
        "the newest part".to_string()
    } else {
        format!("{} in full, {} from the newest only", view.wallets_whole, view.wallets_read - view.wallets_whole)
    };
    let wallets = match (view.wallets_read, view.wallets_linked) {
        (_, 0 | 1) => "its wallet".to_string(),
        (read, linked) if read >= linked => format!("its {linked} wallets"),
        (read, linked) => format!("{read} of its {linked} wallets"),
    };
    lines.push(hint(&format!("Plain sends in {} of {wallets}{since}({reach}). Swaps are not counted.", count(fmt_units(view.read as u64, 0, 0), "transaction", "transactions"))));
    if view.reading {
        lines.push(hint("⏳ Still reading: this page fills in as it goes."));
    }

    // What closes the page is written first, so the lists know their room.
    let mut close = Vec::new();
    if !view.one_times.is_empty() {
        close.push(String::new());
        close.push("<b>🔁 One-time addresses</b>".to_string());
        for row in view.one_times.iter().take(3) {
            close.push(format!("{} · {} paid, {} in all", addr_link(&row.service), count(row.count, "address", "addresses"), money(row.lamports, row.usd_raw)));
        }
        if view.one_times.len() > 3 {
            close.push(hint(&format!("and {} more", view.one_times.len() - 3)));
        }
        close.push(hint("A new address for every payment, all emptied into the one above: a swap or payment service, not its wallets."));
    }
    if view.rows.is_empty() && view.one_times.is_empty() {
        close.push(hint("No plain sends in what was read: it only swaps."));
    }
    let size = |lines: &[String]| lines.iter().map(|line| line.chars().count() + 1).sum::<usize>();
    let lists: Vec<(MoneyList, Vec<&FlowRow>)> =
        MoneyList::ALL.into_iter().map(|list| (list, view.rows.iter().filter(|row| MoneyList::of(row) == list).collect::<Vec<_>>())).filter(|(_, rows)| !rows.is_empty()).collect();
    // One message holds every list's top rows, the first lists first; a
    // list's button opens all of it, ten to a page.
    let mut room = MONEY_CHARS.saturating_sub(size(&lines) + size(&close));
    let mut buttons: Vec<Button> = Vec::new();
    for (index, (list, rows)) in lists.iter().enumerate() {
        let below = (lists.len() - index - 1) * LIST_CHARS;
        let mut part = vec![String::new(), format!("<b>{}</b> ({})", list.title(), rows.len())];
        let mut shown = 0;
        for row in rows.iter().take(list.shown()) {
            let line = row.line();
            // Room is kept for this list's own "and N more" too.
            if shown > 0 && size(&part) + line.chars().count() + 1 + MORE_CHARS + below > room {
                break;
            }
            part.push(line);
            shown += 1;
        }
        if rows.len() > shown {
            part.push(hint(&format!("and {} more: {} below", rows.len() - shown, list.button())));
        }
        room = room.saturating_sub(size(&part));
        lines.extend(part);
        buttons.push(Button::callback(format!("{} · {}", list.button(), rows.len()), format!("mt:{id}:{}", list.tag())));
    }
    lines.extend(close);
    let mut keyboard = pairs(buttons);
    let mut last = back;
    if !view.reading {
        last.push(Button::callback("🔄 Update", format!("mu:{id}")));
    }
    keyboard.push(last);
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

/// One list of the Money page in full: ten counterparties a page, each with
/// when it last moved money and a button that opens it.
pub fn money_list_card(view: &MoneyView, list: MoneyList, page: usize) -> Card {
    let id = view.entity.id;
    let rows: Vec<&FlowRow> = view.rows.iter().filter(|row| MoneyList::of(row) == list).collect();
    let (page, pages) = page_bounds(rows.len(), page);
    let mut lines = vec![head("🧾", &format!("Money in &amp; out · {}", esc(&view.entity.tag()))), format!("<b>{}</b> ({})", list.title(), rows.len()), hint(list.about())];
    if rows.is_empty() {
        lines.push(hint("Nothing here now."));
    }
    // « Money on what a row opens comes back to this page of this list.
    let from = format!("f{id}.{}.{}", list.tag(), page + 1);
    let mut buttons = Vec::new();
    for (index, row) in rows.iter().enumerate().skip(page * PAGE_SIZE).take(PAGE_SIZE) {
        let n = index + 1;
        let when = row.last.map(|at| format!(" · {} ago", ago(view.now - at))).unwrap_or_default();
        lines.push(format!("{n}. {}{when}", row.line()));
        let data = match &row.standing {
            // A labelled wallet has no page of its own: its link opens it.
            Party::Exchange(_) | Party::Service(_) => continue,
            Party::Deposit(..) => format!("dp:{}:v:{from}", row.who),
            _ => format!("wc:{}:{from}", row.who),
        };
        buttons.push(Button::callback(format!("{n} · {}", short(&row.who)), data));
    }
    let mut keyboard = pairs(buttons);
    let nav = pager(page, pages, |number| format!("mt:{id}:{}:{number}", list.tag()));
    if !nav.is_empty() {
        keyboard.push(nav);
    }
    keyboard.push(vec![Button::callback("« Money", format!("mt:{id}"))]);
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

/// What a profile says, in three or four lines.
fn profile_lines(profile: &Profile, names: &BTreeMap<String, String>, now: i64) -> Vec<String> {
    let mut items = Vec::new();
    let trades = profile.buys + profile.sells;
    let used: Vec<String> = profile.used.iter().take(4).map(|(name, _)| esc(name)).collect();
    items.push(match (trades, used.is_empty()) {
        (0, _) => "no trades in what was read".to_string(),
        (n, true) => format!("{} · {}", count(n, "trade", "trades"), count(profile.buys, "buy", "buys")),
        (n, false) => format!("{} · {} · on {}", count(n, "trade", "trades"), count(profile.buys, "buy", "buys"), used.join(", ")),
    });
    if let Some((to, sol, usd)) = profile.sends_to.first() {
        items.push(format!("sends most to {} · {}", named(to, names), money(*sol, *usd)));
    }
    if let Some((from, sol, usd)) = profile.paid_by.first() {
        items.push(format!("paid most by {} · {}", named(from, names), money(*sol, *usd)));
    }
    let mut lines = vec![format!("🔬 <b>Behaviour</b> · last {} · read {} ago", count(profile.read, "transaction", "transactions"), ago(now - profile.at))];
    lines.extend(tree(items));
    lines
}

/// A wallet's latest trades and transfers.
pub fn history_card(address: &str, trades: &[Trade], transfers: &[(Transfer, Option<Label>)], from: Option<&str>, now: i64) -> Card {
    let mut lines = vec![format!("📜 <b>History</b> · {}", addr_link(address))];
    if trades.is_empty() && transfers.is_empty() {
        lines.push(hint("Nothing seen yet. The bot reads a wallet's history once it is tracked or watched."));
    }
    if !trades.is_empty() {
        lines.push("<b>Trades</b>".to_string());
        lines.extend(fold(trades.iter().map(|t| trade_line(t, now)).collect()));
    }
    if !transfers.is_empty() {
        lines.push("<b>Transfers</b>".to_string());
        let rows = transfers
            .iter()
            .map(|(t, label)| {
                let amount = match &t.mint {
                    None => format!("{} SOL", fmt_units(t.amount_raw, 9, 4)),
                    Some(mint) => format!("{} {}", fmt_compact(t.amount_raw, t.decimals), mint_link(mint)),
                };
                let dust = if crate::trail::is_dust(t.mint.as_deref(), t.amount_raw) { " · dust" } else { "" };
                let named = label.as_ref().map(|l| format!(" ({}, {})", esc(&l.name), l.class)).unwrap_or_default();
                let (arrow, way) = if t.direction == Direction::In { ("↘", "in from") } else { ("↗", "out to") };
                let when = t.block_time.map(|at| format!(" · {} ago", ago(now - at))).unwrap_or_default();
                format!("{arrow} {amount} {way} {}{named}{dust}{when}", addr_link(&t.counterparty))
            })
            .collect();
        lines.extend(fold(rows));
    }
    let keyboard = vec![vec![Button::callback("« Wallet", format!("wc:{address}{}", tail(from))), Button::url("↗ Solscan", account_url(address))]];
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

// ---- lists ----

/// A possible wallet in a to-check list.
pub struct CheckRow {
    pub wallet: Wallet,
    pub entity: Option<Entity>,
    /// Its strongest reason, as `reason` words it.
    pub why: Option<&'static str>,
}

/// An address the trader funded first that has not moved money yet.
pub struct UnusedRow {
    pub address: String,
    pub lamports: u64,
    pub usd_raw: u64,
    pub at: Option<i64>,
}

/// Wallets waiting for a decision, best first: one trader's (`entity`) or
/// everyone's. One trader's list also shows the addresses it funded that
/// have not been used yet.
pub fn to_check_card(entity: Option<&Entity>, rows: &[CheckRow], unused: &[UnusedRow], page: usize, now: i64) -> Card {
    let title = match entity {
        Some(e) => head("🟡", &format!("To check · {}", esc(&e.tag()))),
        None => head("🟡", &format!("To check ({})", rows.len())),
    };
    let mut lines = vec![title];
    if rows.is_empty() && unused.is_empty() {
        lines.push(hint("Nothing to check. A wallet shows up here when its ties to a trader add up to 40 points."));
    } else {
        lines.push(hint(&format!("Possible wallets, strongest first. One is linked at {LINK_AT} points once money has moved between them.")));
    }
    let (page, pages) = page_bounds(rows.len(), page);
    let shown = &rows[(page * PAGE_SIZE).min(rows.len())..((page + 1) * PAGE_SIZE).min(rows.len())];
    // « To check on what a row opens comes back to the page it was on.
    let from = match entity {
        Some(e) if page > 0 => format!("k{}.{}", e.id, page + 1),
        Some(e) => format!("k{}", e.id),
        None => "c".to_string(),
    };
    let mut buttons = Vec::new();
    for (i, row) in shown.iter().enumerate() {
        let n = page * PAGE_SIZE + i + 1;
        let owner = match (entity, &row.entity) {
            (None, Some(e)) => format!(" · {}", esc(&e.tag())),
            _ => String::new(),
        };
        let why = row.why.map(|w| format!(" · {w}")).unwrap_or_default();
        lines.push(format!("{n}. {} · <b>{}</b>{owner}{why}", addr_link(&row.wallet.address), row.wallet.score));
        buttons.push(Button::callback(format!("{n} · {} · {}", short(&row.wallet.address), row.wallet.score), format!("wc:{}:{from}", row.wallet.address)));
    }
    if !unused.is_empty() && page == 0 {
        lines.push(String::new());
        lines.push(format!("<b>⏳ Funded by it, not used yet</b> ({})", unused.len()));
        lines.push(hint("A fresh wallet, or a deposit address its exchange has not emptied: the first move decides."));
        for row in unused.iter().take(6) {
            let when = row.at.map(|at| format!(" · {} ago", ago(now - at))).unwrap_or_default();
            let paid = money(row.lamports, row.usd_raw);
            let paid = if paid.is_empty() { String::new() } else { format!(" · {paid}") };
            lines.push(format!("• {}{paid}{when}", addr_link(&row.address)));
            buttons.push(Button::callback(format!("⏳ {}", short(&row.address)), format!("wc:{}:{from}", row.address)));
        }
    }
    let mut keyboard = pairs(buttons);
    let nav = match entity {
        Some(e) => pager(page, pages, |number| format!("tc:{}:{number}", e.id)),
        None => page_row("candidates", page, pages),
    };
    if !nav.is_empty() {
        keyboard.push(nav);
    }
    if let Some(e) = entity {
        keyboard.push(vec![Button::callback(format!("« E#{}", e.id), format!("ev:{}", e.id))]);
    }
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

/// A trader's linked wallets and how each was linked.
pub fn wallets_list_card(entity: &Entity, wallets: &[Wallet]) -> Card {
    let linked: Vec<&Wallet> = wallets.iter().filter(|w| w.state == WalletState::Linked).collect();
    let mut lines = vec![head("🔗", &format!("Wallets · {} ({})", esc(&entity.tag()), linked.len()))];
    let from = format!("l{}", entity.id);
    let mut buttons = Vec::new();
    for (i, wallet) in linked.iter().enumerate().take(20) {
        let how = match wallet.linked_by {
            Some(LinkedBy::Root) => "started here".to_string(),
            Some(LinkedBy::Proof) => "paid its deposit address".to_string(),
            Some(LinkedBy::Score) => format!("score {}", wallet.score),
            Some(LinkedBy::Review) => format!("score {} with AI vote", wallet.score),
            Some(LinkedBy::Admin) => "an admin".to_string(),
            None => "linked".to_string(),
        };
        lines.push(format!("{}. {} · {how}", i + 1, addr_link(&wallet.address)));
        buttons.push(Button::callback(format!("{} · {}", i + 1, short(&wallet.address)), format!("wc:{}:{from}", wallet.address)));
    }
    let ruled_out = wallets.iter().filter(|w| w.state == WalletState::Rejected).count();
    if ruled_out > 0 {
        lines.push(hint(&format!("{} ruled out by an admin.", count(ruled_out, "wallet was", "wallets were"))));
    }
    let mut keyboard = pairs(buttons);
    keyboard.push(vec![Button::callback(format!("« E#{}", entity.id), format!("ev:{}", entity.id))]);
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

/// A trader's latest trades.
pub fn trades_card(entity: &Entity, trades: &[Trade], now: i64) -> Card {
    let mut lines = vec![head("📈", &format!("Trades · {}", esc(&entity.tag())))];
    if trades.is_empty() {
        lines.push(hint("None seen yet. Trades show up as its linked wallets make them."));
    }
    lines.extend(trades.iter().map(|t| trade_line(t, now)));
    Card { ephemeral: false, text: lines.join("\n"), keyboard: vec![vec![Button::callback(format!("« E#{}", entity.id), format!("ev:{}", entity.id))]] }
}

// ---- an audit of several wallets at once ----

pub enum BatchRow {
    /// A labelled service: skipped.
    Service {
        address: String,
        name: String,
    },
    /// A trader's wallet: `root` when the trader was started from it.
    Trader {
        address: String,
        entity: Entity,
        root: bool,
        new: bool,
        scanning: bool,
        scanned: bool,
        /// Its linked wallets, the pasted one included.
        linked: usize,
        exchanges: Vec<String>,
        to_check: usize,
    },
    /// Known, but not linked: possible, weak or ruled out.
    Wallet {
        address: String,
        wallet: Wallet,
    },
    Unknown {
        address: String,
    },
}

/// Lines of an audit's "Found" list shown at once: the newest.
const FOUND_SHOWN: usize = 8;

/// Several pasted wallets on one card. It fills in as their scans finish,
/// and `found` lists what the scans turned up (wallets linked or possible,
/// exchanges to name), each line under its trader, as HTML.
pub fn batch_card(id: &str, rows: &[BatchRow], found: &[String]) -> Card {
    let mut lines = vec![head("📋", &format!("Audit · {}", count(rows.len(), "wallet", "wallets")))];
    let mut buttons = Vec::new();
    let from = format!("b{id}");
    for (i, row) in rows.iter().enumerate() {
        let n = i + 1;
        match row {
            BatchRow::Service { address, name } => lines.push(format!("{n}. 🏦 {} · {} · skipped", addr_link(address), esc(name))),
            BatchRow::Trader { address, entity, root, new, scanning, scanned, linked, exchanges, to_check } => {
                let icon = if *new {
                    "🆕"
                } else if *root {
                    "👤"
                } else {
                    "🔗"
                };
                let state = if *scanning {
                    "⏳ scanning".to_string()
                } else {
                    let mut parts = Vec::new();
                    if !exchanges.is_empty() {
                        parts.push(format!("🏦 {}", exchanges.iter().map(|e| esc(e)).collect::<Vec<_>>().join(", ")));
                    } else if *scanned {
                        parts.push("no cash-out found".to_string());
                    }
                    if *linked > 1 {
                        parts.push(format!("🔗 {linked}"));
                    }
                    if *to_check > 0 {
                        parts.push(format!("🟡 {to_check}"));
                    }
                    parts.join(" · ")
                };
                let state = if state.is_empty() { String::new() } else { format!(" · {state}") };
                lines.push(format!("{n}. {icon} {} → <b>E#{} {}</b>{state}", addr_link(address), entity.id, esc(&entity.label)));
                buttons.push(Button::callback(format!("{n} · E#{}", entity.id), format!("ev:{}:{from}", entity.id)));
            }
            BatchRow::Wallet { address, wallet } => {
                let id = wallet.entity_id.unwrap_or_default();
                let state = match wallet.state {
                    WalletState::Candidate => format!("🟡 {} → maybe <b>E#{id}</b> · {}", addr_link(address), wallet.score),
                    WalletState::Rejected => format!("❌ {} → not E#{id}'s", addr_link(address)),
                    _ => format!("⚪ {} → weak tie to E#{id} · {}", addr_link(address), wallet.score),
                };
                lines.push(format!("{n}. {state}"));
                buttons.push(Button::callback(format!("{n} · {}", short(address)), format!("wc:{address}:{from}")));
            }
            BatchRow::Unknown { address } => {
                lines.push(format!("{n}. ⚪ {} · not tracked", addr_link(address)));
                buttons.push(Button::callback(format!("{n} · {}", short(address)), format!("wc:{address}:{from}")));
            }
        }
    }
    if !found.is_empty() {
        lines.push(String::new());
        lines.push(format!("<b>Found</b> ({})", found.len()));
        let earlier = found.len().saturating_sub(FOUND_SHOWN);
        if earlier > 0 {
            lines.push(hint(&format!("{earlier} earlier: each trader's page has them")));
        }
        lines.extend(found[earlier..].iter().map(|line| format!("• {line}")));
    }
    lines.push(hint("Tap a number to open it. Scans fill in here as they finish."));
    let mut keyboard: Vec<Vec<Button>> = buttons.chunks(3).map(<[Button]>::to_vec).collect();
    keyboard.push(vec![Button::callback("🔄 Refresh", format!("bt:{id}"))]);
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

// ---- alerts ----

/// "Possible new wallet": a wallet reached 40 points for a trader. Only an
/// admin gets the buttons that decide.
pub fn possible_wallet_alert(entity: &Entity, wallet: &Wallet, rows: &[Evidence], verdict: &Verdict, is_admin: bool) -> Card {
    let mut lines = vec![format!("🟡 <b>Possible new wallet</b> · {}", esc(&entity.tag())), format!("{} · score <b>{}</b> of {LINK_AT}", addr_link(&wallet.address), verdict.score)];
    let mut live: Vec<&Evidence> = rows.iter().filter(|r| !r.voided).collect();
    live.sort_by_key(|r| std::cmp::Reverse(r.points));
    lines.extend(live.iter().take(4).map(|r| format!("• {} <b>{}</b>", esc(describe(&r.kind)), crate::bot::cards::signed(r.points))));
    lines.push(hint(if verdict.funding { "Watched quietly: its trades send no alerts until it is linked." } else { "Behaviour only: never enough to link on its own." }));
    lines.push(format!("<code>{}</code>", esc(&wallet.address)));
    let a = &wallet.address;
    let mut keyboard = Vec::new();
    if is_admin {
        keyboard.push(vec![Button::callback("✅ It's them", format!("c:{a}")).success(), Button::callback("❌ Not them", format!("n:{a}")).danger()]);
    }
    keyboard.push(vec![Button::callback("👛 Details", format!("wc:{a}")), Button::callback(format!("👤 E#{}", entity.id), format!("ev:{}", entity.id))]);
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

/// "New wallet linked": proof, a score or an admin attached a wallet.
pub fn linked_alert(entity: &Entity, wallet: &Wallet, rows: &[Evidence], verdict: &Verdict, is_admin: bool) -> Card {
    let how = match wallet.linked_by {
        Some(LinkedBy::Proof) => {
            let paid = rows.iter().find(|r| r.kind == kind::DEPOSIT_PROOF && !r.voided);
            let deposit = paid.and_then(|r| r.details.get("deposit")).and_then(|v| v.as_str());
            let exchange = paid.and_then(|r| r.details.get("exchange")).and_then(|v| v.as_str()).map(exchange_title);
            match (deposit, exchange) {
                (Some(deposit), Some(exchange)) => format!("linked by proof: it paid into deposit address {} at {}", addr_link(deposit), esc(&exchange)),
                _ => "linked by proof: it paid into the trader's deposit address".to_string(),
            }
        }
        other => how_linked(other, verdict.score),
    };
    let lines = [
        format!("🔗 <b>New wallet linked</b> · {}", esc(&entity.tag())),
        format!("{} · {how}", addr_link(&wallet.address)),
        hint("Its trades count as the trader's from now on."),
        format!("<code>{}</code>", esc(&wallet.address)),
    ];
    let a = &wallet.address;
    let mut row = vec![Button::callback("👛 Details", format!("wc:{a}")), Button::callback(format!("👤 E#{}", entity.id), format!("ev:{}", entity.id))];
    if is_admin {
        row.push(Button::callback("❌ Unlink", format!("n:{a}")).danger());
    }
    Card { ephemeral: false, text: lines.join("\n"), keyboard: vec![row] }
}

// ---- the trail ----

/// The result of a trail walk, grouped as a case is: exchange, then the
/// deposit addresses there. `entity` is the trader the walked wallet
/// belongs to, if any: what was found is saved to it.
pub fn trail_card(report: &WalkReport, entity: Option<EntityId>, tagged: usize, proposed: usize) -> Card {
    let what = if report.scan { "🔎 <b>Scan</b>" } else { "🧭 <b>Trail</b>" };
    let filter = if report.min_lamports == 0 { "volume-weighted".to_string() } else { format!("flows of {} and up", sol_text(report.min_lamports)) };
    let mut lines = vec![
        format!("{what} of {} · {} days", addr_link(&report.target), report.days),
        hint(&format!("{} read · {} · {filter}", count(report.visited, "wallet", "wallets"), count(report.credits, "credit", "credits"))),
    ];
    if let Some(why) = &report.cut_short {
        lines.push(format!("⚠️ Stopped at {why}: the trail may go further."));
    }
    lines.push(String::new());

    // Exchange by exchange, the nearest deposit addresses first.
    let personal: Vec<_> = report.deposits.iter().filter(|d| d.personal).collect();
    let mut groups: Vec<(String, Option<String>, Vec<&crate::trail::walk::FoundDeposit>)> = Vec::new();
    for found in &personal {
        let key = found.unnamed.clone().map(|s| format!("?{s}")).unwrap_or_else(|| exchange_title(&found.exchange));
        match groups.iter_mut().find(|(k, ..)| *k == key) {
            Some((_, _, list)) => list.push(found),
            None => groups.push((key, found.unnamed.clone().or_else(|| found.sweeps_to.clone()), vec![found])),
        }
    }
    if groups.is_empty() {
        lines.push("🏦 No exchange deposit address reached inside these limits.".to_string());
    }
    for (key, hub, list) in &groups {
        let hub = hub.as_deref().map(|h| format!(" · {}", addr_link(h))).unwrap_or_default();
        let name = if key.starts_with('?') { "<b>❓ Unknown exchange</b>".to_string() } else { format!("<b>🏦 {}</b>", esc(key)) };
        lines.push(format!("{name}{hub}"));
        let mut list = list.clone();
        list.sort_by_key(|d| d.hops);
        let n = list.len();
        for (i, found) in list.iter().enumerate() {
            let (sol, usd) = found.payers.iter().fold((0u64, 0u64), |(s, u), p| (s + p.lamports, u + p.usd_raw));
            let paid = money(sol, usd);
            let paid = if paid.is_empty() { String::new() } else { format!(" · {paid}") };
            let distance = if found.hops <= 1 { "direct".to_string() } else { format!("{} hops", found.hops) };
            lines.push(format!("{} 📥 {} · {distance} · {}{paid}", if i + 1 == n { '└' } else { '├' }, addr_link(&found.address), count(found.senders.len(), "payer", "payers")));
        }
    }
    let shared = report.deposits.len() - personal.len();
    if shared > 0 {
        lines.push(hint(&format!("+ {} paid by too many wallets to be one person's", count(shared, "deposit address", "deposit addresses"))));
    }
    for (wallet, exchange, amount) in report.withdrawals.iter().take(3) {
        lines.push(format!("💸 From {}: {} got {}", esc(&exchange_title(exchange)), addr_link(wallet), crate::bot::cards::amount_text(*amount)));
    }
    if report.withdrawals.len() > 3 {
        lines.push(hint(&format!("and {} more exchange withdrawals", report.withdrawals.len() - 3)));
    }
    for (wallet, _, amount) in report.successors.iter().take(4) {
        lines.push(format!("🆕 It funded {} first · {}", addr_link(wallet), crate::bot::cards::amount_text(*amount)));
    }
    if proposed > 0 {
        lines.push(hint(&format!("{} to check: a new wallet of the trader, or another of its wallets.", count(proposed, "wallet", "wallets"))));
    }
    for (address, _, amount, _) in report.untouched.iter().take(4) {
        lines.push(format!("⏳ It funded {} · {} · not used yet, watching", addr_link(address), crate::bot::cards::amount_text(*amount)));
    }
    if !report.edges.is_empty() {
        // A flow is seen from both of its ends: shown once.
        let mut edges = report.edges.clone();
        edges.sort_by_key(|(_, _, amount, hops)| (*hops, std::cmp::Reverse((amount.lamports, amount.usd_raw))));
        let mut seen = std::collections::BTreeSet::new();
        edges.retain(|(from, to, ..)| seen.insert((from.clone(), to.clone())));
        let rows: Vec<String> = edges.iter().take(8).map(|(from, to, amount, _)| format!("{} → {} · {}", addr_link(from), addr_link(to), crate::bot::cards::amount_text(*amount))).collect();
        lines.push(format!("<blockquote expandable>Flows followed\n{}</blockquote>", rows.join("\n")));
    }
    lines.push(String::new());
    lines.push(match (entity, tagged) {
        (Some(id), 0) => format!("Saved to E#{id}: nothing new."),
        (Some(id), n) => format!("✅ Saved to E#{id}: {}.", count(n, "deposit address", "deposit addresses")),
        (None, _) => hint("Not tracked, so nothing was saved. Track it to watch these deposit addresses."),
    });

    let from = entity.map(|id| format!(":e{id}")).unwrap_or_default();
    let deposits: Vec<Button> =
        groups.iter().flat_map(|(_, _, list)| list.iter()).take(6).map(|d| Button::callback(format!("📥 {}", short(&d.address)), format!("dp:{}:v{from}", d.address))).collect();
    let mut keyboard = pairs(deposits);
    let mut row = match entity {
        Some(id) => vec![Button::callback(format!("👤 E#{id}"), format!("ev:{id}"))],
        None => vec![Button::callback("➕ Track", format!("a:{}", report.target)).success()],
    };
    row.push(Button::url("↗ Solscan", account_url(&report.target)));
    keyboard.push(row);
    Card { ephemeral: false, text: lines.join("\n"), keyboard }
}

// ---- the brain ----

/// Base58 letters: an address is a run of these.
fn is_base58(c: char) -> bool {
    c.is_ascii_alphanumeric() && !matches!(c, '0' | 'O' | 'I' | 'l')
}

/// A line of the model's text as HTML: escaped, every address a short link.
fn inline(text: &str) -> String {
    fn push(out: &mut String, word: &mut String) {
        if is_solana_address(word) {
            out.push_str(&addr_link(word));
        } else {
            out.push_str(&esc(word));
        }
        word.clear();
    }
    let mut out = String::new();
    let mut word = String::new();
    for c in text.chars() {
        if is_base58(c) {
            word.push(c);
        } else {
            push(&mut out, &mut word);
            out.push_str(&esc(&c.to_string()));
        }
    }
    push(&mut out, &mut word);
    out
}

/// The brain's answer: its lines as a list, every address it names linked
/// short, a button per address to open it, and the addresses in full,
/// folded, to copy. Its words are escaped, never read as HTML; markdown it
/// was told not to use is dropped.
pub fn brain_card(answer: &str) -> Card {
    let answer: String = answer.chars().take(3_000).collect();
    let found = addresses_in(&answer);
    let mut lines: Vec<String> = Vec::new();
    for raw in answer.lines() {
        let line = raw.replace("**", "").replace("__", "");
        let line = line.trim();
        if line.is_empty() {
            if lines.last().is_some_and(|l| !l.is_empty()) {
                lines.push(String::new());
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")).or_else(|| line.strip_prefix("• ")) {
            lines.push(format!("• {}", inline(rest.trim())));
        } else if line.starts_with('#') {
            lines.push(format!("<b>{}</b>", inline(line.trim_start_matches('#').trim())));
        } else if line.ends_with(':') && line.chars().count() <= 40 {
            lines.push(format!("<b>{}</b>", inline(line)));
        } else {
            lines.push(inline(line));
        }
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    let mut text = format!("🧠 {}", lines.join("\n"));
    if !found.is_empty() {
        let full: Vec<String> = found.iter().take(12).map(|a| format!("<code>{a}</code>")).collect();
        text.push_str(&format!("\n<blockquote expandable>📋 Addresses\n{}</blockquote>", full.join("\n")));
    }
    text.push_str(&format!("\n{}", hint("Notes, not proof: only money links, a shared deposit address or an admin link a wallet.")));
    let buttons: Vec<Button> = found.iter().take(6).map(|a| Button::callback(format!("👛 {}", short(a)), format!("y:{a}"))).collect();
    Card { ephemeral: false, text, keyboard: pairs(buttons) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exchange_names_read_as_people_write_them() {
        assert_eq!(exchange_title("bybit"), "Bybit");
        assert_eq!(exchange_title("okx 2"), "OKX");
        assert_eq!(exchange_title("bitvavo"), "Bitvavo");
        assert_eq!(exchange_title("htx"), "HTX", "an exchange from the seeded list keeps its spelling");
        assert_eq!(exchange_title(UNNAMED), "Unknown exchange");
    }

    #[test]
    fn money_is_short_and_never_a_bare_zero() {
        assert_eq!(money(2_100_000_000, 0), "2.1 SOL");
        assert_eq!(money(0, 15_000_000), "$15.00");
        assert_eq!(money(500, 0), "<0.001 SOL");
        assert_eq!(money(0, 0), "");
        assert_eq!(money(1_000_000_000, 1_500_000), "1 SOL + $1.50");
    }

    #[test]
    fn back_tags_point_where_they_came_from() {
        assert_eq!(back_of("e5"), Some(("« E#5".to_string(), "ev:5".to_string())));
        assert_eq!(back_of("dAbCdEfGh"), Some(("« Deposit".to_string(), "dp:AbCdEfGh:v".to_string())));
        assert_eq!(back_of("c").map(|b| b.1), Some("m:candidates".to_string()));
        // A page of a list, and a list of the Money page: back to that page.
        assert_eq!(back_of("k5"), Some(("« To check".to_string(), "tc:5".to_string())));
        assert_eq!(back_of("k5.2"), Some(("« To check".to_string(), "tc:5:2".to_string())));
        assert_eq!(back_of("f5"), Some(("« Money".to_string(), "mt:5".to_string())));
        assert_eq!(back_of("f5.p.3"), Some(("« Money".to_string(), "mt:5:p:3".to_string())));
        assert_eq!(MoneyList::ALL.map(|list| MoneyList::from_tag(&list.tag().to_string())), MoneyList::ALL.map(Some));
        assert_eq!((MoneyList::from_tag(""), MoneyList::from_tag("z"), MoneyList::from_tag("px")), (None, None, None));
        assert_eq!(back_of(""), None);
        assert_eq!(back_of("e"), None);
    }
}
