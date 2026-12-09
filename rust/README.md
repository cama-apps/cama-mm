# Running Cama

For the Discord invite and token, start with the [project README](../README.md).
For code changes and tests, see [Contributing](../CONTRIBUTING.md).

## Run the bot

Run commands from the repository root. Use one bot instance per database.

### Docker Compose

Install Docker with Compose. Put `DISCORD_BOT_TOKEN` in the root
`.env` file. On a fresh Linux checkout, create the data directory for the
container user. If you already have data, check that UID 1001 can read and
write it and that the deployment account can make backups there.

```sh
# Fresh installation only
sudo install -d -o 1001 -g 1001 -m 770 data
```

[Stage the assets](../scripts/stage-runtime-assets) before building. The
script uses `curl`, `tar`, `unzip` and `sha256sum` to download and verify the
pinned Dotabase catalog and fonts.

```sh
./scripts/stage-runtime-assets
docker compose up -d --build bot
docker compose logs -f bot
```

Compose mounts `./data` at `/app/data`. Startup creates or upgrades
`data/cama_shuffle.db` and checks its schema. Once connected, check the
heartbeat and revision with the following command.

```sh
docker compose exec bot cama-rust health-check --max-age-seconds 90
```

### Cargo

Use the [pinned Rust toolchain](../rust-toolchain.toml). Export settings in
the process environment. Cargo does not load the Compose `.env` file.
Run the staging script above and make `.cama-build/dotabase.db` and
`.cama-build/fonts/` available at `/app/assets/dotabase.db` and
`/app/assets/fonts/` respectively. The native database defaults to
`cama_shuffle.db` in the working directory. Set `DB_PATH` to override it.

```sh
cargo run --locked --manifest-path rust/Cargo.toml -p cama-runtime --bin cama-rust -- serve
```

Use `inventory` in place of `serve` to list runtime components, or
`health-check --max-age-seconds 90` to check a running instance. Use the
same database path for the health check.

If commands are missing after startup, check the invite scopes and try
`/admin sync`.

## Configuration

Restart after changing environment variables. For Compose, run
`docker compose up -d bot` to apply changes. Keep credentials out of Git.
See the [environment keys](crates/cama-runtime/src/config_env_catalog.txt)
and [defaults](crates/cama-runtime/src/application_config.rs).

| Setting | Effect |
| --- | --- |
| `ADMIN_USER_IDS` | Comma-separated Discord user IDs. Empty grants nobody access through this list. |
| `LOBBY_CHANNEL_ID` | Post regular lobbies here. Otherwise use the command channel. |
| `LOWSKILL_LOBBY_CHANNEL_ID` | Override the regular destination for Whine & Cheese. |
| `DIG_CHANNEL_ID` | Limit Dig to this channel and its threads. Public output goes to the channel. |
| `PET_CHANNEL_ID` | Enable pets and send announcements here. Leave unset to disable pets. |
| `GAMBA_CHANNEL_ID` | Set the gambling channel. |
| `STEAM_IMAGE_CACHE_ROOT` | Writable Trivia and Scout image cache. Defaults to `.cache` locally and `/app/data/image-cache` in Compose. |

To hide commands in other channels, use **Server Settings → Integrations**
in Discord. For game hosting, see [Dota](../DOTA_HOSTING.md) and
[Deadlock](../DEADLOCK_HOSTING.md).

### Game settings

| Area | Settings and defaults |
| --- | --- |
| Lobbies and ratings | `LOBBY_READY_THRESHOLD` (10), `LOBBY_MAX_PLAYERS` (20), `RECALIBRATION_COOLDOWN_SECONDS`. Shuffle weights are fixed in code. |
| Betting | `BET_LOCK_SECONDS` (1,200), `MAX_DEBT` (500), `LEVERAGE_TIERS` (2, 3, 5). See `AUTO_BLIND_*` and `AUTO_SPECTATOR_BET_*` for automatic bets. |
| Loans and bankruptcy | `LOAN_*` controls fees, limits and cooldown. `BANKRUPTCY_*` sets cooldown and penalties. The default withholds 5% of profit per remaining penalty game, starting with three games. |
| Fees and taxes | `TIP_FEE_RATE` (1%), `VANITY_TAX_RATE` (30% without a server nickname), `LOW_PRIORITY_PROFIT_TAX_RATE` (15%). Enter rates as fractions, e.g. `0.01`. |
| Other payments | `DISBURSE_MIN_FUND` sets the minimum for voting. `WHEEL_TARGET_EV` sets expected winnings per regular spin (−27.5). See the shop target IDs in the environment list. |
| Trivia | `TRIVIA_COOLDOWN_SECONDS` (21,600), `TRIVIA_ANSWER_TIMEOUT_SECONDS` (15). |

### Optional AI

`AI_FEATURES_ENABLED` defaults to false for servers without an override.
Set `DIG_LLM_ENABLED=false` to stop Dig model requests across all servers.

Supply `GROQ_API_KEY` or `CEREBRAS_API_KEY`. At startup the bot selects
`groq/qwen/qwen3.6-27b` when a Groq key is present and
`cerebras/gemma-4-31b` otherwise. Override with `AI_MODEL=provider/model`
and the corresponding key. Failed requests stay with the selected provider.

## Match data

OpenDota supplies statistics. Dotabuff links are parsed locally. The bot
limits OpenDota requests, including retries, to 50 per minute anonymously
or 250 with `OPENDOTA_API_KEY`. Anonymous use also has a 3,000-request
UTC daily budget. The counter persists beside the database in
`cache/opendota/daily-quota-v1`. HTTP 429 pauses requests across the bot.
Check `/admin health` for quota usage and verify any configured key.

`ENRICHMENT_HISTORY_LIMIT` defaults to 500 recent matches per linked account.
`ENRICHMENT_REFRESH_INTERVAL_MS` defaults to 1,250 ms between attempts to
repair missing parsed stats.

## Draft estimates

Batru estimates each team's chances from the heroes. OpenDota captain IDs
identify linked drafters when available. No Batru key is required. Estimates
have no effect on recording, ratings, rewards or shuffles.

- `/matches drafts` shows estimates alongside actual results. Filter by
  drafter or sort by imbalance. Use `view:best_drafters` or `view:worst_drafters`
  for rankings.
- Draft win rate measures how often the drafter had the favored lineup.
  Rankings and profiles exclude splits (48–52% inclusive) and missing estimates
  from the denominator. Rankings omit drafters with no decisive estimates.
- Admins can run `/enrich drafts` for historical matches and
  `/enrich drafts status:true` for progress. The job reuses saved OpenDota
  responses, updates only draft analysis and shares Batru's 60 requests per
  minute with new matches. It continues after the Discord message expires.
  Rerun after a restart or outage. Existing predictions keep their timestamps.
  Historical estimates use the model available when calculated.

## Database checks

Back up the database before investigating. Use a consistent SQLite backup,
or stop the bot and copy the database with any `-wal` and `-shm` files. Never reset
the live database to diagnose a problem. Check a disposable copy.

```sh
cargo run --locked --manifest-path rust/Cargo.toml -p cama-runtime --bin cama-rust -- db-check --db-path /path/to/copy.db
```

If startup fails, check the token, catalog, write permissions and whether
another process holds the database lock. If Discord commands are missing,
check the invite permissions and try `/admin sync`.

## Deployment

[Prepare the server](../docs/server-setup.md) and start it once before using
automatic deployment. The deployment script requires an existing database.

1. [Release](../.github/workflows/release.yml) builds `cama-rust` on `main`,
   stages assets and publishes an image tagged with the commit SHA.
2. After success, [Deploy](../.github/workflows/deploy.yml) runs
   [deploy-runtime](../scripts/deploy-runtime). It checks the image revision,
   backs up SQLite under `data/backups/` and tests migrations with `db-admit`
   on a separate disposable copy before starting the new image.
3. Verification checks `GIT_SHA`, health and startup logs. If verification
   fails, the script restores the SQLite files and restarts the previous image
   when available. Check the deployment log to confirm recovery.
