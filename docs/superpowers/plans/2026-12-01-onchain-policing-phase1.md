# On-chain policing, Phase 1 (detection core) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A tracked wallet's funder chain, deposit addresses and sibling wallets are found without exchange labels or SOL floors hiding them, and services such as exchange hot wallets are never proposed as anyone's wallet.

**Architecture:** Five changes inside the existing trail engine (`src/trail/`) and the scoring entry point (`App::add_evidence`). A service gate runs before funding evidence; a dust floor runs where transactions are sampled; the walk ranks counterparties by their share of each wallet's own SOL and dollar volume; tracking queues a scan (a walk with scan limits); deposit addresses that sweep to an unnamed service are held as pending until an admin names the service.

**Tech Stack:** Rust 2024, tokio, serde_json, the in-memory store and `FakeRpc` for tests.

**Spec:** `docs/superpowers/specs/2026-12-01-onchain-policing-design.md` (sections 7.1 to 7.5)

## Global Constraints

- Scoring rules in `src/identity/score.rs` do not change. Behaviour alone never links; proof needs a labelled exchange.
- Every RPC call made by new code uses `Lane::Forensics`.
- New settings are optional with defaults, read in `Settings::from_lookup`, and listed in `.env.example`.
- Test harness turns new chat-producing features off by default (`SCAN_ON_TRACK=off`), matching how `CARDS` and the send queue are handled; their own tests turn them on.
- Gate: 1,000 signatures spanning at most 6 hours is busy; busy and more than 20 transfer counterparties in a 25-transaction sample is a service; answers cached 7 days in `docs` kind `service`.
- Dust: SOL under 1,000,000 lamports (0.001); USDC or USDT under 10,000 raw ($0.01).
- Shares needed by hop of the wallet being expanded: 0.02, 0.10, 0.25, 0.40 (hop 3 and beyond). Branch: 12 from the target, 6 further out. Floors: 0.01 SOL or $1.
- Scan: 30 days, 2 hops, 40 wallets, 400 calls, queued 60 s after tracking.
- `cargo test`, `cargo clippy --all-targets -- -D warnings` and `cargo fmt --check` pass after every task.

## Review Focus

1. **Dust into a tripwire.** Anyone can send $0.000001 of USDC to a known deposit address; it must not link the sender by proof. Test in Task 2.
2. **An RPC error in the gate.** The gate must not block evidence or cache a guess when the node fails. Test in Task 1.
3. **A busy trading bot.** Thousands of swaps, few transfers: a person, not a service. Test in Task 1.
4. **`/trail ADDRESS days min` typed by a user.** A typed minimum keeps working as a SOL floor. Covered by the existing walk test, kept green in Task 3.
5. **Labelling a service that has pending deposits from two entities.** Each pending deposit is promoted for its own entity only. Test in Task 5.

---

### Task 1: Service gate before funding evidence

**Files:**
- Create: `src/trail/service.rs`
- Modify: `src/trail/mod.rs` (add `pub mod service;`), `src/identity/mod.rs:79-96` (`add_evidence`)
- Test: `tests/trail.rs`

**Interfaces:**
- Produces: `impl App { pub async fn service_check(&self, address: &str) -> Option<bool> }`: `Some(true)` service, `Some(false)` person, `None` when the node failed (not cached).
- Produces: constants `SERVICE_PAGE: usize = 1_000`, `SERVICE_SPAN_S: i64 = 21_600`, `SERVICE_CACHE_S: i64 = 604_800` in `src/trail/service.rs`.

- [ ] **Step 1: Write the failing tests** in `tests/trail.rs`, with a helper `fn busy(h: &Harness, address: &str, recipients: u8)` that pushes 1,000 `SignatureInfo` rows with block times one second apart onto `address` and stores `recipients` SOL transfers from it to distinct `addr(150 + i)`:
  - `a_busy_broad_funder_is_a_service_and_gets_no_evidence`: `busy(&h, &bybit, 25)`, `bybit` sends 10 SOL to `WALLET`, `/track WALLET`, advance 30, work. Assert `h.store.wallet(&bybit)` is `None`, `h.app.labels.get(&bybit).map(|l| l.class) == Some(LabelClass::Hub)`, and `h.store.doc("service", &bybit)` holds `{"service": true}`.
  - `a_busy_trading_bot_with_few_transfers_is_still_a_person`: `busy(&h, &bot, 3)` and the same funding; assert the bot becomes `Candidate` at 45 with `funded_linked`.
  - `the_gate_lets_evidence_through_when_the_node_fails`: mark the funder's signature listing as failing (add `broken_sigs: Mutex<HashSet<String>>` to `FakeRpc`, returning `RpcError::Http(503)` from `get_signatures` for listed addresses); assert the funder becomes a `Candidate` and no `service` doc exists.

- [ ] **Step 2: Run** `cargo test --test trail busy` and `cargo test --test trail gate`. Expected: the first and third fail (the funder is proposed / no doc), the second passes.

- [ ] **Step 3: Implement `service_check`** in `src/trail/service.rs`: labels first (any label is a service), then the cached doc, then one `get_signatures(address, None, SERVICE_PAGE, Lane::Forensics)`; busy when the page is full and newest minus oldest `block_time` is at most `SERVICE_SPAN_S`; when busy, `sample_wallet(address, 40, 25, None, Lane::Forensics)` and service when distinct flow counterparties exceed 20, calling `learn_hub`. Cache `{"service": bool, "at": now}`; a cached answer older than `SERVICE_CACHE_S` is ignored.

- [ ] **Step 4: Call it from `add_evidence`** after the label check: when `family_of(kind_name) == family::FUNDING`, the wallet is not already `Linked`, and `service_check` returns `Some(true)`, return `Ok(None)`.

- [ ] **Step 5: Run** `cargo test`. Expected: all pass, including the existing trail tests.

- [ ] **Step 6: Commit** `feat: service gate keeps exchange hot wallets out of funding evidence`.

### Task 2: Dust floor in forensics and tripwires

**Files:**
- Modify: `src/trail/mod.rs` (`read_into`), `src/trail/exit.rs` (`on_tripwire`)
- Test: `tests/trail.rs`, `tests/common/mod.rs`

**Interfaces:**
- Produces: `pub fn is_dust(mint: Option<&str>, amount_raw: u64) -> bool` in `src/trail/mod.rs`. True for SOL under 1,000,000 lamports and USDC/USDT under 10,000 raw; false for other mints.
- Produces (tests): `pub fn usdc_tx(from: &str, to: &str, raw: u64, signature: &str, block_time: i64) -> Value` and `FakeRpc::usdc(&self, from, to, raw, signature, block_time)` in `tests/common/mod.rs`, listing the signature in both owners' histories. The transaction has a `transferChecked` from the sender's token account to the receiver's, with pre and post token balances naming both owners and the USDC mint.

- [ ] **Step 1: Write the failing tests:**
  - `dust_is_not_a_counterparty`: `assert!(is_dust(None, 999_999) && !is_dust(None, 1_000_000))`, `assert!(is_dust(Some(USDC), 9_999) && !is_dust(Some(USDC), 10_000))`, `assert!(!is_dust(Some("mintX"), 1))`; then a wallet with one real 2 SOL inflow and one 1-raw USDC inflow from a lookalike: `sample_wallet` returns exactly one flow.
  - `dust_paid_into_a_tripwire_links_nobody`: after the existing deposit setup (`with_deposit`, advance 120, work), a stranger pays 1 raw USDC into the deposit address; `process_signature(&deposit, ...)` then assert the stranger has no wallet row and `proof_count` is unchanged.

- [ ] **Step 2: Run** `cargo test --test trail dust`. Expected: FAIL (`is_dust` not defined).

- [ ] **Step 3: Implement** `is_dust`; skip dust flows in `read_into`; skip dust inflows in `on_tripwire`.

- [ ] **Step 4: Run** `cargo test`. Expected: all pass.

- [ ] **Step 5: Commit** `feat: dust and poisoning transfers are not counterparties or tripwire proof`.

### Task 3: Volume-weighted walk, SOL and dollars

**Files:**
- Modify: `src/trail/walk.rs`, `src/config.rs` (`WALK_MIN_SOL` default 0), `src/bot/cards.rs` (`walk_card`), `src/bot/more.rs:123-131`
- Test: `tests/trail.rs`

**Interfaces:**
- Produces: `#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)] pub struct Amount { pub lamports: u64, pub usd_raw: u64 }` in `src/trail/walk.rs`.
- Produces: `pub struct Share { pub who: String, pub inflow: Amount, pub outflow: Amount, pub share: f64 }` and `pub fn shares(sample: &Sample) -> Vec<Share>` (sorted by share, largest first; USDC and USDT count as dollars; other mints ignored).
- Produces: `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub struct WalkSpec { pub days: i64, pub min_lamports: u64, pub hops: u32, pub wallets: usize, pub credits: u64 }` and `impl Settings { pub fn walk_spec(&self, days: i64, min_lamports: u64) -> WalkSpec }`.
- Changes: `App::walk(&self, target: &str, spec: WalkSpec) -> Result<WalkReport, JobError>`; `WalkReport.edges: Vec<(String, String, Amount, u32)>`; `WalkReport.withdrawals: Vec<(String, String, Amount)>`; `WalkReport` gains `scan: bool` (set by Task 4).
- Replaces: `totals()`.

- [ ] **Step 1: Write the failing test** `a_walk_follows_small_dollar_flows_to_a_deposit_address`: label `hot()` as `CexHot "Bybit"`; `WALLET` receives 50 SOL from `addr(80)`; `WALLET` sends 1,500,000 raw USDC to `deposit` (`addr(81)`) and 3,200,000 raw to `addr(82)`; `addr(83)` also pays 2,000,000 raw into `deposit`; `deposit` sends 3,500,000 raw USDC to `hot()`. `/trail WALLET` (no minimum), work. Assert the card contains `"Bybit · 1 hop away · 2 senders · personal"` and `"$1.50"`, the deposit is `Qualified`, and `addr(83)` is `Linked` by `Proof`. Update `a_walk_stops_at_its_credit_cap_and_says_so` to call `h.app.walk(WALLET, h.app.settings.walk_spec(30, 5 * SOL))`.

- [ ] **Step 2: Run** `cargo test --test trail walk`. Expected: the new test FAILS (deposit not reached).

- [ ] **Step 3: Implement** `shares`, `WalkSpec`, and the walk's counterparty rule: dust floors per Global Constraints; when `spec.min_lamports > 0`, a counterparty also needs SOL volume of at least that; follow when `share >= THRESHOLDS[hops.min(3)]`, up to the branch cap. `walk_card` prints amounts as SOL, dollars (`$1.50`) or both, and its header says `volume-weighted flows` when `min_lamports == 0`, else `flows of X and up`. `job_walk` and `cmd_trail` build the spec with `walk_spec`.

- [ ] **Step 4: Run** `cargo test`. Expected: all pass, including `the_walk_follows_the_largest_flows_to_an_exchange_and_tags_what_it_finds` unchanged.

- [ ] **Step 5: Commit** `feat: the walk follows each wallet's largest flows by share, in SOL and dollars`.

### Task 4: Scan on track

**Files:**
- Modify: `src/config.rs` (`scan_on_track`, `scan_days`, `scan_hops`, `scan_wallets`, `scan_credits`; `pub fn scan_spec(&self) -> WalkSpec`), `src/bot/commands.rs:559-566` (`cmd_track`), `src/trail/walk.rs` (`job_walk` reads `"scan": true`), `src/bot/cards.rs` (`walk_card` title), `tests/common/mod.rs` (harness sets `SCAN_ON_TRACK=off`), `.env.example`, `README.md`
- Test: `tests/trail.rs`

**Interfaces:**
- Consumes: `WalkSpec`, `App::walk` from Task 3.
- Produces: settings `SCAN_ON_TRACK` (default on), `SCAN_DAYS` 30, `SCAN_HOPS` 2, `SCAN_WALLETS` 40, `SCAN_CREDITS` 400; job payload `{"scan": true, "chat": <account id>}`.

- [ ] **Step 1: Write the failing test** `tracking_a_wallet_scans_it_and_reports_its_deposit_address`: `harness_with(&[("SCAN_ON_TRACK", "on")])`, the dollar-flow setup from Task 3, `/track WALLET`; assert no scan card before 60 s (`advance(30)`, work, inbox lacks `"Scan of"`), then `advance(40)`, work; assert the admin's inbox contains `"Scan of"`, `"Bybit · 1 hop away"` and `"Tagged 1 deposit address for E#1"`.

- [ ] **Step 2: Run** `cargo test --test trail tracking_a_wallet_scans`. Expected: FAIL.

- [ ] **Step 3: Implement**: `cmd_track` enqueues `walk` with the scan payload and a 60 s delay when `scan_on_track`; `job_walk` uses `scan_spec()` and sets `report.scan`; `walk_card` titles a scan `🔎 <b>Scan of …</b>`. Add the five settings to `.env.example` and a line under "What it does" in `README.md`.

- [ ] **Step 4: Run** `cargo test`. Expected: all pass.

- [ ] **Step 5: Commit** `feat: tracking a wallet scans its trail and reports deposit addresses`.

### Task 5: Deposit addresses that sweep to an unnamed service

**Files:**
- Modify: `src/trail/mod.rs` (new `sweep_target`), `src/trail/walk.rs` (`walk`, `job_walk`), `src/trail/exit.rs` (`job_inspect`), `src/bot/more.rs` (`/label` calls promotion), `src/bot/cards.rs` (`label_ask_card`)
- Test: `tests/trail.rs`

**Interfaces:**
- Consumes: `service_check` (Task 1).
- Produces: `pub enum Sweep { Named(String), Unnamed(String) }` and `impl App { pub async fn sweep_target(&self, sample: &Sample) -> Option<Sweep> }`: `Named(exchange)` as `swept_to_exchange` today; else `Unnamed(address)` when at least 90% of outflows go to one address that is a `Hub` label or passes `service_check` as a service.
- Produces: `FoundDeposit.unnamed: Option<String>`; pending deposit docs `docs` kind `pendingdep`, key the deposit address, value `{"entity": i64, "service": String, "direct": bool, "senders": [String]}`; label prompts once per service in `docs` kind `labelask`.
- Produces: `impl App { pub async fn promote_unnamed(self: &Arc<Self>, service: &str, exchange: &str) -> StoreResult<usize> }`, returns deposits promoted to `Qualified`.

- [ ] **Step 1: Write the failing tests:**
  - `a_deposit_address_swept_to_an_unnamed_service_is_a_lead_until_the_service_is_named`: `busy(&h, &svc, 25)`; the dollar-flow setup with `svc` in place of the labelled `hot()`, unlabelled; `/trail WALLET`, work. Assert the deposit is `Pending` with exchange `"unnamed"`, `addr(83)` is `Seen` at 35 with `shared_sink`, and the admin's inbox contains `"Is this an exchange?"` and `svc`. Then `/label {svc} cex_hot Bybit`; assert the deposit is `Qualified` with exchange `"Bybit"` and `addr(83)` is `Linked` by `Proof`.
  - `naming_a_service_promotes_each_pending_deposit_for_its_own_entity`: two tracked entities each with a direct pending deposit sweeping to the same `svc`; after `/label`, each deposit's senders are linked to their own entity only.

- [ ] **Step 2: Run** `cargo test --test trail unnamed` and `cargo test --test trail naming_a_service`. Expected: FAIL.

- [ ] **Step 3: Implement** `sweep_target`; use it in `walk` (hops > 0) and `job_inspect`; unnamed deposits are stored `Pending` with exchange `"unnamed"`, senders get `shared_sink`, the `pendingdep` doc is written, and admins get `label_ask_card` once per service (Solscan link, `<code>/label ADDRESS cex_hot NAME</code>`). `/label ... cex_hot NAME` calls `promote_unnamed`: rename each pending deposit's exchange; direct ones become `Qualified`, their stored senders get `deposit_proof`, and `refresh` is notified.

- [ ] **Step 4: Run** `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check`. Expected: all clean.

- [ ] **Step 5: Commit** `feat: deposit addresses of unnamed services are leads until an admin names the service`.
