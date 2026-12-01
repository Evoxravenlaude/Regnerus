# On-chain policing: design

Date: 2026-12-01. Branch: `feat/onchain-policing`.

## 1. Intent

A user pastes one wallet. Regnerus answers with every wallet that belongs to the same trader, and keeps finding the new ones as the trader rotates. The anchor is the place the trader cashes out: people who rotate wallets still off-ramp to the same exchange deposit address, so that address, once known, catches every future wallet that pays into it.

The people this serves are on-chain policers: users who find profitable wallets by hand and lose them when the owner rotates. Success is the policer pasting a wallet and getting the trader back, not the exchange.

An AI model assists the investigation. It works the way an n8n AI Agent does: a chat model (the brain), per-user memory, a fixed set of tools, and an execution plane that runs the tools. It runs on Railway next to the bot with a small, bounded RAM footprint, and its working context is cleared shortly after each conversation goes quiet.

FOMO and pump.fun traders are a second target: a trader's app profile can outlive their wallets, which makes it a second anchor beside the exchange.

## 2. What went wrong on the first real test

The admin tracked their own wallet `H4FJ…TUgK` (funded from Bybit, cashed out in small USDC amounts). Regnerus proposed the Bybit withdrawal wallet `AC5R…jtW2` as the admin's own wallet at score 45, and found nothing else.

Causes, verified against the code and the production log:

1. **No exchange labels in production.** Startup logged `0 stored labels, 0 from the labels file`. Every exchange-dependent rule (`exchange_of`, the deposit test, tripwires, hop match) returns nothing without labels.
2. **No check that a funder is a person.** `job_trace_back` (`src/trail/back.rs:144-153`) gives the funder of a linked wallet a +45 `funded_linked` row without checking whether the funder is a service. The hub test exists but only runs inside `inspect` and `walk`.
3. **Tracking never reads past outflows.** `/track` only looks up the first funder. Deposit addresses paid before tracking are found only by `/trail`.
4. **Fixed SOL floors hide small traders.** `/trail` follows native SOL of 5 SOL and up (`WALK_MIN_SOL`); the live exit watch ignores stablecoins under $50. The admin's 1.5 and 3.2 USDC outflows were invisible to both.
5. **Address poisoning shows up as a counterparty.** The wallet card lists `0 USDC in from EAsu…9X73` next to a real send to `EAsu…eX73`: a lookalike address sending dust. The transfer reader already drops zero-amount token transfers but keeps dust.

Side effect: because `AC5R` became a candidate it was watched, so the bot read Bybit's withdrawal traffic all night and spent credits on it (three hubs learned between 04:35 and 09:44).

## 3. Goals, non-goals, anti-goals

**Goals**

- A pasted wallet returns its funder chain, its deposit addresses and the wallets that share them, in one card, without the user tuning filters.
- Small traders are seen: filters scale with each wallet's own volume, not fixed SOL amounts.
- Rotation is caught as it happens: a fresh wallet paying into a known deposit address is linked and announced.
- An AI brain can be asked follow-up questions in plain language, remembers the user's case for the session, and calls the same tools the scripts use.
- Runs on the free tier for testing: Alchemy pay-as-you-go plus occasional free Helius calls.
- RAM stays bounded and small; no new Railway services.

**Non-goals (for now)**

- Copy trading changes (the Dawn-style wizard comes last).
- EVM chains.
- Self-hosting a model.

**Anti-goals: failure even if it technically works**

- Linking strangers. A service, an exchange or a shared hot wallet must never become someone's wallet. One wrong merge poisons the entity, its consensus vote and its copy settings.
- An AI that links on its own say-so. The model may propose and explain; links still need funding evidence or proof.
- Credit burn on services. Watching an exchange hot wallet must be impossible by construction.

## 4. Constraints

- **One process per bot token.** Telegram serves updates either by long poll (`getUpdates`, which this bot uses) or by webhook, never both: `getUpdates` stops working while a webhook is set. An n8n Telegram trigger registers a webhook, so n8n cannot share this bot's token.
- **Railway project `considerate-youthfulness`**, service `Regnerus`, Postgres at `postgres.railway.internal`, schema `regnerus`. The Postgres service already has its own volume; Regnerus needs none.
- **RPC:** Alchemy pay-as-you-go (main), Helius free plan (fallback). Plain RPC can list an address's signatures and read transactions; it cannot name an address or list an exchange's withdrawals by time window. Helius free allows its transfers and history endpoints; `identity` and `funded-by` need a paid plan.
- **Budget:** every RPC call already goes through the budget's lanes (`src/obs/budget.rs`); forensics has its own share.
- **FOMO:** FOMO has no official public API. Per Bitquery, FOMO's own wallet signs and pays fees for every FOMO trade on Solana, and profiles live in the app, not on-chain. Third-party services claim to map FOMO handles to wallets; none is verified.
- **pump.fun:** no official data API. Unofficial `frontend-api-v3.pump.fun` routes exist; the user routes need a JWT. A pump.fun profile belongs to one wallet.

## 5. Approaches for the agent structure

The user's model is n8n's: a brain, memory, tools and an execution plane, linked together. n8n's AI Agent (verified in `packages/@n8n/nodes-langchain`) is a Tools Agent with an iteration cap, a chat-model sub-node from any vendor (OpenAI, Gemini, Anthropic, Ollama, a custom endpoint), a memory sub-node (Simple Memory, or Postgres Chat Memory keyed by a session id, keeping the last *k* messages in a table) and tool sub-nodes (code, call a sub-workflow, think).

**A. Deploy n8n as the agent host; Regnerus exposes tools over HTTP.** Visual editing, which is n8n's strength. It cannot own the Telegram token (section 4), so messages would hop Telegram → Regnerus → n8n → Regnerus. It is a second always-on Node.js service with its own database tables, its tool calls would bypass the RPC budget unless every tool went back through Regnerus, and the investigation logic would live in two places. Rejected.

**B. A separate brain service (Python or Node agent) with Regnerus tools over an internal API.** Smaller than n8n, same split: two deployments, a private API to secure, the budget enforced twice, and a second process's RAM. Rejected.

**C. n8n's structure, built inside Regnerus (chosen).** Each n8n part maps onto something Regnerus already has or gains as a module:

| n8n part | In Regnerus |
| --- | --- |
| Telegram Trigger | the existing update handler (`src/bot/telegram.rs`) |
| AI Agent (Tools Agent, max iterations) | `src/agent/`: a bounded loop, default 8 iterations |
| Chat Model sub-node | one client for the OpenAI chat-completions format with tool calls; provider, URL, key and model are environment variables |
| Postgres Chat Memory (session id, last *k*) | table `agent_messages`, keyed by account and session, last *k* loaded per turn |
| Simple Memory (in-process window) | a bounded in-process session cache, evicted after idle time |
| Tool sub-nodes | typed Rust functions with JSON schemas; the same code the scripts run |
| Call-a-sub-workflow tool | queueing a job (`walk`, `scan`) and resuming when it finishes |
| Execution log | table `agent_runs` |

"Memory aside, brain aside" still holds, just without extra containers: memory is the Postgres service, the brain is the model provider's API, and Regnerus holds the tools and the execution plane. n8n stays useful as a whiteboard for sketching flows; it is not deployed.

## 6. Architecture

```
Telegram ──long poll──▶ Regnerus (one process)
                         │
   message / button ────▶ bot ──▶ agent loop ──▶ model API (any OpenAI-format provider)
                         │          │  ▲
                         │          ▼  │ tool results (truncated)
                         │        tools ───▶ store (Postgres)   ◀── memory: agent_messages,
                         │          │                                agent_notes, evidence graph
                         │          └──▶ job queue (trail_jobs) ──▶ forensics worker
                         │                                             │
                         │                         budget lanes ◀──────┤
                         │                                             ▼
   stream (logsSubscribe) ──▶ pipeline ──▶ identity (scoring) ◀── trail: service gate, funder,
                                                                   flows, deposit test, walk
```

Scripts gather and prove. The scoring rules in `src/identity/score.rs` stay the only way a wallet becomes linked. The brain reads the same evidence, chooses which check to run next, explains results in plain words, and can add one capped review row; it never links.

## 7. Detection engine (phases 1 and 2)

### 7.1 Service gate

Before any funding-family evidence is written for a wallet that is not already linked, the wallet must pass `service_check`. A service is never a person.

1. Any label (exchange, hub, tip, program) → service.
2. **Density:** one `getSignaturesForAddress` with limit 1,000. If the page is full and spans two days or less, the address is busy (six hours at first; a real exchange withdrawal wallet doing about a thousand transactions a day slipped through, so it was widened).
3. **Breadth**, only when busy: read 25 transactions. More than 20 distinct transfer counterparties → service; it is learned as a hub and never followed again.
4. Busy but narrow (a trading bot makes thousands of swaps but few transfers) → person.

The answer is cached in `docs` (`service:<address>`) for seven days. Cost: 1 call for most wallets, 26 for busy ones, once a week.

Bybit's withdrawal wallet fails at step 2 and 3 and is learned as a hub, so it can never be proposed again.

### 7.2 Dust and poisoning

Forensics ignores transfers below a dust floor: 0.001 SOL, or $0.01 in USDC/USDT. These never become counterparties, never count toward totals and never enter a sender list. A wallet card still shows them, marked as dust.

### 7.3 Volume-weighted flows

The fixed floors are replaced by each wallet's own volume. For a sampled wallet, every counterparty gets a share per asset class: SOL, and dollars (USDC and USDT together, both 6 decimals). Its share is the larger of the two:

```
share(cp) = max( sol(cp) / sol_total , usd(cp) / usd_total )
```

No price feed is needed, so nothing breaks when one is down. A wallet that only moved 3.2 USDC sends 100% of its dollar volume to that counterparty, so it is followed.

To keep the walk from fanning out, the share needed rises with depth: 2% from the target, 10% at hop 1, 25% at hop 2, 40% beyond. The number followed per wallet stays capped (12 from the target, 6 further out). An absolute floor still applies (0.01 SOL or $1) so a share of nothing is not followed. `/trail ADDRESS days min` keeps working: a minimum typed by the user is an extra floor on SOL. `WALK_MIN_SOL` defaults to 0, meaning volume-weighted.

The live exit watch keeps per-transfer floors, lowered and made settings: `EXIT_MIN_SOL` (default 0.05) and `EXIT_MIN_USD` (default 1).

### 7.4 Scan on track

Tracking a wallet queues a **scan**: a walk with scan limits (30 days, 2 hops, 40 wallets, 400 calls; each a setting). It runs the deposit test on what it reaches, tags deposit addresses the target paid into itself as tripwires, and sends the tracking user one card: funded by, deposit addresses, and wallets that paid into them. This is the step that answers the admin's test.

### 7.5 Deposit addresses without exchange names

The deposit test today needs the sweep target to be a labelled exchange. Labels are a manual step, so in production nothing qualifies.

New rule: an address whose outflows go (90% or more) to one address that passes the service gate as a service is a **deposit candidate** even when the service has no name. With no name it is held as `pending`: its senders get `shared_sink` evidence (funding, 35), which can make them candidates but never links them alone. The admin is sent one card per unnamed service: "this address receives sweeps from deposit addresses; label it?", with the address linked to Solscan. Labelling it `cex_hot` promotes its pending deposit addresses that the entity paid into directly to `qualified`, which links their senders by proof and turns on the tripwire.

Proof still needs a named exchange. That is deliberate: a payment processor or a casino also collects from many small addresses.

### 7.6 Rotation (phase 2)

- **Tripwires** on qualified deposit addresses: already built (`on_tripwire`). Every new wallet that pays in is linked and announced.
- **Stablecoin funding:** `first_funder` also accepts a first inbound USDC or USDT transfer, so a wallet funded with dollars is traced.
- **Habit profile:** active hours (UTC histogram), usual buy size, median hold time and venue, computed from stored trades per entity. A fresh wallet matching the profile gets habit evidence. Habit stays capped (10) and behaviour alone still cannot link.
- **Test sends:** a first-ever transfer from a linked wallet to a fresh address is followed regardless of size.
- **Untouched addresses (added 2026-12-01, from the owner's experience):** many exchanges sweep a deposit address only when a trade or a withdrawal needs the funds, so "still idle after a few minutes" does not make an address a wallet. An address that received money and never moved it gets no evidence; a dormant watch lists its signatures on a widening schedule (1 h to 30 days, eight calls) and its first movement decides: swept to an exchange, a deposit address; spent or traded, a wallet.

## 8. The brain (phase 3)

### 8.1 Model

One client for the OpenAI chat-completions format with tool calls: `BRAIN_URL`, `BRAIN_API_KEY`, `BRAIN_MODEL`. Any provider that speaks that format works, so the user picks the model by setting three variables. The existing `Reviewer` trait gets a second implementation on the same client, so grey-band reviews can move off Anthropic too. With no `BRAIN_*` set the bot runs exactly as today.

### 8.2 Memory

| Tier | Where | Lifetime | Holds |
| --- | --- | --- | --- |
| Working context | in-process session cache | evicted after `AGENT_IDLE_S` (600) idle | the current turn's messages and truncated tool results |
| Chat history | `docs` kind `agentmem`, one record per account (built this way instead of an `agent_messages` table: same behaviour, no migration) | until replaced | the last *k* (12) questions and final answers; tool traffic stays inside its turn, so the window is small and never cut between a call and its result |
| User notes | `agent_notes` | until deleted | short facts a user asked it to keep ("E#3 is cupsey"), capped per user |
| Case memory | evidence, wallets, deposits, docs | permanent | everything the scripts proved; the shared graph |

The session cache is bounded three ways: at most `AGENT_SESSIONS` (32) sessions, 24 messages and 48 KB per session, and each tool result truncated to 4 KB before it enters context (the full result is stored). Worst case is about 1.5 MB. Evicting a session loses nothing, because every message is already in Postgres; this is the "hold for a few moments, then clear" the user asked for.

### 8.3 Tools

Read-only unless marked. Every RPC-using tool spends from the forensics lane and from the turn's credit cap.

| Tool | Does | Calls |
| --- | --- | --- |
| `wallet(address)` | state, entity, evidence, labels, cached funder | 0 |
| `service_check(address)` | the gate (7.1) | 1 to 26 |
| `funder(address)` | first funder, SOL or stablecoin | up to 6 |
| `flows(address, days)` | the volume-share table (7.3) | up to 31 |
| `deposit_test(address)` | is it a deposit address, and swept to whom | up to 26 |
| `payers(deposit)` | who paid into a deposit address | up to 26 |
| `scan(address)` | queues a scan; the result resumes the conversation | job |
| `entity(id)` | an entity and its wallets | 0 |
| `propose(wallet, entity, reasons)` | writes: one review row, capped at +15 | 0 |
| `remember(subject, note)` | writes: a user note | 0 |

Arguments are validated (addresses must be 32 bytes of base58). Chain text such as token names and memos is passed as data and memos are left out.

### 8.4 Limits

Per turn: 8 iterations and 300 calls. Per user: `AGENT_DAILY_TURNS` (50). Global: `BRAIN_DAILY_CALLS` (500). Every turn is recorded in `agent_runs` with iterations, calls, tokens and outcome, for `/budget`.

### 8.5 Flow

A pasted address still tracks the wallet and starts a scan (7.4). Any other free text, or the **Ask** button on a wallet or entity screen, starts an agent turn in that user's session. When a scan the agent queued finishes, its result is fed back into the session as a tool result and the agent writes the follow-up.

## 9. Profile lens: FOMO and pump.fun (phase 4)

Begins with a spike, because neither has an official API:

1. Capture a FOMO trade and a pump.fun trade with `capture`, and check `classify` reads the trader's wallet when a FOMO relayer pays the fee.
2. Find FOMO's fee-payer address and label it a service. Unlabelled, it would look like one funder or co-signer shared by every FOMO trader.
3. Try one handle lookup on a third-party FOMO API and one pump.fun profile read; record what is returned and the terms.

If FOMO handles resolve to several wallets, "same handle" becomes a **declared** evidence kind, starting as a candidate signal (50) until calibration has graded it. pump.fun profiles are one per wallet, so they matter for reused names, avatars or linked socials (habit family), and for discovery (a leaderboard to feed `/track`). Everything here sits behind a `ProfileSource` trait and is off by default.

### 9.1 Spike result (2026-12-01)

- **FOMO trades read correctly.** They are version 1 transactions signed and paid for by FOMO's relayer `AgmLJBMDCqWynYnQiPCuj9ewsNNsBJXyzoUhD9LJzN51` (verified: 1,000 signatures in 3.1 minutes), with the trader's wallet as the second signer and token owner. `classify` credits the trader (a USDC buy on PumpSwap, captured as `tests/fixtures/fomo_buy.json`), and the fingerprint marks the trade app-paid, so the "builds transactions the same way" signal stays off for FOMO users. Each trade pays a USDC app fee to `HrTf9CzX…XcSq`, owned by `R4rNJHaf…cYX`, and repays the relayer's rent in SOL; both stay inside trade transactions, so neither reaches the funding or exit-watch logic.
- **Built:** the relayer is seeded as an app signer named `fomo` and the fee owner as an app fee, so FOMO trades carry `app: fomo` and neither address can be anyone's funder, sink or wallet.
- **Not built: a handle lens.** FOMO publishes no API; the third-party handle-to-wallet services are unverified. pump.fun's API is unofficial and already moved under its own third-party docs (`/coins/{mint}` answered "Cannot GET"), and its profiles are one per wallet. The owner chose not to depend on outside services for now. Revisit if FOMO publishes an API.

## 10. Copy wizard (phase 5)

Dawn's wizard (size by fixed amount, % of leader's buy, or portfolio-weighted; buys only, buys and sells, hold when down, exit at break-even, reverse; stop loss; minimum market cap), adapted to entities: the leader's buy and portfolio are summed across all of the entity's linked wallets, so a trader splitting one buy over three burners is copied once at the right size. Designed separately when the detection side is proven.

## 11. Railway

No new services and no new volumes. New variables per phase, all optional with defaults. Migration `003_agent.sql` adds `agent_messages`, `agent_notes` and `agent_runs` in phase 3. Deploys stay `git push` to `main` as today.

## 12. Risks and countermeasures

| Risk | Countermeasure |
| --- | --- |
| A busy trading bot is taken for a service | Services must be busy *and* broad in transfers; swaps do not count |
| An unnamed service is a casino or payment processor, merging its users | Unnamed sweep targets give `pending` and 35 points, never proof; proof needs a labelled exchange |
| Volume share fans out on wallets with many small flows | Share threshold rises per hop; branch caps; scan and walk call caps |
| Lower exit-watch floors spend more credits | Floors are settings; one live inspect per destination; service gate before watching |
| The model invents links | It can only add one capped review row; scoring rules unchanged |
| Prompt injection through token names | Chain text passed as data, memos dropped, tools validate arguments |
| Unofficial FOMO and pump.fun APIs change or forbid use | Behind a trait, off by default, spike checks terms first |
| Alchemy stream keeps returning 403 | Separate operational issue; fallback already carries the stream |

## 13. Build order and acceptance

| Phase | Step | Done when |
| --- | --- | --- |
| 0 | Operator: reject `AC5R…jtW2`, label it after checking on Solscan | it is labelled and no longer a candidate |
| 1 | 7.1 service gate | a test: a linked wallet funded by a busy, broad address gives that address no evidence and learns it as a hub |
| 1 | 7.2 dust floor | a test: a dust transfer from a lookalike is not a counterparty or sender |
| 1 | 7.3 volume-weighted flows | a test: a walk follows 1.5 and 3.2 USDC outflows and reaches the deposit address |
| 1 | 7.4 scan on track | a test: `/track` produces a scan card naming the deposit address and its other payers |
| 1 | 7.5 unnamed deposit addresses | a test: a pending deposit becomes qualified when its sweep target is labelled |
| 2 | 7.6 rotation | tests per bullet |
| 3 | 8 brain | tests against a fake model: tool loop, limits, memory eviction, no link without funding |
| 4 | 9 spike, then lens | spike notes; then tests against a fake profile source |
| 5 | 10 wizard | its own design |

## 14. Calls made in this design (the builder's, open to correction)

- The share thresholds (2/10/25/40%), the branch caps and the dust floors are starting values, to be tuned on real wallets.
- Service gate thresholds: 1,000 signatures in six hours, more than 20 counterparties in 25 transactions.
- Scan limits: 30 days, 2 hops, 40 wallets, 400 calls.
- Agent memory limits: 32 sessions, 24 messages, 48 KB, 10 minutes idle, 7 days of history.
- The model provider is left to the user; the client takes any OpenAI-format provider.
