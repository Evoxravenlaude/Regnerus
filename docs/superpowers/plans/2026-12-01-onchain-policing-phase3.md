# On-chain policing, Phase 3 (the brain) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Free text sent to the bot is answered by a model that investigates with the trail engine's own tools, remembers the user's recent conversation, and can never link a wallet by itself; the grey-band reviewer runs on the same model.

**Architecture:** n8n's AI Agent shape inside the process (design section 5, approach C). `src/brain/` holds a `ChatModel` trait with an OpenAI-format client, a `Reviewer` on top of it, the tools, and the agent loop. Telegram text that is neither a command, an address nor a pending answer starts a background turn.

**Tech Stack:** reqwest, serde_json, tokio; uncensoredlabs.dev (`UL_BASE_URL`, `UL_API_KEY`) with `deepseek-v4.1-flash-1017-abliterated`.

**Spec:** `docs/superpowers/specs/2026-12-01-onchain-policing-design.md`, section 8

## Global Constraints

- Settings: `BRAIN_URL` (else `UL_BASE_URL`), `BRAIN_API_KEY` (else `UL_API_KEY`), `BRAIN_MODEL` (default `deepseek-v4.1-flash-1017-abliterated`), `AGENT_MAX_STEPS` 8, `AGENT_TURN_CREDITS` 300, `AGENT_DAILY_TURNS` 50 per user, `BRAIN_DAILY_CALLS` 500, `AGENT_IDLE_S` 600, `AGENT_SESSIONS` 32, `AGENT_WINDOW` 12. No brain configured: the bot behaves exactly as before.
- When a brain is configured it is also the reviewer (the user asked for a model other than Anthropic).
- Memory: `docs` kind `agentmem`, key the account id: `{"messages": [...], "notes": [...], "at": ...}`. Only user questions and final answers are stored, each cut to 2,000 characters; at most `AGENT_WINDOW` messages and 20 notes. RAM sessions are evicted after `AGENT_IDLE_S` or beyond `AGENT_SESSIONS`.
- Tool results pass through `review::casefile::sanitize` and are cut to 4,000 characters before entering context.
- Tools: `wallet`, `entity`, `service_check`, `funder`, `flows`, `deposit_test`, `scan`, `remember`, `propose`. `propose` is admin-only and writes one `ai_review` row (+15); scoring rules are unchanged, so it cannot link a wallet without funding evidence.
- A turn runs in a background task: the user gets an immediate "Looking into it" notice and the answer as a new message.

## Review Focus

1. **The model asks for tools forever.** The turn stops at `AGENT_MAX_STEPS` and says so. Test.
2. **The model invents an address or passes junk.** Arguments are validated; a bad one returns an error to the model, not a panic. Test.
3. **A non-admin asks it to link a wallet.** `propose` refuses. Test.
4. **The provider is down or out of credit.** The user gets the provider's error in plain words, never the key. Test (live client against a local server).
5. **Memory is cleared from RAM when idle** but the conversation survives in the store. Test.

---

### Task 1: Model client and reviewer

**Files:** Create `src/brain/mod.rs`. Modify `src/lib.rs`, `src/config.rs`, `src/app.rs` (`brain()` / `set_brain()`), `src/main.rs`, `.env.example`. Test: `tests/live.rs` (client against `MockHttp`), `tests/review.rs` (reviewer on a fake model).

- `#[async_trait] pub trait ChatModel: Send + Sync { async fn chat(&self, messages: &[Value], tools: &[Value]) -> Result<Value, String>; fn model(&self) -> String; }`, returning the assistant message object.
- `pub struct OpenAiChat` (`new(base_url, key, model) -> Result<Self, String>`): `POST {base}/chat/completions` with `Authorization: Bearer`, `max_tokens` 1200, `temperature` 0.2; errors carry status and the provider's message, never the key.
- `pub struct BrainReviewer(Arc<dyn ChatModel>)` implementing `Reviewer` with `review::SYSTEM_PROMPT` and `parse_review`.

### Task 2: Tools, loop and memory

**Files:** Create `src/brain/tools.rs`, `src/brain/agent.rs`. Test: `tests/agent.rs` with a scripted `FakeChat`.

- `impl App { pub async fn ask_brain(self: &Arc<Self>, account: &Account, text: &str) -> String }` and `pub fn agent_sessions(&self) -> usize`.
- Tests: tool round trip answers; step limit; bad arguments; memory window across turns and idle eviction; `propose` admin-only and unable to link alone; daily turn limit.

### Task 3: Telegram

**Files:** Modify `src/bot/commands.rs` (`run_command` free-text branch), `src/bot/cards.rs` (help line), `README.md`. Test: `tests/agent.rs` (`free_text_starts_a_turn_and_the_answer_arrives`), existing bot tests unchanged without a brain.
