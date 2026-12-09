# Steam and Dota dependencies

Use the [locked versions](rust/Cargo.lock), [cargo-vet audits](rust/supply-chain/audits.toml),
and [policy](rust/supply-chain/config.toml) together when reviewing an update.

The [September 2026 review](rust/supply-chain/reviews/pr669.md) records the
source revisions, local patches, generated protocol checks, regression tests,
and deployment restrictions. It added no cargo-vet exemptions. Its test results
apply to the versions reviewed then.

**RSA is approved only for public-key encryption under the project's restricted
criterion.** The private-key timing issue remains. Check enabled features,
callers, and local source changes before relying on an existing audit.
