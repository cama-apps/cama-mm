# Cama Balanced Shuffle

Cama organizes private Dota 2 matches on Discord. Players queue, pick roles, and either
let the bot balance teams or draft with captains. Cama records results, updates
ratings, and tracks league stats. It also supports [Deadlock](DEADLOCK_HOSTING.md).

## Play a Dota match

1. Register with `/player register`. Your Steam32 ID is the number in your
   Dotabuff player URL. Set your preferred positions with `/player roles`.
2. Open a queue with `/lobby` or enter one with `/join`. The thread buttons
   let you join or leave that queue. `/leave` leaves all open queues, and
   `/bait` casts an AI callout, clickbait trap, or jopacoin bounty into chat.
   Queues left over from the night close at 6 AM Eastern.
3. With ten or more players, run `/readycheck`. Players have seven minutes
   to confirm before they lose their spot. If they confirmed manually in
   the last ten minutes, the bot can count that confirmation again.
4. Run `/shuffle` to balance ratings and roles, or `/draft start` to let
   captains pick. Shuffle uses Glicko-2 by default.
5. For a manual result, use `/record` and choose the winning side. Include the
   Valve match ID for OpenDota stats. Choose **Abort Match** if the game fell through.

**Which queue?** All You Can Feed accepts every rating. Players below 1500 Glicko
can also join Whine & Cheese. If you queue for both, specify `lobby` when a
command needs a choice. Once a shuffle or draft selects you, you leave the
other queue. Benched players keep their place there.

Use `/help` and Discord autocomplete for commands and options.

| Task | Command or guide |
| --- | --- |
| Check queue restrictions or request a lobby alert | `/player lobby status`, `/player lobby autonotify` |
| Look up opponents or heroes | `/scout report`, `/matchup`, `/dota hero` |
| Review games, ratings, or your season | `/matches history`, `/profile`, `/leaderboard`, `/wrapped` |
| Compare picks with actual results | [Draft estimates](rust/README.md#draft-estimates) |
| Bet Jopacoin (JC) or check wagers | `/bet`, `/bets`, `/mybets`. Leverage can put you in debt. |
| Trade predictions, shop, or vote on league spending | `/predict`, `/shop`, `/economy` |
| Play between matches | `/dig`, `/pet`, `/mafia`, `/duel`, `/trivia`, `/playertrivia` |

## Add Cama to a server

1. Create a bot in the [Discord Developer Portal](https://discord.com/developers/applications).
   Enable **Server Members**, **Presence**, and **Message Content** intents.
2. Generate an invite with the `bot` and `applications.commands` scopes.
   Grant View Channels, Send Messages, Manage Messages, Pin Messages, Read
   Message History, Embed Links, Attach Files, Add Reactions, Use External Emojis, Use
   External Stickers, Create Public Threads, Send Messages in Threads, and
   Manage Threads. For private Dota coverage, also grant Create Private
   Threads. Open the invite to add the bot.
3. For Docker Compose, create a private `.env` in the repository root with
   `DISCORD_BOT_TOKEN=your_token`. Optionally set `ADMIN_USER_IDS` to a
   comma-separated list of trusted Discord IDs. These admins can transfer
   accounts across servers.
4. [Start the bot](rust/README.md#run-the-bot), then try `/help` in Discord.

## Maintain the league

- [Server administration](docs/administration.md) covers queue restrictions,
  account recovery, and surveys.
- [Runtime settings](rust/README.md#configuration) cover channels, integrations,
  and game settings. [Server setup](docs/server-setup.md) covers automated deployment.
- [Dota hosting](DOTA_HOSTING.md) and [Deadlock hosting](DEADLOCK_HOSTING.md)
  explain game setup, result recording, and recovery.
- [Contributing](CONTRIBUTING.md) explains where to change the Rust code and
  how to test it.
- **Spoilers** — [Dig event curses](DIG_CURSES_GUIDE.md) and [art prompts](prompts.md).
