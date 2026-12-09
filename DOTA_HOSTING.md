# Host Dota matches

Cama can create a league lobby after a shuffle or captain draft, invite the
ten players, check sides, start the game, and record the winner. Hosting is
off by default. One Steam account handles one match at a time, through
result recording and lobby cleanup. If it is busy, the new match stays
manual. Create that lobby yourself and use `/record`.

[Setup](#set-up-the-host) · [Controls](#manage-a-lobby) · [Recovery](#recover-a-match) ·
[Spectators](#watch-in-discord) · [HTTP and GSI](#optional-http-access)

## Set up the host

1. Check [Steam's automation restrictions](DOTA_LOBBY_AUTOMATION_RESEARCH.md#account-permission)
   before deploying. League access alone does not grant permission to automate.
2. Initialize Dota on a dedicated account, enable Steam Guard, and have the
   league owner add the account as a league administrator.
3. Run `/enrich setleague` in each Discord server. Check that each player has
   linked the Steam account they will use as their primary account in Cama.
4. Add the following to the bot's private environment. Replace the placeholders.
   Use comma-separated Discord server IDs and the host's **32-bit Dota account ID**.
   Cama checks that the signed-in account matches.

```dotenv
DOTA_HOST_ENABLED=true
DOTA_HOST_GUILD_IDS=<server IDs>
DOTA_BOT_ACCOUNT_ID=<account ID>
DOTA_STEAM_USERNAME=<login>
DOTA_STEAM_PASSWORD=<password>
```

Start with `docker compose up -d bot`. Recreate the container after changing
`.env`. If Steam requests approval, use the mobile app or set
`DOTA_STEAM_GUARD_CODE` to the current code and recreate the container.
Remove the code after login. To sign in interactively before starting the bot,
use `docker compose run --rm bot steam-login`.

Keep the session and machine token private and persistent. Compose saves
the session at `/app/data/steam/session.json` (`DOTA_STEAM_SESSION_PATH`).
The host reuses it on restart. Avoid concurrent logins on this account.
Leave `SSLKEYLOGFILE` unset. The adapter rejects TLS key logging and
symlinks to credentials.

Hosting needs neither a running Dota client nor a Web API key. For optional
Discord coverage, set `STEAM_API_KEY` and check [thread permissions](#watch-in-discord).

## Manage a lobby

Players accept the invitation or join directly, then choose their assigned
side. If an invitation is missing, check the primary account and allow lobby
invites from non-friends in Dota. The bot unseats players on the wrong side
and kicks outsiders from playing slots. Spectators and unassigned visitors
can stay. By default the lobby is public, has no password, and starts on
the next successful roster check once all ten players are seated.

Use `/lobby` for the Discord queue. Anyone who can shuffle can use the
server defaults. Admins can change them at three levels.

| Scope | Command |
| --- | --- |
| Future matches | `/admin dota settings` shows or changes server defaults. `/admin dota reset` clears overrides. |
| One new match | Supply options to `/shuffle`. For example, choose `hosting:Manual` to run the lobby yourself. |
| Existing bot lobby gathering players | `/admin dota configure pending_match:ID server_region:27` changes only the supplied fields. Use `/admin dota manual` to hand hosting to a person. |

Per-shuffle options override server settings, which override deployment defaults.
Cama saves the choices with the match. Changing defaults leaves existing lobbies alone.

| Option | Choices and defaults |
| --- | --- |
| `hosting` | Bot if enabled and available, or manual |
| `server_region` | Dota lobby region. `DOTA_SERVER_REGION` defaults to 27 (US North Central, Chicago). |
| `game_mode` | Choose from the [supported modes](rust/crates/cama-runtime/src/admin_provider/dota.rs). `DOTA_GAME_MODE` defaults to 2 (Captains Mode). |
| `first_pick` | Radiant, Dire, or random. Teams stay on their assigned sides. |
| `start` | Automatic by default. Manual waits for `/admin dota start` and still checks teams and settings. |
| `tv_delay` | `DOTA_TV_DELAY` uses 0, 1, 2, 3, 4 for 10, 60, 120, 300, 900 seconds respectively. Default 3. |
| `league_id` | Positive league ID. Defaults to the server's configured league. |
| `visibility` | Public or unlisted |

Dota must confirm changes before launch. Check `/admin dota status`. If a
change remains unconfirmed for 90 seconds, inspect the lobby and retry with
`/admin dota resume`. Configuration closes once launch or cancellation begins.

### Betting

Both manual and hosted matches use the shuffle deadline (`BET_LOCK_SECONDS`).
**Starting a game or pausing the host for review does not close betting.**
Recording the result stops new wagers. Before recording, `/admin extendbetting`
adds time to the later of now and the current deadline.

To stop bets and extensions explicitly, use
`/admin dota betting pending_match:ID action:suspend reason:Manual game started`.
Use `action:resume` with a reason to lift the suspension. The deadline still applies.

## Recover a match

Start with **`/admin dota status`**. Compare the pending match, Dota match,
lobby, and recorded result before acting. Supply `pending_match` whenever
more than one match could qualify. Commands apply to the current server.

| Situation | What to do |
| --- | --- |
| Temporary failure | Fix the cause, then `/admin dota resume`. This also withdraws a queued resolution. |
| Unstarted lobby | `/admin dota cancel` requests cleanup and keeps the pending match. `/admin dota manual` hands it to a human host. Neither discards a game that may have launched. |
| Interrupted captain draft setup | Use `/draft resume` to finish setup before recording or aborting. |
| Players moved to another lobby | [Record the replacement](#record-a-replacement-game) against the same pending match. |
| Wrong winner already recorded | Wait for settlement and publication to finish, then use `/admin correctmatch`. |
| Finished or abandoned game still holds the account | [Resolve the session](#release-a-stuck-host). |

On the server, use the bot's `DB_PATH` for the equivalent local commands.

```sh
cama-rust dota-host status
cama-rust dota-host resume GUILD_ID PENDING_MATCH_ID
cama-rust dota-host cancel GUILD_ID PENDING_MATCH_ID
```

### Stuck on “Finding lobby”

A match ID can appear before a game server is ready. Check the host logs for
region, server ID, and the age of the last Game Coordinator (GC) update.
Server allocation pauses for review after five minutes. The separate
`DOTA_LOBBY_TIMEOUT_SECONDS` setting (default 1800, range 60–86400)
covers gathering players.

After a lost create or launch reply, Cama checks Dota before acting again.
If allocation failed and the GC confirms the owned lobby is idle with no
gameplay, the bot can replace it up to three times across restarts. Teams,
wagers, and deadlines survive. After gameplay starts, Cama keeps looking
for the saved game's result even if Dota returns to the lobby.

### Record a replacement game

Keep the pending match and teams. Do not resume hosting while playing the
replacement. Suspend betting explicitly if needed. An admin can record the
game using the **replacement** Dota ID and the actual winner.

```text
/record pending_match:ID result:radiant dotabuff_match_id:REPLACEMENT_ID
```

Use `result:dire` for Dire. If creation paused before any lobby or match ID
appeared and launch was never requested, the admin can omit the Dota ID.

This preserves wagers and applies the usual ratings and payouts once.
Late results, stats, and recaps from the old lobby cannot replace the new
result. The Steam account stays busy until the old lobby is safe to release.

### Release a stuck host

For a finalized result, request cleanup with the **old hosted Dota ID**
shown by status, even after recording a replacement. Use `0` only if the
host never got an ID.

```text
/admin dota resolve pending_match:ID outcome:recorded dota_match:OLD_ID reason:Game recorded
```

For an abandoned, unrecorded game, `outcome:void` requests closure and
**refunds**. A committed result prevents voiding. Neither option overwrites
a result or removes a foreign or active lobby.

“Resolution queued” means the worker still needs to verify the result and
lobby ownership. Check status for the current blocker. Cleanup limits
reconnects and removal requests to three each and waits up to 90 seconds
for removal. If retries run out, inspect Dota and use `/admin dota resume`
to retry cleanup. Restarting alone preserves these limits.

Recording, settlement, Discord delivery, and releasing the account can finish
at different times. A failed status message can retry after recording. Check
the saved result before submitting another command.

## What gets recorded

Cama checks the league, ten accounts, sides, and winner against completed
GC details or a matching postgame lobby with an explicit winner. Incomplete
details can arrive later. Conflicts require review. Missing spectator data
or stats do not prevent a verified result.

Postgame summaries prefer saved GC statistics. API enrichment can fill
gaps, including the gold and XP history. The optional **Win probability**
chart uses ordered Radiant percentages from Valve metadata. The samples
have no verified timestamps. The host tries twice within eight seconds,
with no later scheduled retry. The CDN download can fall back to HTTP.
The decryption key stays off the CDN and out of logs and saved statistics.

Cama does not archive Dota replay files. The Discord map recap uses its own
screenshots.

## Watch in Discord

React with 📻 on the original lobby message to follow a bot-hosted match.
Remove the reaction to leave. Cama edits one map image and posts commentary
in the same private thread. Manual matches have no live coverage.

- Viewers need **View Channel** and **Read Message History** on the parent.
  Chat permission is optional. Current and former participants are excluded.
- The bot needs read, send, embed, attachment, private-thread creation,
  thread management, and thread-send permissions. If a player can bypass
  privacy through moderator privileges, delivery can stop.
- Up to 80 viewers can follow. Cama checks access again during delivery
  and removes the thread 15 minutes after the pending match disappears.

### If the map is waiting

1. Check `STEAM_API_KEY` and the hosted Dota match ID. Valve may omit a
   custom game even when it is public and belongs to a league.
2. Check gameplay and betting separately. Live details require confirmed
   gameplay and closed betting. Playable pregame counts. Hero selection,
   loading, and a launch request do not. Reopening bets suppresses updates.
3. Check the source time. Cama polls Valve about every five seconds and
   checks commentary every 15 seconds. Valve's own delay still applies.
   Stale samples (over 45 seconds old) and repeated clocks cannot advance
   the map. HTTP 429 or 5xx pauses polling across matches for `Retry-After`
   or 60 seconds by default. Network errors pause it for 15 seconds.
4. For detail, set
   `RUST_LOG=info,cama_runtime_engine::dota_live=debug,cama_runtime_engine::dota_spectator=debug`.

Cama tries the league feed when realtime data lacks positions. A scoreboard
alone can support commentary. Each image uses one observation. See the
[map notes](assets/dota_spectator/README.md) for building positions and
terrain limits. Score changes can span several kills. The bot groups
ambiguous deaths and cannot reconstruct every fight from counters.

### If the recap is missing

The worker saves maps at least 15 game seconds apart, even with zero viewers.
It can post a GIF only after the matching enriched summary succeeds and
the result is final. Postgame statistics alone cannot recreate missing maps.
A crash between summary delivery and queuing the GIF can also omit it.
Queued retries survive restart while the worker is enabled.

Budget up to 240 images or 256 MiB **per match** beside the database
(`cama_shuffle.spectator-recaps/` for the default filename). The GIF uses
up to 88 samples and must fit in 8 MiB. Files are temporary. Successful
publication clears them and abandoned captures expire after 24 hours.

## Optional HTTP access

Discord coverage works without an HTTP listener. For a local snapshot API,
set the bind address and a random read token of at least 32 characters.
Add a separate token of the same minimum length only for Game State Integration (GSI).

```dotenv
DOTA_LIVE_BIND=127.0.0.1:8787
DOTA_LIVE_TOKEN=replace_with_a_random_secret_of_at_least_32_characters
DOTA_GSI_TOKEN=replace_with_a_different_random_secret_of_at_least_32_characters
```

Read `GET /matches/GUILD_ID/PENDING_MATCH_ID` with
`Authorization: Bearer <DOTA_LIVE_TOKEN>`. Check the source and timestamp.
Keep the listener private. For Docker, use
`docker compose -f docker-compose.yml -f docker-compose.dota-live.yml up -d bot`.
The override publishes on host loopback. Use a private tunnel or TLS proxy
for remote access.

An optional Dota observer client can send GSI to `/gsi`. Matching samples
can confirm gameplay. Player-perspective data cannot supply full Discord
commentary. Cama does not start an observer. Avoid a second game login on
the host account. See the [observer research](DOTA_LOBBY_AUTOMATION_RESEARCH.md).

On the observer machine, save `game/dota/cfg/gamestate_integration/gamestate_integration_cama.cfg`,
replace the token, adjust the URI if needed, and launch Dota with `-gamestateintegration`.

```text
"Cama"
{
    "uri" "http://127.0.0.1:8787/gsi"
    "timeout" "5.0"
    "buffer" "0.1"
    "throttle" "1.0"
    "heartbeat" "10.0"
    "auth" { "token" "YOUR_DOTA_GSI_TOKEN" }
    "data"
    {
        "provider" "1"
        "map" "1"
        "player" "1"
        "hero" "1"
        "items" "1"
        "abilities" "1"
        "buildings" "1"
    }
}
```

## Test the feed

Run from the repository root. Use a disposable database for hosting tests.
Fake Discord players cannot launch a real game. Keep hosting disabled to
test Discord without the Dota host signing in.

Render a historical transcript offline. Parsed postgame events in this
fixture can be richer than live commentary.

```bash
cargo run --locked --manifest-path rust/Cargo.toml -p cama-domain --example spectator_transcript -- rust/crates/cama-domain/tests/fixtures/spectator-8991226826.json > /tmp/spectator-8991226826-transcript.md
```

Capture public Valve samples using `STEAM_API_KEY` from `.env`, then verify
the saved hashes and render the transcript and map previews offline.

```bash
cargo run --locked --manifest-path rust/Cargo.toml -p cama-runtime-engine --example live_spectator_transcript -- .env /tmp/cama-live-spectator-capture 32
cargo run --locked --manifest-path rust/Cargo.toml -p cama-runtime-engine --example live_spectator_transcript -- --replay /tmp/cama-live-spectator-capture
```

The GIF preview runs offline. The separate `--details` command contacts
Valve for the postgame result.

```bash
cargo run --locked --manifest-path rust/Cargo.toml -p cama-runtime-engine --example spectator_map_gif -- /tmp/cama-live-spectator-capture /tmp/spectator-map.gif 15
cargo run --locked --manifest-path rust/Cargo.toml -p cama-runtime-engine --example live_spectator_transcript -- --details .env /tmp/cama-live-spectator-capture
```

See the [protocol notes and live checks](DOTA_LOBBY_AUTOMATION_RESEARCH.md)
and [dependency review](DOTA_DEPENDENCY_AUDIT.md).
