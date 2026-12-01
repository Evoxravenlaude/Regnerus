# On-chain policing, Phase 2 (rotation) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A trader who rotates to a fresh wallet funded with dollars, or seeded with a small test send, is still found.

**Architecture:** Two changes in the trail engine. `first_funder` accepts a first inbound USDC or USDT transfer as well as SOL; the exit watch treats a dollar transfer to a fresh wallet like a SOL one, and follows a linked wallet's small outflow when it is the destination's first-ever inbound transfer.

**Tech Stack:** Rust, tokio, `FakeRpc` and `usdc_tx` from Phase 1.

**Spec:** `docs/superpowers/specs/2026-12-01-onchain-policing-design.md`, section 7.6

## Global Constraints

- Dollar amounts never enter the exchange hop match or the habit check: those compare lamports. A dollar withdrawal from an exchange is remembered but not matched.
- A dollar transfer to an established plain wallet is still a payment, not a shared sink (Phase 1 behaviour kept).
- A small send is checked with one signature listing (limit 10) before any transaction is read.
- Evidence wording becomes "first funds" instead of "first SOL".
- The habit profile (hours, sizes) from section 7.6 moves to Phase 3 as the brain's `compare` tool: behaviour already has the fingerprint and rotation timing, and the habit family is capped at 10.

## Review Focus

1. **A USDC withdrawal from an exchange** must not be hop-matched against SOL deposits (unit mix). Test in Task 1.
2. **A small send to an old address** costs one listing and nothing else. Test in Task 2.
3. **Dust** stays dust: a small send under the dust floor is never queued. Test in Task 2.

---

### Task 1: Dollar funding

**Files:** Modify `src/trail/back.rs` (`Funder` gains `mint: Option<String>`; `first_funder`; `job_trace_back`), `src/trail/exit.rs` (`job_inspect` fresh-wallet branch), `src/identity/score.rs` (two descriptions), `README.md`, `tests/identity.rs:185`, `tests/trail.rs:96`. Test: `tests/trail.rs`.

- [ ] Tests: `a_wallet_first_funded_with_usdc_by_a_linked_wallet_becomes_a_candidate` (trace back gives `direct_funding` 45 with `details.mint == USDC`; a USDC withdrawal from a labelled hot wallet gives no evidence and no `cexfund` doc) and `usdc_sent_to_a_fresh_wallet_marks_a_successor` (live 20 USDC from `WALLET`, after the idle looks the destination is a candidate with `direct_funding`).
- [ ] Implement; run `cargo test`.

### Task 2: Test sends

**Files:** Modify `src/trail/exit.rs` (`on_transfer` queues small non-dust outflows with `"small": true`; `job_inspect` drops them unless the transfer is the destination's oldest signature in a listing of under 10). Test: `tests/trail.rs` (and adjust `sol_sent_to_a_fresh_wallet_marks_a_successor_once_it_is_clear_it_is_not_a_deposit`, whose 0.01 SOL change now goes to an address with history).

- [ ] Tests: `a_small_first_send_to_a_fresh_wallet_is_followed` (0.01 SOL to a fresh address that later moves funds: candidate with `direct_funding`; 0.01 SOL to an address with history: no wallet row and exactly one `sigs:` call for it; 0.0005 SOL: no job).
- [ ] Implement; run `cargo test`, clippy, fmt.
