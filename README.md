# Regnerus

*Regnerus* is how Saxo Grammaticus, writing the history of the Danes in Latin around 1200, spelled the name of Ragnar Lothbrok.

A Solana watcher and copy trader that follows traders as **entities**, not addresses. An entity has a permanent id (`E#12`). Wallets attach to it and detach from it as evidence comes in, so a trader who rotates wallets keeps one history, one vote in a consensus and one copy setting. This is the Kizzy idea (follow the user id, not the username) applied to wallets.

It is one Rust process with a Postgres database and a Telegram bot in front.

## What it does

**Watches.** One WebSocket to your RPC, one `logsSubscribe` per watched address. Every transaction of a watched wallet is fetched, read as a trade or as transfers, stored, and (for linked wallets) turned into a card. A backfill pass from a stored cursor catches whatever the socket missed. With `SOLANA_FALLBACK_RPC_URL` set (Helius, say), a second provider stands in while the main one is down: failing calls move to it for a minute at a time, and the stream moves to it after three failures in a row and tries the main one again every 15 minutes.

**Works out whose wallet it is.** This is the trail engine and the clusters. Each finding is a row of evidence with points; a wallet's score is the sum, capped per family.

| Signal | Family | Points |
| --- | --- | --- |
| Paid into the same exchange deposit address as a linked wallet | proof | links outright |
| Received tokens a linked wallet bought, and sold them | funding | 60 |
| Its first funds (SOL, USDC or USDT) came from a linked wallet | funding | 45 |
| It gave a linked wallet its first funds (a parent in sight) | funding | 45 |
| Money went both ways between it and the trader's wallets, over their whole history | funding | 40 |
| Exchange withdrawal matching an entity's deposit: one tight fit / one loose fit or a few / many | funding | 40 / 20 / 5 |
| Proceeds go to the same plain wallet | funding | 35 |
| Bought a thinly bought token within 3 slots of the entity / within 60 s | co-buy | 12 / 6 each, cap 36 |
| Builds transactions the same way (app, compute price and limit, tip) | fingerprint | up to 15 |
| Funded from the same exchange in the same amount band | habit | 10 |
| An old wallet went quiet as this one started | timing | 8 |
| Its own deposit address at an exchange where the entity has another | negative | −10 |
| The reviewer's verdict | review | +15, 0 or −25 |

A wallet is **seen** below 40, a **candidate** from 40 (watched, alert only, with Confirm / Not them buttons), and **linked** from 70 *with at least one funding signal*, or by proof, or by an admin. Behaviour alone tops out at 69: it can never link a wallet. An admin's "not them" holds against everything except an admin.

Funding evidence is only ever written for people. Before a wallet that is not yet linked gets any, the **service gate** looks at it: a full page of 1,000 signatures is busy, however long it took to fill, and busy with more than 20 transfer counterparties in 25 transactions is a service (an exchange hot wallet, say). A service is learned as a hub and never proposed; a trading bot is busy but narrow, so it stays a person. Answers are kept for a week. Transfers under 0.001 SOL or $0.01 are dust, what address poisoners send: never a counterparty, and never proof at a tripwire.

The jobs behind those signals:

- **Trace back**: who first funded a wallet, followed upward to an exchange, a service, a known entity or the hop limit.
- **Exit watch**: where a watched wallet's money goes (0.05 SOL or $1 and up, `EXIT_MIN_SOL` and `EXIT_MIN_USD`). A smaller send is a possible test send: one listing of the destination's history says whether it was the first money that address ever got, and only then is it followed. A fresh wallet first funded in SOL or dollars by the entity is a successor once it has moved money. An address that received money and never moved it concludes nothing: many exchanges sweep a deposit address only when a trade or a withdrawal needs the funds, so it may be a deposit address or an unused wallet. It is put on the **dormant watch**, a 10-signature listing after an hour, six hours, then 1, 2, 4, 7, 14 and 30 days, and its first movement decides: swept to an exchange, a deposit address; spent or traded, a wallet. A payment found in an old history that has already sat for longer than the whole watch lasts (about two months) is not put on it. A destination that is swept to a labelled exchange hot wallet and has few senders is a personal **deposit address**: everyone who paid into it is linked by proof, and the address becomes a **tripwire**. From then on the stream watches it, and any new wallet that pays in is linked and announced. That is the new-wallet alert. One swept to an unlabelled service is held as a lead until an admin names the service (below).
- **Grandfunder walk** (`/trail`): your Levr method. Inside a time range, total the inflow and outflow of every counterparty and follow the ones carrying the largest share of each wallet's own volume, SOL and dollars (USDC and USDT) measured apart, hop by hop, to an exchange. A wallet that only ever moved a few dollars of USDC is followed like a whale; the share needed rises with each hop so the walk narrows. `/trail ADDRESS days min` with a minimum keeps a fixed SOL floor. Deposit addresses the target paid into itself become tripwires. Ones further along the trail are leads: their senders get evidence, not a link. A wallet one hop out whose very first funds came from the target, and that has moved money since, is proposed as a candidate: a successor, or the trader's other wallet. One that has done nothing since goes on the dormant watch.
- **Scan on track**: a minute after a wallet is tracked, a shorter walk (30 days, 2 hops, 40 wallets, 400 calls; `SCAN_*`) runs, and the card the paste got is redrawn with what it found: where it cashes out, its deposit addresses and who else pays into them, and a short list of what the scan turned up (wallets linked, possible wallets, exchanges to name). Alerts about that trader for the person who pasted it are held while the scan runs and listed there instead of sent one by one; other followers get them as they happen.
- **Whole history** (`src/trail/history.rs`): the scan sees a month. A trader's other wallets are often older: funded a year ago, paid back and forth since. So after the scan, a tracked wallet's history is read in full, a hundred transactions a run (`LEDGER_MAX_TXS`, 2,000 a wallet; past that it reads the newest and says so), and every address it sent plain SOL or dollars to, or got them from, is kept in a ledger with the totals each way. Swaps and program calls are not counted, and neither is dust. When the reading ends: the addresses it paid get the same closer look the exit watch gives (a deposit address at a named exchange, a wallet first funded by this trader, or neither), the most-paid first, up to `LEDGER_INSPECTS`; the wallets that paid it are traced back; and money both ways between an address and the trader's wallets is `two_way` evidence, measured over every wallet of the trader read so far, so a wallet funded by one of them that pays another counts. First funds plus money both ways is 85: linked. A wallet linked this way is read the same way, so the family grows a generation at a time, up to `LEDGER_WALLETS` (12) wallets a trader. Addresses paid once that passed the money straight on to one place are one-time payment addresses: three passing to the same unlabelled place mark it as a service that hands out an address per payment, and they are summed up under it, never taken for wallets or deposit addresses. The same goes for addresses at one unnamed service that the trader paid a single time each, when other wallets pay them too (other people's addresses there, or a shop's): its own address at an exchange is paid again and again, so three paid once each are set aside under the service, the lead evidence their other payers got is taken back, and nobody is asked to name the service on their account. One it goes on to pay again is looked at afresh. What the reading finds lands on the card the paste got ("✅ History read. Found: …"), and **🧾 Money** on the trader's page sorts everyone it dealt with: its own wallets, exchanges, both ways, paid out only, paid in only, services, one-time addresses. The page is one message, so it shows the top of each list, the first lists first, and a button under it opens each list whole: ten counterparties a page, the most money first, each with when it last moved money and a button that opens the wallet or the deposit address; « Money there comes back to the same page of the same list. **🔄 Update** reads what is new since.
- **Every payer of a deposit address**: the sample that finds a deposit address holds only its latest payments. Once one qualifies, its whole payer history is read (up to 300 transactions) and every payer gets its proof; an address that turns out to have a crowd of payers over its history is not one person's after all, and the proof it gave is taken back.
- **Exchanges known from the start**: 112 hot and withdrawal wallets of 24 exchanges (Binance, Bybit, OKX, Gate, Bitget, MEXC, KuCoin, Coinbase, Kraken and more) are built in, from Dune's public Spellbook list (`src/chain/solana/exchanges.rs`). A deposit address that sweeps to one of them is named without anyone being asked. An admin's label wins over the built-in list, and the built-in list wins over anything the bot learned by itself. When the bot starts, deposit addresses it was holding for a service that the list or a label has a name for by now take that name, as if an admin had given it: they become tripwires, their payers are proven, and the question is dropped.
- **Unnamed services**: a deposit address that sweeps to a busy, broad address with no label is held as pending, its senders get `shared_sink` evidence, and admins are asked once, "Which exchange is this deposit address at?", with a button per exchange, **Other…** to type a name, and **Not an exchange**. Picking one labels the hot wallet behind it (the exchange's, never anyone's wallet) and turns every held deposit address an entity paid into itself, the trader's own, into a tripwire, linking its senders by proof. `/label ADDRESS cex_hot NAME` does the same by hand, and refuses a known deposit address, which must never be labelled as the exchange. Proof waits for a name because a payment processor or a casino also collects from many small addresses.
- **CEX hop match**: an entity's deposit to an exchange, paired with a withdrawal of about the same amount (less the fee) to a fresh wallet inside the window.
- **Co-buy scan**: the transactions around each entity buy, read for other wallets buying the same token in the same moment. A crowd in the window says nothing; a wallet that buys beside three different entities is a sniper and is ignored.

**Counts consensus by entity.** Five burners of one trader are one vote. Entities that buy together most of the time form a bloc and count once. A buy made in a crowd does not count. Each user sets how many entities, inside what window, among the ones they follow.

**Maps a token's holders** (`/map`): the largest holders, with pools set aside, grouped by shared funder, direct transfers and shared entity.

**Copies, on paper first.** Every entity buy is copied by the bot itself on paper (a "shadow" copy) at the price it could have got when it saw the buy. An entity becomes **copyable** only when those shadow copies pass: 10 or more closed, a positive result, a median hold of 90 seconds or more, under 20% of sells being tokens it never bought, and no bait flag. Followers on `auto` copy a copyable entity's buys with their own size, caps and exit rules; its sells are mirrored by the same fraction. A wallet tied to an entity that sells minutes after the entity bought flags the entity as **bait** and stops auto-copy.

**Copy settings per entity**, laid over your `/settings`: set up with **➕ Follow a trader** under 📈 Copy trading, changed on the task page or with `/copy ID` (also ⚙️ Copy settings on the entity screen and on every skip card):

- **Size:** a fixed amount; a share of the leader's buy (`/copy 3 pct 10`; a leader paying in USDC is converted at the SOL price); or portfolio-weighted (`/copy 3 weight 1`): the leader's buy as a share of its SOL, USDC and USDT across the entity's linked wallets, applied to your trading wallet, or to a paper bankroll (`/set bankroll 2`) on paper. Percent and weighted copies stop at 1 SOL unless you set `max`.
- **What to copy:** buys only; buys and sells (the leader's sells mirrored by fraction, the default); hold when down (a sell that would close your copy at a loss is held, and you are told); or break-even (the held share is sold once it fetches its cost plus 1%). Stop loss and max hold still apply.
- **Minimum market cap** (`/copy 3 mincap 100k`), at the leader's price, in dollars.

Prices come from the swap venue's own quotes, held for a minute. A buy that is not copied is reported on a skip card, like Dawn's: the reason, the token, its entry market cap and what the leader bought, once an hour per reason. Filters you set yourself (minimum leader buy, minimum market cap) skip quietly.

**Trades live only when told twice.** Real orders need `EXECUTION_LIVE_MODE=true` *and* `EXECUTION_LIVE_ACK=I_UNDERSTAND_THIS_MOVES_REAL_FUNDS` on the server, and `/live on` plus a trading wallet for the user. Until then everything is paper. A live order is a Jupiter Swap V2 `/order` transaction that the bot vets (one signer, ours; allowlisted programs; no approvals or authority changes; SOL out bounded by the order), signs and hands back through `/execute`.

**Asks a model only about the grey band.** A candidate scoring 50 to 69 is sent, as a case file of addresses, numbers and fixed categories, to a reviewer (Claude over the Messages API). Its verdict is one more row of evidence. It cannot link a wallet with no funding signal, a link it carried sends cards only, and every review is stored and graded against proof later. With no key set, the bot runs on its heuristics alone.

**Answers questions** (the brain). With `UL_BASE_URL` and `UL_API_KEY` (or `BRAIN_URL` and `BRAIN_API_KEY`) set, anything you send that is not a command or an address is a question for a chat model (`BRAIN_MODEL`, any OpenAI-format provider with tool calls). It investigates with the bot's own tools (`wallet`, `entity`, `money` for a trader's whole history of plain sends sorted into what each address is, `service_check`, `funder`, `flows`, `deposit_test` with every payer's amount and age, `behaviour` for how a wallet trades, `scan`, `remember`, and `propose` for admins), and the answer arrives as its own message while the bot stays responsive. A reply may be `BRAIN_MAX_TOKENS` long (4,000): a reasoning model spends that on its reasoning before the answer, so a reply cut at the limit is asked for once more with twice the room, and one still cut says so. Answers are lists, not paragraphs: the finding in a line, then the addresses with their amounts and ages, each address a button that opens it. 🧠 Ask on a trader's page asks about that trader. Each user's last 12 messages and up to 20 notes are kept in the database; a conversation idle for 10 minutes is cleared from RAM. A question may take 8 model calls and 300 RPC credits; 50 questions per user and 500 model calls a day in all. The model cannot link a wallet: `propose` adds one review row (+15) and the scoring rules decide. When the brain is set it is also the grey-band reviewer.

**Grades itself.** Each candidate's score is stored when it is first proposed. When proof or an admin settles it, `/weights` shows how often each score band and each signal was right, and proposes measured points. An admin applies them.

## Run it

You need a Telegram bot token (from @BotFather), your Telegram user id, and a Solana RPC endpoint that also serves WebSocket.

```sh
cp .env.example .env      # fill in the three required values
cargo run --release
```

Without `DATABASE_URL` everything is kept in memory and lost on restart: fine for a first look, not for anything you want to keep. With it, the bot creates its own schema (`regnerus`) and applies `migrations/` at startup. On Supabase use the direct or session-pooler connection string (port 5432); the transaction pooler (6543) is refused at startup, because the bot picks its schema once per connection.

On Railway: push the repository and set the variables from `.env.example`. `railway.json` builds the `Dockerfile` and restarts the service whenever it exits. Run one instance: Telegram allows a single long-poll reader per bot token, and the executor lease refuses a second sender.

### First things to do

1. **Label the exchanges your targets use.** The deposit test, the tripwires and the hop match all hinge on knowing which addresses are exchange hot wallets, and none are built in: I could not verify a list from here, and a wrong one would merge strangers. The bot asks when it meets one ("Is this an exchange?"); add them with `/label ADDRESS cex_hot Binance` after checking each on an explorer, or keep them in `labels.json` (`[{"address": "...", "class": "cex_hot", "name": "Binance"}]`). Hot wallets of one exchange share its first word: `Binance 2` and `Binance 3` are both Binance. The eight Jito tip accounts are built in, and so are FOMO's relayer (it signs and pays for every FOMO trade) and its fee owner, captured from real trades: FOMO trades are read as the trader's own, marked `app: fomo`, and neither address is ever anyone's wallet.
2. **Check the trade reader on trades you understand**: `cargo run --release -- classify SIGNATURE WALLET`. The test fixtures were carried over from Yeks and are hand-written, not captured from mainnet. `capture SIGNATURE NAME` saves a real transaction as a fixture.
3. **Track a few wallets and leave it a day.** `/health` and `/budget` then show the delay from block to card and the credits spent, and `/paper` starts to fill.

## Commands

| Command | What it does |
| --- | --- |
| `/start` | Home: mode, what forensics and copying hold, and two doors. **🔎 Forensics**: traders, wallets to check, exchanges waiting for a name, track, look up, trail, holder map, find, and Ask (the brain). **📈 Copy trading**: your tasks, **➕ Follow a trader** (five steps and a review, after Dawn: trader, kind of size, amount, what to copy, minimum market cap), positions, results, defaults. Each task has its own page: status, size, results, Pause or Resume, Settings, Target wallets, Activity, Delete. Wallets, Status and Pause sit under the doors; Admin for admins. Screens open in place with « Back to where they came from; long lists page ten at a time with Find. `/help` lists every command |
| a bare address, or `/track ADDRESS label` | Start a case: the wallet becomes a trader (E#1), its funder is looked up, its trail scanned, and its page shows the result. Several addresses in one message are an audit: one card for all of them |
| `/entities`, `/entity ID`, `/wallet ADDRESS` | The traders; one trader's page (funder, cash-outs by exchange, wallets to check); one wallet's card (where it stands and why, age, behaviour) |
| `/candidates` | Wallets to check, strongest first |
| `/trail ADDRESS [days] [min SOL]` | Grandfunder walk |
| `/map MINT` | Holder map of a token |
| `/follow ID off`, `cards` or `auto [SOL]` | Cards only, or copy its buys, optionally at a size of its own |
| `/copy ID`, `/copy ID KEY VALUE` | One entity's copy settings: `size`, `pct`, `weight`, `max`, `mode` (buys, mirror, hold, breakeven), `mincap`, `reset` |
| `/settings`, `/set KEY VALUE`, `/live on` or `off` | Size, take profit, stop loss, max hold, caps, slippage, consensus; paper or live. Each setting is a button showing its value: tap it and send any value `/set` takes |
| `/positions`, `/close ID`, `/pnl`, `/paper` | Open copies, closing one, results, and paper results by entity |
| `/wallets`, `/newwallet`, `/usewallet NAME` | Your trading wallets (also 👛 Wallets on the home screen) |
| `/weights` | The calibration table |
| `/rename`, `/retire`, `/revive`, `/pause`, `/resume`, `/health`, `/budget` | Housekeeping |
| Admin: `/link`, `/unlink`, `/confirm`, `/merge FROM INTO`, `/split ADDRESS`, `/review ADDRESS` | Corrections to who is who |
| Admin: `/label`, `/unlabel`, `/labels`, `/copyable ID on`, `off` or `auto`, `/weights apply` | Labels, the copyable flag, measured points |
| Admin: `/unwatch ADDRESS`, `/unwatch ADDRESS remove`, `/watch ADDRESS` | A watched deposit address (👁): **stop watching** takes it off the stream, so new payers are no longer linked, and keeps everything it proved. **Remove** takes it off the trader for good: it leaves the trader's pages, the links it proved are taken back and each wallet is judged again without them, and nothing picks the address up again. `/watch` switches either back on and reads who paid in meanwhile. The same three are buttons on the deposit address's page (Remove asks first and says how many wallets it would unlink). `/unwatch` on an address that was funded and never used drops it from the dormant watch |
| Admin: `/remove ID` | **Removes a trader for good**, after a card that lists what goes: its wallets (linked and possible), deposit addresses, followers and their copy settings for it, trades, signals, proofs, its money history and every note and cache kept about it. Paper copies still open are closed at the price now; copies already closed stay in their owners' history; while a live copy is open the trader stays, since nothing would follow its sells. Its wallets are unknown to the bot afterwards, so pasting one starts the case again from nothing. `/retire ID` is the mild form: it only stops the watch and keeps the case. Also 🗑 Remove on the trader's page |
| Admin: `/kill`, `/unkill`, `/code uses`, `/users` | Stop all new copies; access |

### Screens and delivery

A case is worked by tapping, one screen in place of the last, each with « Back to where it came from: trader page → a deposit address (from its cash-outs, grouped by exchange) → its payers, by value or newest first → one wallet → its behaviour or history. Plain words throughout (trader, possible wallet, watched deposit address); the points behind a link are on the wallet's card. `docs/superpowers/specs/2026-12-02-forensics-ux-design.md` has every screen.

These follow the mntin bot. Each is a setting in `.env.example`.

- **Notifications are paced per chat** (`TELEGRAM_CHAT_INTERVAL`, default 1.05 s): each chat has its own queue, and producers never wait on Telegram. Alerts that ask for a decision (a possible wallet, an exchange to name, a trail's result) always go as a message of their own. Other cards that queue up behind one another go out as one message, every card keeping its own buttons; a merge stops before Telegram's length or button limits, so nothing is cut. A signal card that grows while queued goes out once, already updated; one that went out merged with other news is updated by a new card. Past `TELEGRAM_MAX_QUEUED` (400) cards waiting for one chat, the oldest is dropped. `0` turns the queue off and sends every card at once. Command replies and button screens are never queued.
- **Home is a picture** (`CARDS`, default on): the result in your mode and three counts, drawn in-process with the DejaVu fonts in `assets/fonts`; the details are in the caption. If a picture cannot be drawn or sent, the text home is shown.
- **A question asked by a button expires** after `PROMPT_TTL_SECONDS` (300; 0 never): its screen comes back marked as timed out, and a later message is read as an ordinary one.
- **Short notices remove themselves** (usage lines, "Closing #3", "Walking the trail…", errors): at your next button or message, or after `EPHEMERAL_TTL_SECONDS` (120; 0 leaves them until then).

Entities and evidence are one shared graph for everyone in the bot. Follows, sizes, modes and trading wallets belong to each user. Private chats only; admins come from `ADMIN_IDS`, everyone else needs an invite code.

## Keys

A trading wallet's key is held by a secrets provider and named by a reference. The database stores the reference and the address, never the key.

Each user keeps up to 10 wallets under 👛 Wallets, one of them active; live copies trade from the active one. The buttons:

- **Create** makes a key and stores it in Doppler. **Import** takes a pasted private key: the message is deleted from the chat at once and the key goes to Doppler. A key pasted when nothing asked for one is deleted too, and not used.
- **Deposit** shows the active wallet's address and balance. **Withdraw** sends SOL from it: address, amount (or Max), then a confirmation; one signed System transfer.
- **Switch** and **Rename**. Switching is refused while live positions are open, so their sells come from the wallet holding the tokens.
- **Export key** sends the key in a hidden spoiler that deletes itself after 60 seconds.
- **Remove** asks you to type `delete`, then deletes the key from Doppler, even with money still in an imported wallet (after a warning). A wallet the bot created and whose key was never exported cannot be removed while it holds SOL. A wallet added with `/usewallet` is only forgotten; your own secret stays.

Providers:

- `SECRETS_PROVIDER=doppler` (recommended): Create, Import and Remove need `DOPPLER_WRITE_TOKEN`; `/usewallet NAME` adds a secret you stored yourself.
- `SECRETS_PROVIDER=env`: `/usewallet NAME` reads the environment variable `NAME`. Create and Import are refused, because a key kept only in the process would be lost with its funds at the next restart.

Fund a trading wallet only with what you are willing to trade. `SOL_RESERVE` stays in it on buys for fees.

## How it is laid out

```
src/
  main.rs, runtime.rs    startup, the long-running tasks, shutdown
  app.rs                 the shared state
  pipeline.rs            signature -> transaction -> trade/transfers -> store -> card; backfill
  chain/solana/          tx (trade, transfer and fingerprint reader), rpc, query, stream, labels, exchanges (the built-in exchange wallets)
  identity/              score (the arithmetic), behaviour, and the resolver that attaches wallets
  trail/                 the job queue, sampling, back (trace back, hop match), exit, walk, service (the gate), unnamed (held deposit addresses), payers (who paid each deposit address, wallet ages, behaviour), history (a wallet's whole history: the ledger, one-time addresses, money both ways)
  cluster/               cobuy, bubble
  consensus.rs           blocs and entity votes
  trade/                 gate (pure decisions), engine, sign, venue (Jupiter), keys
  review/                reviewer (trait and client), casefile, calibration
  brain/                 the chat model client, the agent loop and memory, the tools
  bot/                   telegram, cards, commands, more; case (the forensics screens) and investigate (their data and buttons)
  store/                 the Store trait, Postgres, and the in-memory store
  obs/                   the RPC budget (three lanes) and health
migrations/              SQL, applied in order under an advisory lock
tests/                   243 tests, a preview that prints every forensics screen, and a lab that runs the forensics on a real wallet
```

The chain, the store, Telegram, the swap venue, the key provider and the reviewer each sit behind a trait, so everything above them is tested whole against fakes.

## Tests

```sh
cargo test
TEST_DATABASE_URL=postgres://... cargo test     # also runs the store suite against Postgres
cargo clippy --all-targets -- -D warnings
cargo test --test preview -- --ignored --nocapture   # every forensics screen of a sample case, as text
LAB_WALLET=ADDRESS cargo test --test lab -- --ignored --nocapture   # the forensics on a real wallet: needs the network and SOLANA_RPC_URL
```

The lab pastes a real wallet as an admin would, runs the job queue against the real chain (answers cached on disk, nothing sent to Telegram, an in-memory store), prints every card and screen, and with `LAB_EXPECT=a,b,c` and `LAB_DEPOSITS=a,b` says which of the wallets and deposit addresses you traced by hand it found. `LAB_ASK=` asks the brain at the end.

`classify`, `pipeline`, `bot`, `stream`, `budget`, `store` cover the watcher. `case` covers the forensics screens: payers by value and age, behaviour, deciding from a wallet's card, the exchange queue. `identity` covers the scoring rules, states, notices, merge and split. `trail` runs trace back, exit watch, the deposit test, tripwires, unwatching and removing one, hop matching and the walk against a scripted chain. `history` covers the whole-history reading: a wallet funded months ago that pays back, a wallet found a generation on, one-time payment addresses, every payer of a deposit address, the built-in exchanges, the Money page and its lists, and a trader's possible wallets a page at a time. `cluster` covers co-buys, snipers, crowds, blocs, consensus and the holder map. `trader` covers transaction bytes (parse, vet, sign, verified with ed25519), the gate, the screen, and the copy path on paper and live against a fake venue. `review` covers the reviewer and calibration. `live` runs the real HTTP and WebSocket clients (RPC, stream, Jupiter, the Messages API, Doppler) against local servers.

## What has not been checked, and known limits

- **Nothing here has touched mainnet, Telegram, Jupiter, the Messages API or Doppler.** The workspace it was built in can reach none of them. Every client is tested against a local server that answers as the documentation says the real one does. The first real run is yours: watch the log, then `/health`.
- **Live trading is untested with real funds.** Do the paper week first, then start with a size you can lose. Read `src/trade/sign.rs` and `src/trade/engine.rs` before turning it on: that is the whole money path.
- **The hop match counts fits among wallets the bot has traced**, not among all of an exchange's withdrawals: reading every withdrawal of a large exchange for six hours costs more credits than a standard RPC plan has. So a "single fit" is single among known wallets. A tight fit also needs a non-round amount inside an hour.
- **The whole-history reading counts plain sends only.** Money that moved between two wallets of one owner through a swap, a bridge or a program is not in the ledger. A history longer than `LEDGER_MAX_TXS` is read from the newest, so what a very busy wallet did years ago is out of reach unless the limit is raised; each transaction read is one RPC call from the forensics share of the daily budget.
- **First funds from the trader plus money back links a wallet.** A friend the trader set up with their first SOL, who later repaid, looks the same on chain. `/unlink` (or **Not them** on the wallet's card) corrects it, and an admin's "not them" holds.
- **A wallet funded by the trader that never paid anything back is a possible wallet at most**, never linked on that alone: paying a friend looks the same. It needs a second funding signal (money back, a shared deposit address, a token hand-off).
- **A wallet with more than 3,000 transactions has no first funder** as far as the bot is concerned: paging further back costs too much. Trace back works on fresh wallets, which is where it matters.
- **"Thinly bought" is measured in transactions** mentioning the token in the minute around the buy, not in distinct buyers, so that a crowd is recognised from one listing without reading it.
- **The co-buy scan finds trades that name the token's mint.** pump.fun and PumpSwap trades do. Some pools (Raydium's older AMM, for one) name only token accounts, and co-buyers there are missed.
- **Incoming token transfers can be missed live**: `logsSubscribe` fires for transactions that mention the wallet's own address, and a token sent to its token account by someone else does not always.
- **Calibration measures each signal on its own**, as log-odds of being right. It is not a joint fit.
- **Position sizes are in SOL**, and a trade is one token against SOL, wSOL, USDC or USDT.
- **Not built**: Helius identity and funded-by lookups, the Bubblemaps cross-check, a drawn holder map, the `/build` landing path, the EVM adapter, and a FOMO or pump.fun handle lens (neither has an official API; see the design doc, section 9.1). The design doc lists them as optional or later.
