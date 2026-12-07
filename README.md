# Cama Balanced Shuffle Discord Bot

A Discord bot for balanced team shuffling in Dota 2 inhouse games for the Camaraderous league.

## Features

- **Discord Bot Integration**: Full Discord bot with slash commands
- **Balanced Team Matching**: Minimizes team value difference using Glicko-2 ratings with role-based optimization
- **Captain's Draft Mode**: Coinflip-based captain selection, side/pick choice, and snake draft
- **Dual Rating Systems**: Glicko-2 (primary) and OpenSkill Plackett-Luce (fantasy-weighted)
- **Lobby System**: React-based lobby system for matchmaking
- **Win/Loss Tracking**: Tracks match results for statistics and rating updates
- **Role Distribution**: Role-based balancing with off-role penalties
- **Match Recording**: Record match results with Radiant/Dire team support and voting system
- **Betting System**: Jopacoin wagering on match outcomes with leverage (2x-10x), house/pool modes
- **Prediction Markets**: Create yes/no predictions with community resolution voting
- **Economy Features**: Loans, bankruptcy, Jopacoin Reserve, disbursement voting, tipping, Wheel of Fortune
- **Tax Man**: Guild monetary policy — audits, fines, economy events, central ledger, and a vanity tax on profits of members without a server nickname
- **Dig Minigame**: Tunnel-digging game with gear, artifacts, weather, insurance, sabotage, prestige, and miner builds
- **Pets**: Adopt and raise a cama (camel-llama hybrid) — feeding, trinkets, brawls, a memorial graveyard, and a sacrificial altar
- **Daily Mafia**: Social-deduction subgame with secret roles, night actions, and day-phase lynch votes
- **Duels**: Challenges of honor between players
- **Mana**: Daily mana land assignments that feed color-exclusive shop items
- **Match Enrichment**: Automatic stats from OpenDota (K/D/A, heroes, GPM, fantasy points)
- **Dota 2 Reference**: Hero and ability lookup with autocomplete
- **Trivia**: Dota 2 trivia with escalating difficulty streaks, plus a daily player-stats trivia set
- **Cama Wrapped**: Personal year-in-review stats
- **Stats Visualization**: Image generation for match tables, radar graphs, and charts
- **AI Features** (optional): Narrative/flavor text and natural language queries via the configured Groq or Cerebras LLM
- **SQLite Database**: Lightweight database with automatic migrations

## How It Works

The bot uses a **Glicko-2 rating system** for team balancing. Players are matched to create fair teams that minimize skill difference while optimizing role assignments.

- Teams are balanced using Glicko-2 ratings (or MMR as fallback)
- OpenSkill Plackett-Luce provides an alternative rating weighted by fantasy performance
- Role-based optimization ensures players are matched to their preferred positions
- Off-role penalties encourage proper role distribution
- Win/loss records update player ratings after each match
- Captain's Draft mode allows player-selected teams with coinflip mechanics

## Installation

**Prerequisites:** Rust 1.94 (via [rustup](https://rustup.rs/)).

1. **Clone the repository or navigate to the project directory**

2. **Build the runtime:**
   ```bash
   cargo build --locked --manifest-path rust/Cargo.toml -p cama-runtime
   ```

3. **Configure Discord:**
   - In the [Developer Portal](https://discord.com/developers/applications), create the bot and enable the Message Content, Server Members, and Presence intents. Server Members supplies nickname updates; Manage Nicknames is not required.
   - Under OAuth2 > URL Generator, select the `bot` and `applications.commands` scopes, then grant: View Channels, Send Messages, Manage Messages, Create Public Threads, Send Messages in Threads, Pin Messages, Manage Threads, Embed Links, Read Message History, Use External Emojis, Use External Stickers, and Add Reactions.
   - Open the generated URL to invite the bot.

4. **Set up environment variables:**
   - Create a file named `.env` in the project root
   - Add your Discord bot token and admin allowlist (comma-separated Discord user IDs):
     ```
     DISCORD_BOT_TOKEN=your_bot_token_here
     ADMIN_USER_IDS=123456789012345678,234567890123456789
     ```
     If `ADMIN_USER_IDS` is empty, no one is treated as an allowlisted admin.
   - Optional variables you can include:
     ```
     DB_PATH=/path/to/cama_shuffle.db   # overrides the default sqlite file
     OPENDOTA_API_KEY=your_opendota_key  # optional paid OpenDota premium key
     STEAM_IMAGE_CACHE_ROOT=/path/to/cache # persists downloaded Steam CDN images
     DIG_CHANNEL_ID=123456789012345678   # gates /dig commands and routes output to this channel
     LOBBY_CHANNEL_ID=123456789012345678 # regular lobby embeds post here instead of the command channel
     LOWSKILL_LOBBY_CHANNEL_ID=234567890123456789 # optional Whine & Cheese channel; defaults to LOBBY_CHANNEL_ID
     PET_CHANNEL_ID=123456789012345678   # REQUIRED for pets: without it the /pet cog is not loaded
     ```
     `DB_PATH` defaults to `cama_shuffle.db`; the API and channel settings are optional.

   **Dig channel setup:** when `DIG_CHANNEL_ID` is set, all `/dig *` invocations
   must happen in that channel (or a thread under it) and public dig output
   posts there. To also hide the slash commands from other channels, restrict
   the bot's integration in Discord: Server Settings → Integrations → Cama MM →
   Channels.

   **Pet channel setup:** the entire pets feature is gated on `PET_CHANNEL_ID`.
   Until it is set, the `/pet` cog is not loaded, no pet service is created, and
   the match/profile pet hooks no-op. When set, hatch announcements, obituaries,
   and weekly refund summaries post to that channel.

## Running the Bot

```bash
cargo run --locked --manifest-path rust/Cargo.toml -p cama-runtime -- serve
```

The bot will connect to Discord and sync slash commands automatically.
`DB_PATH` defaults to `cama_shuffle.db`. See [`rust/README.md`](rust/README.md)
for deployment, health, and operational commands.

## Implementation

The production implementation lives in [`rust/`](rust/README.md): `cama-rust`
is the sole Discord gateway, SQLite migration authority, worker host, and
database writer. Deployment is Rust-only and fails closed --
`scripts/deploy-runtime` rejects any `BOT_RUNTIME` other than `rust` -- and CI
runs the Rust gates only.

Historical implementations can be recovered from Git history when a legacy
contract needs to be investigated; the current repository is Rust-only.

## Discord Commands

The bot registers **45 top-level commands/groups totaling 190 command paths**. The
core flows (lobby/shuffle, draft, match recording, betting) are documented in
full below; everything else gets a summary — run `/help` in Discord for the
complete list, and Discord's slash-command autocomplete shows per-option details.

### Lobby & Shuffle

There are two lobbies — 🍽️ All You Can Feed (open to all ratings) and 🧀 Whine & Cheese
(Glicko below 1500) — and you can queue in **both at once** if you're eligible. Whichever one
shuffles or drafts first takes you; you're removed from the other automatically, and the
players it benched keep their place in it.

Because of that, any command that would otherwise read "the lobby you're in" takes a `lobby`
option. It's inferred when you're only in one and required when you're in both.

#### `/lobby`
Create or view a matchmaking lobby. Use buttons in the thread to join/leave. Requires 10+ players to shuffle.

**Options:**
- `lobby` (optional): Which lobby to create or view (defaults to All You Can Feed)

#### `/join`
Join a matchmaking lobby from any channel.

**Options:**
- `lobby` (optional): Which lobby to join (defaults to All You Can Feed)

#### `/leave`
Leave every matchmaking lobby you're queued in. A lobby whose shuffle or draft has already
started keeps you until it finishes.

#### `/readycheck`
Players have seven minutes to confirm. Halfway through, the bot pings the players still
unconfirmed in the lobby thread with a link to the ready check. At the deadline, it removes
unconfirmed players. Refreshing an active check restarts the timer.

**Options:**
- `lobby` (optional): Which lobby to check (defaults to the lobby you're in)

#### `/kick`
Kick a player from the lobbies they're in, once. This does not prevent them from rejoining.

**Options:**
- `player`: The Discord user to kick from the lobby
- `reason` (optional): Private reason shown to the player and retained in admin history

**Permissions:** Admin — reaches both lobbies. A lobby creator reaches only the lobby they
created, while they are still in it.

#### `/resetlobby`
Reset a lobby (clears all players).

**Options:**
- `lobby` (optional): Which lobby to reset (defaults to the lobby you're in)

**Permissions:** Admin or lobby creator only

#### `/shuffle`
Create balanced teams from the lobby (requires at least 10 players). Uses pool betting mode with auto-blind liquidity.

**Options:**
- `rating_system` (optional): "Glicko-2" (default), "OpenSkill" (experimental), or "Jopacoin Balance"
- `lobby` (optional): Which lobby to shuffle (defaults to the lobby you're in)

### Captain's Draft — `/draft`

#### `/draft start`
Start an Immortal Draft with captain-based player selection: coinflip, side/pick choice, and snake draft.

**Options:**
- `captain1` (optional): Specify first captain
- `captain2` (optional): Specify second captain
- `lobby` (optional): Which lobby to draft from (defaults to the lobby you're in)

Locking the draft pool counts as the lobby popping: those players are removed from the other
lobby when the draft starts, not when it finishes.

#### `/draft restart`
Restart the current Immortal Draft, preserving the lobby. Captains or admins only.

### Match Recording

#### `/record`
Record a match result or abort the match.

Lobby and draft slots require a Discord account. If an older pending match contains a retired test player, select **Abort Match** to free its players.

**Options:**
- `result`: Choose "Radiant Won", "Dire Won", or "Abort Match"
- `dotabuff_match_id` (optional): Valve/Dotabuff match ID; statistics are fetched through OpenDota

### Betting

#### `/bet`
Place a jopacoin bet on a match.

**Options:**
- `team`: Choose "Radiant" or "Dire"
- `amount`: Amount of jopacoin to wager
- `leverage` (optional): Multiplier (2x, 3x, 5x, or 10x) — can cause debt!
- `match` (optional): Match to bet on; auto-selects if you're a participant or only one match exists

#### `/mybets`
Show your active bets.

#### `/bets`
Show all bets in the current pool (optional `match` filter).

#### `/gamba`
Spin the Wheel of Fortune for random jopacoin outcomes. The daily spin resets
at 4:00 AM in fixed UTC-8 (12:00 UTC), without daylight-saving shifts.

### Economy — `/economy`

- `/economy tip` — Give jopacoin to another player (1% fee goes to the Jopacoin Reserve)
- `/economy invest` — Configure free shuffle-time long/short wagers (`set`, `remove`, `list`), capped at 10% per target and 50% total; activates at 50+ jopacoin
- `/economy paydebt` — Help another player pay off their debt
- `/economy bankruptcy` — Declare bankruptcy to clear debt (1-week cooldown; win-reward penalty for your next 3 wins)
- `/economy loan` — Borrow up to 100 jopacoin with a 20% fee, auto-repaid after your next match
- `/economy reserve` — View the Jopacoin Reserve, the server operations budget
- `/economy disburse` — Propose or manage Reserve allocation voting (`propose`, `status`, `reset`, `votes`, `execute`). Use `propose` again in the ballot channel to repost with all votes intact. Tax Men can repost in another channel. `status` privately links to the latest ballot.

### Shop — `/shop`

- `/shop buy` — Spend jopacoin on special items (some take a `target` player)
- `/shop pingedash` / `/shop pingedkevin` — Paid pings of the configured targets, each on an independent 24-hour cooldown
- `/shop avoids` — View your active soft avoids
- `/shop deals` — View your active package deals
- `/shop cancel-deal target:@player` — Cancel a package deal after both the target and deal have been inactive for 30 days (no refund)
- `/shop mana` — Spend mana on color-exclusive items

### Predictions — `/predict`

- `/predict create` — Create a prediction market (admin)
- `/predict list` / `/predict view` / `/predict mine` — Browse markets, market detail (price, ladder, trades), and your positions
- `/predict resolve` / `/predict cancel` — Resolve YES/NO or cancel and refund (admin)
- `/predict help` plus admin maintenance subcommands (`set_fair`, `rollback`, `refresh_status`, `force_refresh`)

### Registration & Profile — `/player`

- `/player register` — Register yourself with your Steam32 ID; fetches MMR from OpenDota to seed your rating
- `/refer` — Refer a player before their first game
- `/player link` / `/player unlink` / `/player steamids` — Link, unlink, and list your Steam accounts
- `/player roles` — Set preferred roles (1–5) for matchmaking. Choose a lobby to change only that lobby, or omit it to replace the roles in both lobbies.
- `/player exclusion` — Check your exclusion factor
- `/player lobby autonotify enabled:<true|false>` — Enable or disable persistent public alerts when lobbies reach 8 and 9 players
- `/player lobby autonotify playername:<player>` — Get one DM the next time that player joins a lobby in this server

#### `/profile`
View comprehensive player profile with tabbed navigation (Overview, Rating, Economy, Gambling, Predictions, Dota, Teammates). Optional `user` to look up someone else.

### Statistics & Leaderboards

#### `/leaderboard`
View leaderboard with multiple ranking types.

**Options:**
- `type`: "Balance" (default), "Glicko-2 Rating", "OpenSkill Rating", "Gambling", "Tips", or "Trivia"
- `limit` (optional): Number of entries to show (default: 100, max: 100)

- `/calibration` — Rating system health stats and player calibration progress
- `/matchup` — Head-to-head statistics between two players
- `/matches history` / `/matches view` / `/matches recent` — Recent matches, detailed match embed, and image-table view
- `/ratinganalysis` — Compare rating systems (`compare`, `calibration`, `trend`, `backfill`, `player`) (Admin)
- `/wrapped` — Your Cama Wrapped year in review
- `/herogrid` — Player x hero grid image showing hero pools and win rates
- `/scout report` / `/scout links` — Hero scouting report and Dotabuff links for players in the current game

### Minigames & Extras

- `/dig` — Tunnel digging minigame: 25 player subcommands (`go`, `gear`, `shop`, `buy`, `use`, `inventory`, `artifacts`, `insure`, `trap`, `sabotage`, `gift`, `flex`, `prestige`, `weather`, `abandon`, `leaderboard`, `halloffame`, `guide`, `help`, `info`, and the `/dig miner` build system: `about`, `autobuy`, `build`, `profile`, `respec`) plus `/dig admin resetcooldown|forceevent|setdepth`. Gated to the configured dig channel.
- `/pet` — Cama pet care: `adopt`, `status`, `stable`, `activate`, `upgrade`, `feed`, `shop`, `buy`, `rename`, `trinket`, `brawl` (challenge someone to a pet brawl), `altar` (sacrifice your active cama for a better egg), `graveyard`, `leaderboard`. Each player can keep up to five living camas per server with one active at a time; stabled camas are fully frozen. Voluntary activation costs 25 JC and has a rolling 24-hour cooldown. Requires `PET_CHANNEL_ID`.
- `/mafia` — Daily Mafia: `join`, `role`, `act`, `vote`, `remind`, `status`, `bounty`, `history`, `leaderboard`, `info`, `optin`, `optout`, plus `/mafia admin start|stop|abort`. Runs in the dedicated mafia channel.
- `/duel` — Challenges of honor: `issue`, `respond`, `list`, `resolve`. Pending,
  unresolved, and expiry announcements prefer the guild's unique `#dota-mm`
  text channel and fall back to the originating channel. The original challenge
  message is updated in place.
- `/tax` — Jopacoin economy and Tax Man tools: `audit`, `policy`, `player`, `ledger`, `event`, `fine`, `vanity` (check the nickname vanity tax), `bankruptcy`, `resetcooldown`
- `/mana` — Check your daily mana land assignment
- `/trivia` — Dota 2 trivia with four difficulty tiers that escalate with your streak (heroes, items, abilities, facets, voicelines). Four options per question with a 15-second timer; a correct answer awards 1 JC plus streak bonuses, a wrong answer resets the streak. 6-hour cooldown.
- `/playertrivia` — Daily trivia set about this server's player stats
- `/setreminder` — Configure DM reminders for cooldowns and match betting windows

### Surveys — `/survey`

- Admins can create, list, preview, edit, delete, send, retry, close, and view results for one-off surveys delivered by DM.
- `/survey question add|edit|remove|move` configures up to 10 ordered NPS (0–10), rating (1–5), or free-text questions while the survey is a draft.
- `/survey send` targets registered players, one server member, or a role; member and role sends can be limited to registered players.
- Responses are submitted from a private review screen. Results show response rates and anonymous per-question aggregates or text responses without respondent identities or cross-question correlation.

### Dota 2 Reference — `/dota`

- `/dota hero` — Hero information (stats, abilities, talents, facets) with autocomplete
- `/dota ability` — Ability details with autocomplete

### AI Features (Optional)

#### `/ask`
Ask a question about league data and get an AI-powered answer.

### Help

#### `/help`
List all available commands with descriptions.

### Admin

**Permissions:** Admin only (requires Administrator or Manage Server permission, or Discord ID in `ADMIN_USER_IDS`)

- `/admin` — Maintenance subcommands: `resetuser`, `registeruser`, `givecoin`, `setrating`, `bumprd`, `adjust rating|rd`, `recalibrate`, `extendbetting`, `correctmatch`, `sync`, `health`, Steam ID management (`addsteamid`, `removesteamid`, `setprimarysteam`), and cooldown resets (`resetbankruptcycooldown`, `resetloancooldown`, `resetrecalibrationcooldown`)
- `/admin transferaccount lookup:Bismi` — Privately find registrations in this server by stored name, last-seen display name, exact Discord ID, or Steam32/Steam64 ID. Works after the old Discord account leaves or is deleted; shows copyable Discord IDs, Dotabuff links for every linked Steam account, and win/loss counts. Shows up to 10 matches; narrow the search if needed. Lookup requires an ID in `ADMIN_USER_IDS` and does not change any accounts.
- `/admin transferaccount old_discord_id:<ID> new_account:@replacement` — After verifying the lookup result, transfer the old profile across all servers, preserving ratings, match history, balances, Steam links, progress, and active restrictions. Requires a configured bot admin and an unused replacement account that is a current server member. Joining the server and appearing in a guild-wide tax list are safe. An existing player profile, conflicting player history, or an active match or wager can block recovery. Old private notification routes are cleared; immutable moderation audit events retain their original IDs. Supplying `lookup` always performs a read-only search, even when a replacement is selected.
- `/admin moderation suspend|lift|status|list|history` — Temporarily block selected lobby kinds by duration, future completed matches, or both, with private reasons and durable history
- `/admin lowprio add|remove|status|list` — Admin-only private management and inspection of low-priority shuffle modifiers and 1.1× positive rating gains for 1–20 required wins. Assigning or reassigning low priority blocks both Dota queues for 24 hours. Clearing low priority ends that block early. Separate suspensions still apply. `add` also sends the affected player a short private notice naming the server, the required win count, and the reason; the issuing admin is never named, so write reasons that describe the behaviour rather than who raised it. Reasons written before the option became player-facing stay admin-only
- `/player lobby status` — Privately view your active lobby suspension and your low-priority progress (queue restriction, wins completed and remaining)
- `/enrich` — Match enrichment and discovery: `setleague`, `discover`, `match`, `backfill`, `wipematch`, `wipeall`, `rebuildpairings`, `config`
- `/trivia-reset-cooldown` — Reset a user's trivia cooldown
- `/survey` — Manage and report on one-off anonymous DM surveys (`create`, `list`, `preview`, `delete`, `send`, `retry`, `results`, `close`, and `question add|edit|remove|move`)

## Configuration

### Environment Variables

Set these in your `.env` file:

**Required:**
- `DISCORD_BOT_TOKEN` - Your Discord bot token

**Optional:**
| Variable | Default | Description |
|----------|---------|-------------|
| `ADMIN_USER_IDS` | [] | Comma-separated Discord user IDs for admin access |
| `DB_PATH` | cama_shuffle.db | Database file path |
| `OPENDOTA_API_KEY` | None | Paid OpenDota premium key. OpenDota currently publishes 60/min and 3,000/day anonymously, and 300/min keyed; the bot keeps headroom with local 50/min and 250/min caps. |
| `ENRICHMENT_HISTORY_LIMIT` | `500` | Recent OpenDota matches inspected per linked account during match discovery. The request includes insignificant/non-standard matches and projects the requested identity/time fields (plus OpenDota's small mandatory columns). |
| `ENRICHMENT_REFRESH_INTERVAL_MS` | `1250` | Minimum delay between parsed-stat repair candidates (at most 48/min per run, with the shared aggregate limiter still enforced). |
| `STEAM_IMAGE_CACHE_ROOT` | `.cache` | Writable directory for persistent Trivia and Scout Steam CDN image caches. Docker defaults this to `/app/data/image-cache`. |
| `DIG_CHANNEL_ID` | None | Gates `/dig` commands to this channel and routes public dig output there |
| `LOBBY_CHANNEL_ID` | None | If set, lobby embeds post here instead of the command channel |
| `LOWSKILL_LOBBY_CHANNEL_ID` | None | Optional Whine & Cheese lobby channel; falls back to `LOBBY_CHANNEL_ID` |
| `PET_CHANNEL_ID` | None | Gates the entire pets feature: without it the `/pet` cog is not loaded and pet hooks no-op |

OpenDota is the bot's Dota statistics API. Dotabuff URLs and match links are
parsed or displayed locally; the bot does not poll or scrape Dotabuff. Every
OpenDota wire attempt, including a retry after a server error, is metered by one
shared limiter. Anonymous daily use is recorded beside the SQLite database at
`cache/opendota/daily-quota-v1`, so restarting the process cannot reset the
3,000-call UTC-day budget. A 429 opens a shared cooldown instead of being
retried. `/admin health` reports the live counters and ledger state.

Trivia and Scout image files under `STEAM_IMAGE_CACHE_ROOT` are reused across
requests and process restarts. The Docker default places them on the existing
`/app/data` persistent volume under the dedicated `image-cache/` directory.

### Advanced Configuration

Additional settings can be configured in `.env` (see the Rust application configuration module, `rust/crates/cama-runtime/src/application_config.rs`, for all options):

**Lobby:**
- `LOBBY_READY_THRESHOLD`, `LOBBY_MAX_PLAYERS` - Lobby size settings

**Betting:**
- `LEVERAGE_TIERS` - Available leverage options (default: 2,3,5; 10x is always allowed on top)
- `MAX_DEBT` - Maximum negative balance (default: 500)
- `BET_LOCK_SECONDS` - Betting window duration (default: 1200 / 20 min)
- `AUTO_BLIND_ENABLED`, `AUTO_BLIND_THRESHOLD`, `AUTO_BLIND_PERCENTAGE` - Auto-liquidity settings
- `AUTO_SPECTATOR_BET_ENABLED`, `AUTO_SPECTATOR_BET_COUNT`, `AUTO_SPECTATOR_BET_TOP_COUNT`, `AUTO_SPECTATOR_BET_TOP_PERCENTAGE`, `AUTO_SPECTATOR_BET_PERCENTAGE` - Rich spectator auto-wager tiers (default: 10 total; ranks 1–5 at 2%, ranks 6–10 at 1%); spectators may also `/bet` both teams

**Economy:**
- `LOAN_COOLDOWN_SECONDS`, `LOAN_MAX_AMOUNT`, `LOAN_FEE_RATE` - Loan system
- `BANKRUPTCY_COOLDOWN_SECONDS`, `BANKRUPTCY_PENALTY_GAMES`, `BANKRUPTCY_PENALTY_RATE_PER_GAME` - Bankruptcy settings (default penalty: 3 games, 5% of profit withheld per outstanding game, capped at 100%)
- `TIP_FEE_RATE` - Tipping fee (default: 1%)
- `VANITY_TAX_RATE` - Profit tax on members without a server nickname (default: 30%)
- `LOW_PRIORITY_PROFIT_TAX_RATE` - Additional profit tax on players in low priority (default: 15%)
- `DISBURSE_MIN_FUND` - Disbursement voting minimum fund
- `PINGEDASH_TARGET_USER_ID`, `PINGEDKEVIN_TARGET_USER_ID` - Discord user IDs
  targeted by the paid `/shop pingedash` and `/shop pingedkevin` commands

**Wheel of Fortune:**
- `WHEEL_TARGET_EV` - Target expected value per spin (default: -27.5)

**Rating:**
- `RECALIBRATION_COOLDOWN_SECONDS` - Time between rating resets

Shuffle balancing settings are fixed in the Rust application config and are
not read from the environment.

**Trivia:**
- `TRIVIA_COOLDOWN_SECONDS` - Time between trivia questions (default: 6 hours)
- `TRIVIA_ANSWER_TIMEOUT_SECONDS` - Per-question answer timer (default: 15)

**AI (Optional):**
- `GROQ_API_KEY`, `CEREBRAS_API_KEY` - Credentials for the configured LLM provider
- `AI_MODEL` - LiteLLM model identifier (`provider/model`)
- `AI_FEATURES_ENABLED` - Default AI setting for guilds without an explicit override (default: False)
- `DIG_LLM_ENABLED` - Process-wide hard kill switch for Dig LLM requests (default: True; restart required)

Without an `AI_MODEL` override, startup selects `groq/qwen/qwen3.6-27b` when a Groq key is present; otherwise it selects the Cerebras fallback, `cerebras/gemma-4-31b`. This is startup selection, not runtime failover: failed Groq requests are not retried on Cerebras. Cerebras access is free-trial and quota-limited.

## Testing

Run the gates CI runs:

```bash
cargo fmt --manifest-path rust/Cargo.toml --all -- --check
cargo clippy --locked --manifest-path rust/Cargo.toml --workspace --all-targets --all-features -- -D warnings
cargo test --locked --manifest-path rust/Cargo.toml --workspace --all-targets --all-features
```

## Troubleshooting

**Bot won't start:** Check `.env` file exists with `DISCORD_BOT_TOKEN`, then rebuild with `cargo build --locked --manifest-path rust/Cargo.toml -p cama-runtime`

**Commands not showing:** Wait a few minutes for Discord to sync, or use `/admin sync` (admin only)

**Database issues:** Only run one bot instance. Back up the database and diagnose a
disposable copy; never delete or run reset experiments against deployed data.

**Match enrichment failing:** Check OpenDota availability and verify `OPENDOTA_API_KEY` if one is configured.

## License

This project is for the Camaraderous Dota 2 league.

Automated league lobby hosting, result recording, and replay archival are documented in [DOTA_HOSTING.md](DOTA_HOSTING.md). Hosting is opt-in and uses one dedicated Steam account; bot spectating and live-stat publishing are deferred.

Deadlock matchmaking uses a separate `#deadlock-mm` channel, Street Brawl 4v4 by default, an explicit Standard 6v6 shuffle option, and shared-wallet betting. Players manually create lobbies and organizers/admins record results; automatic Steam hosting and result recording are disabled by default. See [DEADLOCK_HOSTING.md](DEADLOCK_HOSTING.md) for configuration, commands, recovery, and the optional future Steam host integration.
