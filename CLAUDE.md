# Repository instructions

Follow [CONTRIBUTING.md](CONTRIBUTING.md) for code placement, Discord and
database rules, tests and required checks before pushing. See the
[operator guide](rust/README.md) for configuration and deployment.

Preserve existing edits. Split independent work across files when useful,
avoid concurrent edits to one file and check the combined changes.

Write high-signal tests only: cover invariants, permissions, money/state transitions, and edge cases; skip copy assertions, trivial fallback checks, and duplicate coverage across layers.
