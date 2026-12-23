# Contributing

Start a branch from `main`. Use a short name such as `fix/lobby-timeout`
and a matching commit prefix (`feat:`, `fix:`, `docs:`, `chore:` or `ci:`).
Open a pull request against `main` and get a collaborator's approval before
merging. A successful release from `main` triggers [deployment](rust/README.md#deployment).

## Where to change code

Keep production code and tests in Rust. The [workspace](rust/Cargo.toml)
uses edition 2024 and [pins Rust 1.94.0](rust-toolchain.toml).

| Under [rust/crates](rust/crates/) | What belongs here |
| --- | --- |
| `cama-domain` | Game rules and models independent of Discord and storage |
| `cama-app` | Services that apply the rules. Pass in typed interfaces for storage, time, randomness and external services. |
| `cama-db` | SQLite connections, migrations and queries |
| `cama-steam` | Steam integration |
| `cama-runtime` | Discord commands, Tokio workers, configuration and health checks |

**Check which crate compiles your file.** Several crates share source directories.
Look for `#[path]` in `lib.rs` and `[lib] path` in `Cargo.toml` before adding,
moving, deleting or testing a module. For example, `cama-runtime-engine` builds
`cama-runtime/src/engine_lib.rs`. Its `runtime-test-match` feature includes
the architecture tests. Register new modules in the crate that uses them.

Connect services, providers and workers in [main.rs](rust/crates/cama-runtime/src/main.rs).
Use the existing blocking helpers or `spawn_blocking` for SQLite, rendering
and other slow synchronous work. Make restart recovery safe to repeat.
Keep secrets out of logs, diagnostics, tests and fixtures.

## Discord commands

1. Define commands and components in `*_provider.rs` with `CommandSpec`,
   `CommandOptionSpec` and `ComponentRoute`. Prefer subcommands to stay within
   the 100 top-level command limit. Register new providers in `main.rs`.
2. Use `InteractionHandler`, `InteractionResponder` and typed payloads.
   Discord accepts one initial response. Acknowledge before waiting on locks,
   querying storage, calling services or rendering. Use automatic acknowledgement
   for slow components and modal submissions. After deferring an update, edit
   the original response or send a follow-up.
3. If a button opens a modal, return `InteractionAcknowledgementPolicy::Modal`
   and open it immediately. Do database and network validation on submission.
4. Test the registered schema, command count, permissions, visibility, response
   order and both success and error paths. For timeout fixes, assert that the
   acknowledgement precedes slow work.

### Player names and threads

- Show the server nickname, global display name or account name, in that order.
  Use `resolve_guild_player_names` for live rosters. It fetches uncached members.
  Synchronous code uses `cached_guild_player_names`. Both can use the last
  Discord display name (`player_display_names` and `PlayerNameArchive`).
  A saved name cannot establish membership.
- Apply `readable_player_name` when rendering. Show `Unknown player` if needed.
  Never display raw IDs, mention markup or unchecked registration names as
  fallbacks. Test empty caches, failed lookups and missing players.
- To subscribe someone quietly, mention them in the thread with
  `DiscordMessage::silent` (`DiscordAllowedMentions::None`) or an explicit
  allowlist that excludes them. `add_thread_member` posts an extra system
  message. Suppressing a mention ping affects only that message. The mention
  may still appear unresolved, and other notifications still apply.

## SQLite and server boundaries

- Scope server data by `guild_id`. Most player keys are `(discord_id, guild_id)`.
  Preserve `None` for direct messages and global operations. Only share
  identities such as Steam links where the repository explicitly allows it.
  Reject Discord IDs that do not fit a signed `i64` before querying SQLite.
- Preserve WAL mode, the five-second busy timeout, migration history and
  existing value conversions. For balances, votes, matches, settlements and
  other concurrent writes, use an atomic repository operation or `BEGIN IMMEDIATE`.
- Change tables in the [schema manager](rust/crates/cama-db/src/schema_manager.rs).
  Keep schema changes out of repository methods. Update migrations, queries and
  affected types together. Test fresh databases, upgrades and repeated runs.
  Run manual [database checks](rust/README.md#database-checks) on copies only.

## Tests

Cover every behavior change and regression. If Git history explains an old
requirement, capture it in a Rust test. Use fixed clocks, seeded randomness and
fixtures. Avoid skipped tests and timing assumptions.

Test invariants, state transitions, boundaries, and regressions — not copy or implementation trivia.

- **Skip low-signal tests.** Do not write tests that only assert static strings, flavor/fallback text, prompt wording, trivial getters, enum/branch mirrors of the code you just wrote, or behavior already covered end-to-end by a higher-level test.
- **Assert behavior, not phrasing.** Prefer checking state changes, balances, permissions, sanitization/security boundaries, and error paths over exact wording in embeds, replies, or templates.
- **Consolidate redundant layers.** Keep unit tests for non-trivial logic (math, parsing, sanitization, state machines) and let integration tests cover wiring instead of duplicating the same scenario across domain, app, and runtime tests.

- Test rules and services beside their modules. Replace external calls with
  fakes, including Discord, OpenDota and AI. Local HTTP tests need permission
  to listen on loopback.
- Use isolated SQLite databases initialized by Rust. Reuse the in-memory
  template for current schemas and build older schemas explicitly for upgrades.
  Cover concurrent writes, retries, server isolation and recovery where relevant.
- Exercise providers with typed requests and fake responders. Test Discord
  payloads, delivery and restart behavior in the runtime.

To narrow a test run, use `-p cama-runtime-engine` in place of `--workspace`
below and append an optional test name. Add `--no-run` to compile tests only.

## Before you push

Run these commands from the repository root.

```sh
cargo fmt --manifest-path rust/Cargo.toml --all -- --check
cargo clippy --locked --manifest-path rust/Cargo.toml --workspace --all-targets --all-features -- -D warnings
cargo test --locked --manifest-path rust/Cargo.toml --workspace --all-targets --all-features
```

[Pull request CI](.github/workflows/ci.yml) splits tests by package and also
checks dependencies and image settings. Update its package list when adding a crate.
