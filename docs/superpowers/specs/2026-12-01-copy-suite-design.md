# Copy suite (Phase 5): design

Date: 2026-12-01. Builds on `2026-12-01-onchain-policing-design.md`, section 10.

## Intent

The owner confirmed detection works on real wallets and asked for the next phase. Copying should feel like Dawn's copy-trade suite (screenshots in the conversation: sizing step, portfolio-weighted step, what-to-copy step, stop loss, minimum market cap, review, task page, skip notices), but follow **entities**, not addresses: once a new wallet is proven to be the trader's (a shared deposit address, an admin), its buys are copied under the same settings. That part already holds (`engine.rs`: proof, root and admin links are trusted; score links after calibration).

Forensics and copying stay separate sections. Menus, the step-by-step wizard and the task page's full layout are the later UI phase; this phase builds the engine and a plain settings card per followed entity.

## What exists

Per user: size, take profit, stop loss, max hold, open-position and daily caps, minimum leader buy, consensus, paper or live. Per follow: off, cards or auto, and a size (`follow_size`). A first buy of a signal is copied once per follower; every leader sell closes the same fraction of the copy; the monitor applies take profit, stop loss and max hold. `Decision::Hold` reasons are sent as plain text, `Decision::Skip` reasons are silent.

## Goals

1. **A copy task per followed entity** (Dawn's "task"), overlaying the user's defaults: sizing, a cap per copy, what to copy, a minimum market cap.
2. **Sizing modes:** fixed SOL; percent of the leader's buy; portfolio-weighted with a multiplier.
3. **What to copy:** buys only; buys and sells; buys and sells but hold when down; hold when down and exit at break-even.
4. **Minimum market cap** filter, in dollars.
5. **Skip notices** like Dawn's: the reason, the token, its entry market cap and what the leader bought, rate-limited per reason.

## Non-goals

- Dawn's "reverse" mode (buy what the leader sells): left out until asked for.
- Per-task take profit, stop loss, slippage and max hold: they stay user-wide this phase.
- The wizard, the task page's Pause, Duplicate, Share and Activity buttons, and menu rearrangement: the UI phase.

## Decisions (the builder's calls, open to correction)

- **A task** is stored as `docs` kind `copytask`, key `{account}:{entity}`. Absent, the copy behaves exactly as today: fixed size from `follow_size` or the user's size, buys and sells mirrored, no market-cap filter.
- **Percent of the leader's buy** uses the signal's quote amount: lamports as they are, USDC or USDT converted at the SOL price. FOMO leaders pay in USDC, so this matters.
- **The SOL price** is a venue quote of 1 SOL to USDC, held for 60 seconds. No outside price feed.
- **Portfolio-weighted:** `your size = your portfolio × (leader's buy ÷ leader's portfolio) × multiplier`. The leader's portfolio is SOL, USDC and USDT across the entity's linked wallets, valued in SOL, held for 60 seconds per entity. Tokens are left out: valuing them would cost a quote per holding. Yours is your trading wallet's SOL, USDC and USDT when live, and a paper bankroll (`/set bankroll`, default 1 SOL) on paper. Either one unreadable or zero skips the copy, as Dawn does ("your portfolio could not be valued").
- **Cap per copy** applies to every mode; a computed size under 0.001 SOL is skipped.
- **Hold when down:** a leader sell closes your fraction only if the remaining copy is worth at least its cost basis; otherwise the copy holds and you are told. **Break-even** additionally remembers the held fraction and sells it when its value reaches cost plus 1% (fees and slippage). Stop loss and max hold still apply.
- **Market cap** is the leader's fill price times the token's supply (read with the token's mint, already fetched for the screen), in dollars. The filter needs the SOL price only when the leader paid in SOL.
- **Skip notices** replace the plain "Not copied" text for decisions about a specific buy: portfolio or price that could not be valued, caps, consensus, standing, a buy found too late. Same hourly de-duplication per account, entity and reason as today. Filters the user set (minimum leader buy, minimum market cap) skip quietly: they asked for exactly that, and an active leader would otherwise flood the chat. (Changed while building; first draft had them as notices.)
- **Percent and weighted sizes stop at 1 SOL** when the task sets no cap of its own. (Added while building.)
- **Settings card:** `/copy ID` shows the task with buttons; `/copy ID KEY VALUE` sets one value (`size`, `pct`, `weight`, `max`, `mode`, `mincap`). The entity screen gets a "⚙️ Copy settings" button for entities on auto.

## Risks

| Risk | Countermeasure |
| --- | --- |
| Weighted sizing on a leader with a tiny SOL balance and a big buy gives a huge size | The cap per copy, the user's daily cap and open-position cap all still apply; weighted without a cap uses the user's size as the cap |
| Extra RPC calls slow the copy | Only weighted mode reads balances; cached 60 s per entity; the SOL price is cached 60 s |
| Hold-when-down holds a falling position forever | Stop loss and max hold still close it |
| A held break-even fraction is double-sold | One record per position; it is cleared when sold or when the position closes |

## Build order

1. Task model, storage, `/copy` command and card. Defaults reproduce today's behaviour.
2. Sizing modes, cap, paper bankroll, SOL price.
3. What to copy, with the break-even exit in the monitor.
4. Market cap filter and skip notices.
