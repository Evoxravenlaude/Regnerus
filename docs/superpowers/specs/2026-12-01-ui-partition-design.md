# UI partition (Phase 6): design

Date: 2026-12-01. Follows the copy suite (`2026-12-01-copy-suite-design.md`).

## Intent

The owner asked for forensics and copy trading to be separate sections, and for the copy side to work like Dawn's copy-trade suite (screenshots in the conversation: the Copytrade home with "Your Tasks", "Follow a Trader", a step-by-step setup ending in a review, and a task page with Pause, Edit size, Target wallets, Settings, Activity and Delete). This phase arranges what exists; it adds no new detection or trading logic.

## Screens

Home keeps its status block and becomes two doors:

```
🛡 Regnerus
├ Mode: 📄 Paper
├ Forensics: 3 entities · 2 candidates
└ Copy: 1 task on auto · 0 open copies
[🔎 Forensics] [📈 Copy trading]
[👛 Wallets] [🩺 Status] [⏸ Pause]
[🛠 Admin]                      (admins)
[🔄 Refresh] [✖️ Close]
```

Forensics, everything about who is who:

```
🔎 Forensics
Paste a wallet to track it, or ask anything in plain words.
├ Entities: 3 · Candidates: 2
└ Deposit addresses: 2 tripwires · 1 waiting for a name
[📋 Entities (3)] [🟡 Candidates (2)]
[➕ Track a wallet] [🔍 Look up a wallet]
[🧭 Trail to an exchange] [🫧 Holder map]
[🔎 Find an entity] [🧠 Ask]        (Ask when a brain is set)
[« Home]
```

Copy trading, Dawn's Copytrade home:

```
📈 Copy trading
Your tasks · 1 on auto · paper
├ 🟢 E#1 whale · 10% of leader · Break-even exit
└ ⏸ E#4 cupsey · Fixed 0.1 SOL · Buys + Sells
[🟢 E#1 whale] [⏸ E#4 cupsey]      (one button per task, to its page)
[➕ Follow a trader]
[📂 Positions (0)] [📊 Results]
[🧾 Paper results] [⚙️ Defaults · Paper]
[« Home]
```

"Follow a trader" is Dawn's wizard, five steps and a review, each a card with Back and Cancel:

1. **Trader:** the entities you track, one button each (paste a wallet first to add one).
2. **Buy size:** Fixed amount / % of leader's buy / Portfolio weighted, each explained with Dawn's worked examples.
3. **Amount:** presets for the chosen kind (0.05 · 0.1 · 0.25 · 0.5 SOL; 5 · 10 · 25 · 50%; 0.50x · 1.00x · 2.00x) and Custom, which asks for a typed value.
4. **What to copy:** Buys only / Buys + Sells / Hold when down / Break-even exit, explained as in Dawn.
5. **Min market cap:** $50K · $100K · $250K · $1M · Skip.
6. **Review:** trader, size, what to copy, filter, paper or live → **✓ Create task**: the follow goes to auto and the task is saved.

A task's page, Dawn's task page:

```
📈 E#1 whale
Status └ 🟢 Live (paper)
Trader └ 2 linked wallets
Size   ├ 10% of the leader's buy, at most 1 SOL
       └ What to copy: hold while down, then exit at break-even
Your performance
       ├ Invested: 0.15 SOL
       ├ Realised: +0.02 SOL
       └ Copies: 3 · 1 open
[⏸ Pause] [⚙️ Settings]
[🎯 Target wallets] [📋 Activity]
[🗑 Delete]
[« Copy trading]
```

## Decisions (the builder's, open to correction)

- The wizard's draft lives in `docs` kind `copydraft`, key the account; Create copies it into the task and sets the follow to auto; Cancel deletes it.
- Pause on a task page sets the follow to cards (cards keep coming, copies stop); Resume sets it back to auto. Delete sets the follow to off and deletes the task, after a second tap.
- The task page shows no current value for open copies (Dawn shows a dash too): valuing them needs a quote per token, which the monitor already does every pass; realised results are exact.
- The old screens (`m:tools`, `m:settings`, entities, positions) stay reachable from inside the sections; nothing is removed.
- Admin corrections stay commands, as today.

## Build order

1. Home with two doors, the Forensics section, the Copy trading section.
2. The wizard.
3. The task page.
