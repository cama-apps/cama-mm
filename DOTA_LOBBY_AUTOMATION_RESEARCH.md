# How Dota hosting works

For configuration, commands, and recovery, use the [hosting guide](DOTA_HOSTING.md).
These notes summarize the September and October 2026 investigations. Protocol
definitions show what a client can request. Availability still depends on
the account, lobby, Dota build, and data Valve publishes.

## Account permission

The September review of the [Steam Subscriber Agreement](https://store.steampowered.com/subscriber_agreement/#4)
found restrictions on automation and a risk of account suspension or
termination. It identified no public exemption for Dota lobby bots. Check
the current terms and ask Valve about your use before deployment.

[League administrator access](https://help.steampowered.com/en/faqs/view/072E-47E8-B513-6E4E)
lets the owner designate a Steam profile to manage league games. It does
not settle the automation question. Neither do purchases to lift
[limited-account restrictions](https://help.steampowered.com/en/faqs/view/71D3-35C2-AD96-AA3A).
Keep [Steam Guard](https://help.steampowered.com/faqs/view/7EFD-3CAE-64D3-1C31) enabled.

[FACEIT](https://support.faceit.com/hc/en-us/articles/207569569-How-do-I-connect-to-a-DOTA2-match)
and [inhouse-bot](https://github.com/Samsquamptch/inhouse-bot-2.0/wiki/Automated-Lobbies)
describe similar hosting. Their public guides explain the player experience,
including [non-friend invitation settings](https://support.faceit.com/hc/en-us/articles/207570689-No-invite-to-DOTA2-match-room-lobby).
Their permission arrangements cannot be inferred from these guides.

## What the host can see

| Source | What it supplies | Limit |
| --- | --- | --- |
| [Game Coordinator lobby](https://github.com/SteamTracking/Protobufs/blob/master/dota2/dota_gcmessages_common_lobby.proto) | Members, invites, settings, phase, server, match ID, outcome | Fields can be absent. A disconnect says nothing about the winner. |
| [GetRealtimeStats](https://github.com/SteamTracking/SteamTracking/blob/master/API/IDOTA2MatchStats_570.json) | Player, economy, item, and position data by server Steam ID | Responses can be incomplete. |
| [GetLiveLeagueGames](https://github.com/SteamTracking/SteamTracking/blob/master/API/IDOTA2Match_570.json) | League scoreboard and available positions and building masks | A league ID does not guarantee coverage. |
| [Game State Integration](https://github.com/tomasfarias/dota-gsi) | Updates from a running Dota client | Perspective and spectator delay matter. |
| [OpenDota](https://api.opendota.com/api) | Postgame details and replay parsing | Its public live list does not guarantee private match coverage. |

Cama uses [steam-vent](https://docs.rs/steam-vent/latest/steam_vent/struct.GameCoordinator.html)
and [Dota protobuf messages](https://docs.rs/steam-vent-proto-dota2/latest/steam_vent_proto_dota2/).
The reverse-engineered interface can change after patches. See the
[Steam adapter](rust/crates/cama-steam/src/lobby.rs), [host worker](rust/crates/cama-runtime/src/dota_host.rs),
[live feeds](rust/crates/cama-runtime/src/dota_live.rs), and [dependency review](DOTA_DEPENDENCY_AUDIT.md).
[go-dota2](https://github.com/paralin/go-dota2) and the archived
[node-dota2 API](https://github.com/Arcana/node-dota2/blob/master/docs/api.md#launchpracticelobby)
provide examples of lobby operations and reconnect handling.

Three details matter when updating the adapter.

- The [team-slot request](https://github.com/SteamTracking/Protobufs/blob/master/dota2/dota_gcmessages_client_match_management.proto)
  acts on the sender. Players choose their own side. The host checks the
  roster and can remove a player from a side.
- In Valve's `scripts/regions.txt`, lobby region and matchmaking group are
  separate. Client builds 25219194 and 25265195 identified Dallas as 31
  (`dfw`) and Chicago as 27 (`ord`) respectively. Both listed group 1.
- Check numeric TV delays against the [lobby schema](https://github.com/SteamTracking/GameTracking-Dota2/blob/master/Protobufs/dota_gcmessages_common_lobby.proto).
  Older generated names predate the 60-second option. Likewise, compare
  [game phases](https://github.com/SteamTracking/GameTracking-Dota2/blob/master/Protobufs/dota_shared_enums.proto)
  explicitly. Loading and showcase have higher numbers than playable pregame.

## Can the host also spectate?

Joining a spectator slot changes lobby membership. Watching requires a
separate [watch request](https://github.com/SteamTracking/GameTracking-Dota2/blob/master/Protobufs/dota_gcmessages_client_watch.proto)
and a client that receives game data. The host can still receive lobby
updates while unassigned.

The September 10 investigation did not establish whether one account can
host and observe reliably. The bot already reports Dota (app 570) as running.
Starting another game session on the same account risks
[losing the first session](https://partner.steamgames.com/doc/api/steam_api#EAuthSessionResponse).
A single Dota client controlling the lobby and sending observer GSI, or a
watch request from the existing host session, would need a live test. The
friend-spectate request has different restrictions from ordinary watching.

## Broadcasts, video, and replays

**DotaTV.** A watch reply can include `broadcast_url`. The
[engine strings](https://github.com/SteamTracking/GameTracking-Dota2/blob/master/game/bin/win64/engine2_strings.txt)
and [fragment reader](https://github.com/Igor-Losev/deadem/blob/main/packages/engine/src/broadcast/BroadcastAgent.js)
describe initial game state followed by changes. Rendering gameplay still
requires a client. The Rust [haste receiver](https://github.com/blukai/haste/blob/e5491c37fb70ea7cc762423406a450dd956c8050/crates/haste_broadcast/src/broadcasthttp.rs)
is a possible reader. Verify reconnects, protocol compatibility, and coordinates
against a real match before relying on it.

On October 2 a guessed `/sync` URL for a public match returned HTTP 404.
It did not come from a watch response, so this tells us little about league
availability. The inspected `steam-vent-proto-dota2` 0.5.2 bindings omit
`broadcast_url`. Check unknown protobuf field 8 before concluding it is absent.
Keep the full URL and spectator secret out of logs.

**Steam video.** A [broadcasting account](https://partner.steamgames.com/doc/store/broadcast/setting_up)
uploads rendered footage. The [Steam video protocol](https://github.com/SteamTracking/Protobufs/blob/master/steam/steammessages_broadcast.steamclient.proto)
can return playback URLs. The [realtime schema](https://github.com/SteamTracking/GameTracking-Dota2/blob/master/Protobufs/dota_gcmessages_common.proto)
includes broadcaster account IDs, but availability and viewing permissions
for a particular match remain unknown.

**Replay files.** Match details can indicate an available, expired, or
unrecorded replay. A [download URL](https://dota2.readthedocs.io/en/stable/dota2.utils.html)
uses the cluster, match ID, and replay salt. Cama records verified winners
independently of replay availability. Its map GIF comes from sampled positions.

## Checks that need a real league game

Use an authorized account, ten linked players, and a disposable database.

1. Sign in with Steam Guard, restart, and verify league permissions. Test
   missed invitations, wrong accounts, wrong sides, visitors, and first pick.
2. Check launch, server allocation, the transition to playable pregame, and
   reconnects before and after launch. Try a competing shuffle while busy.
3. Measure actual feed delay, missing fields, and map availability. Verify
   that players cannot see private updates and open betting hides live details.
4. Check normal completion, abandonment, delayed details, and a repeated
   result. Verify one settlement and release of the host account.
5. If testing observation, confirm advancing game data from both teams,
   reconnect, end observation, and verify lobby ownership and result handling.
   A successful watch reply alone only establishes discovery.
