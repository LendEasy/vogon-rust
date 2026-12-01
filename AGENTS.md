# Agent instructions

Start with [README.md](README.md), [CONTRIBUTING.md](CONTRIBUTING.md) and [MODULES.md](MODULES.md).

## Formatting and lints: run them before every commit

Use the pinned toolchain (`rust-toolchain.toml`: 1.99.1 with `rustfmt` and `clippy`). These are
the commands CI runs (`.github/workflows/ci.yml`); a change is not done until all three pass.

```sh
# The crates CI formats and lints. Add a new crate here AND in ci.yml.
CRATES="-p vogon-redis -p vogon-service -p vogon-orchestration -p vogon-clocks -p vogon-transport \
  -p vogon-front -p vogon-echo-turn-service -p vogon-artifacts -p vogon-escalation -p vogon-resilience \
  -p vogon-observability -p vogon-speech-providers -p vogon-metering"

cargo fmt $CRATES -- --check
cargo clippy --locked $CRATES --all-targets --no-deps -- -D warnings
RUSTDOCFLAGS="-D rustdoc::broken_intra_doc_links" cargo doc --locked --workspace --no-deps
```

- **Formatting:** fix a `--check` failure with `cargo fmt $CRATES`, never `cargo fmt --all`. The
  crates `audio-runtime`, `barge-in`, `playback`, `contracts`, `configuration` and
  `gateway-validation` are outside the list and not rustfmt-clean, and reformatting them buries a
  change in unrelated diffs. When you edit a file in one of those crates, format only the files you
  changed: `rustfmt --edition 2024 <files>`. `audio-core` is outside the list too; it was
  rustfmt-clean when this list was written, but CI does not check it.
- **Clippy:** warnings are errors. Fix the code; do not add `#[allow(...)]` to silence a lint
  unless the lint is wrong for that line, and then say why in a comment.
- **Generated files** (`crates/contracts/src/types.rs`, `crates/configuration/src/models.rs`) come
  from `tools/generate_contracts.py`. Regenerate them; do not format or edit them by hand.

## Tests

```sh
cargo test --locked --workspace --no-fail-fast -- --skip live_ > test.log 2>&1
grep -E '^test .* FAILED|^test result' test.log
```

Write the whole output to a file and read the failures from it; a truncated live run hides them.
`--no-fail-fast` runs every test binary: without it cargo stops at the first failing one. The
Redis store tests need a `redis-server` binary on the path. Tests named `live_` call paid
providers and stay opt-in; never run them by default.

When the Python gateway's metering format changes (`../voice-gateway/vogon/gateway/metering`),
copy `metering_event.v2.schema.json` into `crates/metering/`, port the change, and re-run
`python3 tools/export_metering_cases.py`; `crates/metering/tests/parity.rs` fails until you do.
The gateway records quantities only: never add a rate card or a price here (billing is the
application's).

## Commits

Sign off every commit (`git commit -s`) and keep one logical change per commit, naming the tests
that verify it in the message.
