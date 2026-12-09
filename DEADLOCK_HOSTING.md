# Deadlock matchmaking

Cama runs the Discord queue, balances teams, tracks ratings and settles bets.
By default, a player hosts the private game and the organizer records the winner.
**Close betting before starting the game.**

## Enable a server

Create a `#deadlock-mm` text channel. Give the bot View Channel, Send Messages,
Embed Links, Read Message History, Create Public Threads and Send Messages in
Threads. Manage Threads helps with archived threads.

Set these values and restart the bot. Replace the server ID.

```dotenv
DEADLOCK_ENABLED=true
DEADLOCK_GUILD_IDS=YOUR_SERVER_ID
DEADLOCK_STEAM_ENABLED=false
DEADLOCK_STEAM_AUTO_RECORD=false
```

No Steam host credentials or API key are required. The bot creates its database
tables at startup. It never creates Discord channels.

- For one server, set `DEADLOCK_CHANNEL_ID` to use another text channel.
- For several servers, list comma-separated IDs in `DEADLOCK_GUILD_IDS`.
  Use `DEADLOCK_CHANNELS=guild_id:channel_id,guild_id:channel_id` for exceptions.
  Without a guild list, the channel map itself selects the enabled servers.
- An invalid channel ID causes an error. Keep old channels and threads available
  until their matches finish.

## Play a match

1. Run `/deadlock register steam:<number>` with a SteamID64 or account number.
   The same Steam account must belong to the same Discord user across servers.
2. Run `/deadlock join` and confirm a format below. You can also use the
   buttons on `/deadlock lobby`. Readiness expires after ten minutes.
   Use `/deadlock leave` to leave the queue.

   | Format | Confirm availability | Shuffle |
   | --- | --- | --- |
   | Street Brawl, 4v4 (default) | `/deadlock ready` | `/shuffle lobby:deadlock` |
   | Standard, 6v6 | `/deadlock ready format:standard` | `/shuffle lobby:deadlock format:standard` |

3. A queued player or admin shuffles in the lobby channel. `/deadlock shuffle`
   accepts the same format choice. Cama takes eligible players in queue order,
   then balances teams. Everyone else keeps their place. Players already
   committed to a Dota match or draft cannot play both.
4. Open the match thread. Create a private game in the selected format,
   post the join code there and check both teams against the Discord roster.
5. The organizer (who requested the shuffle) or an admin runs
   `/deadlock close match:<number>`. Confirm betting is closed, then start.
6. Record the **whole match** with `/deadlock record match:<number> winner:team1`
   or `winner:team2`. Use the Discord match number and team labels. Add
   `external_match` for a verified in-game ID. A single Brawl round never
   decides settlement.

Configured bot admins and members with Administrator or Manage Server can
resolve matches. Registration, queue controls and `/deadlock rating` work
anywhere in the server. Use the lobby or match thread for other actions,
including `/deadlock match` and `/deadlock history`.

## Ratings

Each mode has its own OpenSkill rating. Registration uses a Valve ranked badge
from Deadlock API to estimate a starting Standard rating. Brawl starts a quarter
of the way from neutral to that estimate. Local results update each mode
separately. Statlocker links open player profiles.

If the badge is unavailable, play with the default rating or register again
with the same account. A retry can fill an untouched default rating outside an
active match. It cannot reset a rating. `DEADLOCK_API_KEY` is optional for higher
request limits. See the [rating sources](DEADLOCK_LOBBY_RESEARCH.md#rating-sources).

## Bets and funding

Deadlock shares the server's Jopacoin (JC) wallet, debt limits, leverage and
applicable deductions with Dota. A new wallet receives 3 JC once. Registration
preserves existing balances and debts.

- Bet with the match buttons or `/deadlock bet match:<number> team:team1 amount:<JC>`.
  The shared `/bet` command takes `game:deadlock`. Players may back only their
  own team. Check stakes with `/deadlock bets`, `/deadlock mybets` or `/balance`.
  The wallet already reflects placed bets.
- `AUTO_BLIND_*` controls automatic participant bets. Dota investments stay
  separate. Use `/deadlock invest player:<user> percentage:<1–10> direction:long`
  to back a player or `short` to bet against them. The combined investment
  limit is 50% across games.
- `/deadlock liquidity percentage:<1–10>` sets the share of available funds
  used for spectator liquidity. Set either preference to zero to remove it.
- `DEADLOCK_BET_WINDOW_SECONDS` defaults to 180 (allowed range 30–3600).
  `DEADLOCK_BET_SEED_AMOUNT` defaults to zero. To seed each match, fund the
  separate Deadlock pot with `/deadlock fund amount:<JC>` from your wallet.
  Cama reserves the seed and applies automatic bets before opening the market.

## Recovery

| Problem | Action |
| --- | --- |
| Missing queue or match post | Check channel permissions. Recovery reuses the saved queue and match numbers, replaces deleted queue posts and removes duplicate bot queue posts. Avoid a second shuffle. |
| Match saved but betting setup failed | Fix the cause, such as an underfunded seed pot. Run `/deadlock match match:<number>` to retry with the saved teams and terms. |
| Wrong roster or canceled game | The organizer or admin can void an unresolved match with `/deadlock abort match:<number> reason:<reason>`. This refunds stakes. Shuffle again to change teams or format. |
| Steam may have started the game | Ordinary abort is blocked once the host commits to launch. Stop the worker before investigating. Verify what happened before resolving the match or issuing refunds. |
| Missing result or interrupted payout | Verify the outcome and record manually if needed. Recovery resumes settlement and refunds separately from recording. A timeout alone never justifies a refund. |
| Incorrect paid result | Preserve receipts. Have an admin review the rating history and make compensating entries. Never overwrite the winner or delete payments. |

## Optional Steam host

Use a dedicated account with Deadlock access. Keep its account, session and
machine tokens separate from Dota. Stop the running host before login or
inspection. Only one process can use the account at a time.

```dotenv
DEADLOCK_STEAM_ACCOUNT_ID=STEAM32_ACCOUNT_NUMBER
DEADLOCK_STEAM_USERNAME=YOUR_HOST_LOGIN
DEADLOCK_STEAM_SESSION_PATH=data/steam/deadlock/session.json
DEADLOCK_STEAM_MACHINE_TOKEN_PATH=data/steam/deadlock/machine_tokens.json
```

The machine token file defaults to `machine_tokens.json` beside the session.
If needed, supply `DEADLOCK_STEAM_PASSWORD`, `DEADLOCK_STEAM_GUARD_CODE` or
`DEADLOCK_STEAM_SHARED_SECRET` privately. Keep credentials and session files
out of logs and version control.

Export the settings in your shell, then run these commands from the repository
root to sign in and inspect the Game Coordinator cache. Hosting can stay off.

```sh
cargo run --locked --manifest-path rust/Cargo.toml -p cama-runtime --bin cama-rust -- deadlock-steam-login
cargo run --locked --manifest-path rust/Cargo.toml -p cama-runtime --bin cama-rust -- deadlock-steam-probe
```

The probe reports possible party and lobby object types. Confirm them in a
disposable lobby. Replace every placeholder below with observed values.
Supply one measured ping per datacenter, in the same order.

```dotenv
DEADLOCK_STEAM_PARTY_SO_TYPE=PARTY_TYPE_ID
DEADLOCK_STEAM_LOBBY_SO_TYPE=LOBBY_TYPE_ID
DEADLOCK_STEAM_SERVER_REGION=REGION_ID
DEADLOCK_STEAM_DATACENTER_CODES=CODE_1,CODE_2
DEADLOCK_STEAM_PING_TIMES=PING_1,PING_2
DEADLOCK_STEAM_ENABLED=true
DEADLOCK_STEAM_AUTO_RECORD=false
```

If the host is busy at shuffle time, that match stays manual. Otherwise the
host joins as a spectator, checks teams and readiness, and closes betting
before signaling readiness. That signal alone may start the game. A lost
reply can leave the account reserved for review. Avoid forcing a second login.

Run the [live checks](DEADLOCK_LOBBY_RESEARCH.md#live-checks) in both formats
before relying on hosting or enabling automatic results. Offline tests cannot
confirm spectator permissions or private result availability. For automatic
recording, set both values below. Cama logs the bot ID as the result recorder.

```dotenv
DEADLOCK_STEAM_AUTO_RECORD=true
DEADLOCK_STEAM_RESULT_ACTOR_ID=DISCORD_BOT_USER_ID
```
