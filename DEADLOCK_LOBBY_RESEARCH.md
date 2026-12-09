# Deadlock ratings and Steam hosting

For setup, commands and recovery, see [Deadlock matchmaking](DEADLOCK_HOSTING.md).
The October 2026 investigation compared rating providers and hosting options.
It tested public rank lookups, but did not run a live lobby or finish a game.
The provider observations below date from that investigation.

## Rating sources

[Deadlock API](https://api.deadlock-api.com/openapi.json) exposes a Valve badge
from observed ranked matches. Its [rank endpoint](https://github.com/deadlock-api/deadlock-api/blob/master/api/src/routes/v1/players/rank.rs)
reads stored match history. A successful lookup can still return no rank.

For example, one keyless lookup returned the following despite 294 stored
matches. None had a nonzero ranked badge. That tells us what the service
observed. The player's privacy settings and full ranked history remain unknown.

```json
{"badge":0,"rank":0,"subrank":0,"last_match":null}
```

The [importer](rust/crates/cama-runtime/src/deadlock_ratings.rs) checks the
badge against its tier and subrank and requires a last match. It stores the
source and treats the result as a rough starting point. For badge ordinal
`n = (tier - 1) * 6 + subrank`, Cama estimates skill as follows.

- Standard uses `25 + (n - 33.5) * 0.4`.
- Street Brawl uses `25 + (Standard - 25) * 0.25`. For example, a Standard
  estimate of 29 gives Brawl 26.
- Missing or inconsistent data gives both modes 25.

No provider examined documented a public personal Street Brawl rating that
Cama could import.

- [Statlocker](https://statlocker.gg/api) showed a [Brawl leaderboard](https://statlocker.gg/brawl-leaderboard),
  but its profile API did not identify a separate Brawl score or a mode and
  season for profile points. An unauthenticated request returned HTTP 401.
  No approved key was tested. Cama links to profiles only.
- [Tracklock](https://tracklock.gg/deadlock-mmr-tracker),
  [DeadlockTracker](https://deadlocktracker.gg/mmr),
  [Tracker Network](https://tracker.gg/developers/docs/getting-started),
  [LockBlaze](https://www.lockblaze.com/how-ratings-work) and
  [Deadlock Labs](https://deadlocklabs.gg/about/) showed estimates or match
  data without a documented import for this purpose.
  [Deadlocker](https://www.deadlocker.gg/api) directed developers to Deadlock API.
- Deadlock API deprecated its older MMR routes. Switching trackers may still
  return the same underlying history. See the [provider history](https://deadlock-api.com/blog/how-deadlock-api-started)
  and [match history implementation](https://github.com/deadlock-api/deadlock-api/blob/master/api/src/routes/v1/players/match_history.rs).

## Why a dedicated Steam account

The [host worker](rust/crates/cama-runtime/src/deadlock_host.rs) connects to
Deadlock's Game Coordinator through the [Steam client](rust/crates/cama-steam/src/deadlock.rs).
Separate accounts let Dota and Deadlock run independently. Separate token
files prevent either login from replacing the other's credentials.

The [protocol definitions](https://docs.rs/crate/steam-vent-proto-deadlock/0.1.0)
describe private parties and game modes. They cannot establish the permissions
of a particular account or confirm the current party and lobby cache type IDs.
Test both against live state. In particular, `min_roster_size` concerns hero
selection. Check the actual human roster separately.

The alternative [Deadlock API custom match service](https://github.com/deadlock-api/deadlock-api/blob/master/api/src/routes/v1/matches/custom/mod.rs)
uses the provider's bot. In the reviewed [implementation](https://github.com/deadlock-api/deadlock-api/blob/master/api/src/routes/v1/matches/custom/create.rs),
parties defaulted to public, the bot left after 15 minutes and creation had
no retry key to prevent duplicate parties. The service exposed start and
settings callbacks, with no documented completion callback. Cama does not
depend on that service for hosting or settlement.

## Live checks

Use disposable private lobbies with the intended host account. Run the checks
in **both Street Brawl and Standard**. Keep automatic recording off during
testing. Record observed settings and outcomes without credentials, join codes
or player identifiers.

1. **Create and join.** Confirm the client version, region, datacenters, private
   visibility, join code and party and lobby type IDs. Check the host spectator
   slot, team labels, hero selection and room for eight or twelve human players.
2. **Try a bad roster.** Add an extra player, remove one, swap sides and leave
   one unready. Verify the host waits. Restore the exact roster and check that
   betting closes before the host readies or requests a start. Test whether
   readiness alone launches the match.
3. **Interrupt the host.** Disconnect after create, ready and start requests.
   Restart with stale state, a busy account and an unrelated party. Check that
   recovery avoids duplicate starts, leaves unrelated parties alone and keeps
   closed bets closed. Confirm cleanup releases the account.
4. **Finish a real match.** Retrieve private match metadata. Compare the
   [decoded result](rust/crates/cama-steam/src/deadlock_metadata.rs) with the
   in-game match ID, mode, teams, start time and final winner. In Brawl, verify
   that a round won by the losing side cannot decide the match.
5. **Test missing results.** Simulate unavailable or incomplete metadata.
   Verify manual recording still works and retries apply ratings and payouts
   once. A vanished party, accepted start or missing download proves no winner.

Keep hosting manual if the account cannot control launch. If launch works
but private results are unreliable, leave automatic recording disabled.
