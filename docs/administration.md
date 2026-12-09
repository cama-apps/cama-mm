# League administration

Use Discord autocomplete for command options. For bot settings and diagnostics,
see the [runtime guide](../rust/README.md).

## Manage a queue

| Action | Command | What changes |
| --- | --- | --- |
| Remove a player once | `/kick` | They can rejoin. Admins can remove someone from both queues. Creators can only remove someone from their own queue while still in it. |
| Clear a queue | `/resetlobby` | An admin or the creator removes everyone from the selected lobby. |
| Suspend a player | `/admin moderation` | Choose the affected queues and a duration, a match count, or both. |
| Assign low priority | `/admin lowprio add` | Assignment or reassignment blocks both Dota queues for 24 hours. Clearing low priority ends that block. Separate suspensions still apply. |

The player can see the reason you give for low priority. Describe the conduct
without identifying anyone who reported it. Players can check restrictions
and remaining wins privately with `/player lobby status`.

## Recover a Discord account

Only admins listed in `ADMIN_USER_IDS` can do this. **A transfer affects every
server.** Confirm ownership before moving a profile.

1. Run `/admin transferaccount lookup:<name or ID>` in the affected server.
   Search by stored or last-seen name, Discord ID, or Steam ID, even if the old
   account has left. Verify the linked accounts and copy the old Discord ID.
2. Have the replacement account join the server. It must be unused. Check for
   conflicting profiles, player history, active matches, or wagers if refused.
3. Run `/admin transferaccount old_discord_id:<ID> new_account:@replacement`.
   Omit `lookup`. Supplying it always performs a private, read-only search.

Ratings, balances, history, Steam links, progress, and restrictions move with
the profile. Old private notification destinations are cleared. Past moderation
records keep their original IDs.

## Run a survey

Create a draft with `/survey create`. Add or reorder questions with
`/survey question`, then preview before sending. A survey can have up to ten
questions with a 0–10 score, a 1–5 rating, or free text.

Use `/survey send` to DM registered players, a member, or a role. Players review
their answers privately before submitting. Results show response rates and
answers by question. Free text can still identify its author.
