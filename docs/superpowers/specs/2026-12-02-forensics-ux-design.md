# Forensics screens (Phase 7): design

Date: 2026-12-02. Follows the UI partition (`2026-12-01-ui-partition-design.md`). Arranges what the trail engine already finds; the detection rules are unchanged.

## 1. Intent, in the owner's words

Detection works: paste a wallet and the bot follows its money to an exchange. The presentation does not. For someone doing on-chain forensics every card read like an essay, and someone auditing twenty wallets got one essay per paste. The owner asked for a clean button interface where one tap leads to the next, in plain words.

The investigation, as the owner works it:

1. **Paste a wallet.** The bot scans it and highlights the **figureheads**: the exchanges (or busy addresses that look like exchanges) its money ends up at.
2. **The deposit address is what is tracked.** A trader's deposit address at an exchange stays the same however often the trader rotates wallets; the exchange sweeps it into its hot wallet, which has massive volume and transaction counts. That is how a deposit address is told from a wallet.
3. **Under each figurehead, every other wallet that pays the same deposit address**, apart from the pasted one. Rank them by **volume**, or by **how new** they are, on another button.
4. **Behaviour:** does a wallet trade on FOMO, on pump.fun? Did it fund the same wallets?
5. **The unsure zone:** new wallets that funded or were funded by the trader. Not sure yet, but new: audit them.
6. **Watch:** the trader and its deposit address stay on the WebSocket, so a new wallet that pays in is caught.

The brain (the chat model with memory and tools) is there because hard-coded rules miss cases: it should be the versatile fallback, and its answers should be addresses and numbers, not paragraphs.

## 2. Principles

- **One wallet, one message.** A pasted wallet's card is redrawn when its scan lands, with what the scan found listed on it. No second card, no burst of alerts about the case being looked at.
- **Headline first, the rest behind a button.** A card says what it is, then two to five facts, then at most one italic line. Points, families and caps live on the wallet card only.
- **Plain words.** See the glossary (section 6).
- **Alerts that ask for a decision go alone.** Never merged with other news, so their buttons are never mixed with another card's.
- **Drawing a screen never reads the chain.** Two buttons do (Behaviour, Update), in the background, and redraw their card when done.

## 3. The screens

```
paste a wallet ─▶ trader page ─▶ deposit address ─▶ its payers ─▶ one wallet
                      │  (cash-outs: exchange ▸ deposit address)        │
                      ├▶ to check: possible wallets, funded-not-used    ├▶ behaviour
                      ├▶ linked wallets                                 └▶ history
                      └▶ trades
```

**Trader page** (the case card; `/entity`, a pasted wallet, `ev:`):

```
✅ Trail scanned. Found:
• 🔗 EUeh…m9a4 linked: it paid into its deposit address
• ❓ EUiF…sGDW needs its exchange named
• 🟡 EUhN…qjZ9 could be its wallet (45)

👤 E#1 whale · tracking · 🔔 followed
🔗 3 wallets · started from FwyS…Mcb4
💸 Funded by Bybit (a withdrawal) · 20 SOL · 30d ago

🏦 Cash-outs
Bybit · EUUw…ULJ5
└ 📥 EUdp…jcuh · 👁 watched · 3 payers · 10 SOL + $40.00
❓ Unknown exchange · EV18…NJnP
└ 📥 EUiF…sGDW · ❓ needs a name · 1 payer · 3 SOL
🟡 To check: 1 · ⏳ funded, not used: 1
[👁 Bybit · EUdp…jcuh] [❓ EUiF…sGDW]
[🟡 To check (1)] [🔗 Wallets (3)]
[📈 Trades] [🧭 Trail] [🧠 Ask]
[🔕 Mute] [⚡ Auto-copy]
[🔄 Refresh]
```

**Deposit address** (`dp:`): the exchange and its hot wallet, the trader, whether it is watched, and every payer, ranked by value (`💰 Volume`) or newest first (`🆕 Newest`). Each payer: where it stands (🔗 the trader's, 👤 another trader's, 🟡 possible, ⚪ unknown), what it paid, how many payments, how old the wallet is. The full addresses sit folded at the foot, to copy. Admins name the exchange from here when it has no name; `🔄 Update` reads the address again.

**One wallet** (`wc:`): where it stands and why (its strongest reasons with their points), what it paid into, its age, its behaviour once read, the AI reviewer's note; ✅ It's them / ❌ Not them for admins; 🔬 Behaviour, 📜 History, 🧭 Trail.

**To check** (`tc:`, and everyone's under Forensics): possible wallets, strongest first, each with its strongest reason; then the addresses the trader funded that have not moved money yet.

**An audit:** several wallets pasted in one message (numbered, bulleted or comma-separated; a sentence that names two wallets is a question, not a list) are each tracked as one would be, and one card lists them all, redrawn as their scans land.

**Exchanges to name** (Forensics, when any wait): every busy address deposit addresses empty into that has no name, with its deposit addresses and traders; one tap to the question.

## 4. What the screens need that was not kept before

All `docs`, so no migration:

| Kind | Key | Written by | Holds |
| --- | --- | --- | --- |
| `payers` | deposit address | walk, exit watch, tripwire, the brain's deposit test, Update | each wallet that paid in: SOL, dollars, payments, first and last |
| `born` | wallet | service gate (free: the same 1,000-signature listing), walks and exit watch for payers, the tripwire (a queued `born` job), Behaviour | its oldest transaction, or that it is busier than one listing |
| `profile` | wallet | Behaviour (about 16 calls; kept 6 hours) | buys, sells, venues and apps (pump.fun, PumpSwap, FOMO…), where most of its money went and came from |
| `dormant` | address | the dormant watch | funded by the trader, not moved yet: the "⏳ not used" list |
| `scanq` | wallet | tracking, cleared by its scan | "Scanning its trail" on the card |
| `anchor` | `account:e:ID` or `account:b:ID` | the message a paste got | what the scan redraws |
| `batch` | `account:ID` | an audit | its wallets |

Samples now count the app of each trade (from the fingerprint), which is how FOMO is named.

## 5. Delivery

- `Notifier::alert`: paced like everything else, never merged. Used for possible and linked wallets, the exchange question, a trader gone quiet, bait, merge hints, trail results and the brain's answers. Signal cards (BUY and SELL) still merge in a burst, as before.
- While a pasted wallet's scan runs, alerts about its trader for the user who pasted it are held (`hold_for_case`) and listed on the card the scan redraws. On an audit they are kept with the audit and listed under "Found", each line marked with its trader (the newest eight shown). Followers who did not paste it get them as they happen. If the card cannot be redrawn, or the job fails, the held alerts are sent as they would have been: nothing is lost.
- Possible-wallet and linked alerts are drawn per follower: only admins get the buttons that decide for everyone.

## 6. Words

| Old | Now |
| --- | --- |
| entity | trader (E#1 stays its id) |
| candidate | possible wallet; the list is "To check" |
| tripwire | watched (👁) deposit address |
| pending deposit, unnamed service | ❓ needs a name; Unknown exchange |
| lead deposit | 🧭 lead |
| rejected deposit | shared (too many payers to be one person's) |
| successor | it funded it first |
| untouched, dormant | funded, not used yet |
| shared sink | pays the same address |
| families, caps, sources | not shown outside the wallet's reasons |

Commands keep their names (`/entities`, `/candidates`).

## 7. Navigation

Screens opened from a list carry a short tag in their button data so « Back returns there without the bot remembering anything: `t` traders, `c` everyone's to-check list, `u` exchanges to name, `b<id>` an audit, `e<id>` a trader page, `x<id>` its cash-outs, `k<id>` its to-check list, `l<id>` its wallets, `d<prefix>` a deposit address by its first eight characters (an address and a tag must fit Telegram's 64 bytes; the prefix is looked up among the `payers` keys). Alerts open their wallet in place, so a decision replaces the alert and cannot be pressed twice. A wallet opened from a brain answer opens as a new message, so the answer stays.

Old buttons keep working: `y:`, `c:`, `n:`, `e:`, `r:`, `lx:`, `lo:`, `ln:` and the rest are still answered.

## 8. The brain

- The system prompt asks for a fixed shape: the finding in one line, then sections (`Exchanges:`, `Deposit addresses:`, `Wallets:`, `New wallets:`, `Not sure:`, `Next:`), one address per `- ` item with its amount, age, state and E# id, largest first; no paragraphs or markdown, 25 lines at most.
- Its answer is drawn as a list: every address a short link, a button per address (up to six), and the full addresses folded at the foot. Markdown it was told not to use is dropped.
- `deposit_test` now lists every payer with what it paid and its age, and keeps them for the deposit screen. A new tool, `behaviour`, reads a wallet's latest transactions (venues and apps, buys and sells, where its money goes).
- 🧠 Ask on a trader page asks about that trader ("About E#1: …"); the page comes back with the question on it, and the answer comes as its own message.

## 9. Calls made (the builder's, open to correction)

- **Ranking by volume** adds SOL and dollars at the venue's SOL price (a Jupiter quote, held a minute). With no venue it falls back to shares: each payer counts by the larger of its share of the SOL and its share of the dollars.
- **Age** is the oldest of up to 1,000 signatures. A wallet with more is "busy" and sorts last on Newest.
- **Payers are what the bot saw:** the deposit address's last 30 to 40 transactions when it was read, plus every payment the tripwire has seen since. Update reads it again.
- **A list is an audit** only when it is two or more addresses and nothing else; at most 25 per message.
- **The scan's findings on the card** are listed up to six, then "and N more".
- **The trace-back** (20 seconds after a paste) is not held: a possible parent it finds is an alert of its own, before the scan lands.

## 10. Not built

- A drawn map of the case (bubbles): the screens are lists.
- Paging past ten payers on a deposit screen; a personal deposit address has eight at most, and the brain's deposit test lists twenty.
- Live prices for valuing tokens other than SOL and dollars: they count as payments, not volume.
