# rq development conventions

`rq` (Reference Query) is a **code navigation engine** — it gets you to the
definition you most likely want, fast. Read [README.md](README.md) for the
product vision, [docs/USAGE.md](docs/USAGE.md) and
[docs/OUTPUT.md](docs/OUTPUT.md) for how it behaves,
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the design,
[docs/ROADMAP.md](docs/ROADMAP.md) for what ships when, and
[docs/DECISIONS.md](docs/DECISIONS.md) for what was considered and turned down —
check it before proposing an optimization or a ranking signal, because the
rejections carry the numbers that settled them.

> **Shipping, maintained tool.** The design docs are the contract — keep them
> in sync with the code, changing them in the same commit when the design
> changes.

**User docs.** Each behavior is documented in one place. README.md is the front
door: what rq is and how to start, readable in a few minutes, linking out for
detail. Flags, ranking and indexing go in `docs/USAGE.md`; JSON fields, misses,
exit codes, errors and batch mode in `docs/OUTPUT.md`; opening results and editor
setup in `docs/EDITORS.md`. The rest of `docs/` is for people working on rq.

## First principles (do not drift from these)

- **Navigation, not search.** Fewer, better, ranked results beat exhaustive
  ones. When a change trades relevance for completeness, it's probably wrong.
- **The core is language-agnostic.** No Ruby-specific (or any-language)
  assumption leaks out of `src/lang/` into `index`/`search`/scoring. Languages
  plug in via `LanguagePlugin`. The shared *model* may grow to fit a language —
  e.g. Rust added `struct`/`enum`/`trait` to `core::Kind` — but that's
  generalizing the vocabulary all languages share, not a one-off. Prefer
  generalizing over a special case; change `core/` when it genuinely earns it.
- **Fast first answer, better every call.** Answer from whatever is indexed —
  sub-50 ms on a warm index — and never block on finishing it: warming
  continues behind the answer, and the next call sees more. A guess the
  half-built index can't yet stand behind is held back until it settles
  (D52), not printed and corrected. Don't add "index everything first" paths.
- **Ranking is explainable.** Scoring is an additive sum of named features;
  `--explain` must always be able to show why a result ranked where it did.
- **Partial is normal.** Never assume a complete index. Code must work at 0%,
  5%, and 100% coverage.
- **Every command is agent/script-friendly.** Any command that prints output
  honors `--json`/`--ndjson`, not just search — `--status`, `--index`, `--drop`,
  and anything new. `--json` is a pretty object (single-result commands) or array
  (multi-row); `--ndjson` is one compact object per line. Keep field names stable
  and consistent across commands (a repo identity is always `repo`). Route
  single-object commands through the `emit_json` helper. Exit codes stay
  meaningful (0 = something happened/matched, non-zero = nothing). When you add a
  command, add its structured output, its entry in `docs/OUTPUT.md` and an e2e
  assertion in the same change;
  `every_mode_answers_json` fails until a new mode has a `--json` run.

## Navigate with rq

Find definitions in this repo with `rq`, not `rg`: `rq stream_walk`,
`rq 'Store::init'`, `rq --symbols src/store/mod.rs`. `rg` is for free text
(a message string, a comment). A tool we don't use daily is a tool we can't
tell is good. When rq misses or ranks the definition you meant below #1,
note the query and what you expected in your report; misses are logged in
[docs/DOGFOOD.md](docs/DOGFOOD.md) and become recall cases.

## Language and toolchain

Rust, single static binary. Tree-sitter for symbol extraction (prism for Ruby), `rusqlite` for
storage (SQLite, WAL mode), jemalloc for allocation (D74).

This machine's Rust came via Homebrew's keg-only `rustup`, so `cargo` may not be
on `PATH`. Either add it once —

```sh
echo 'export PATH="/opt/homebrew/opt/rustup/bin:$PATH"' >> ~/.bash_profile
```

— or invoke directly: `/opt/homebrew/opt/rustup/bin/cargo`.

## Repo layout

Single binary crate; modules mirror the architecture. Language specifics are
quarantined under `src/lang/`.

```text
rq/
  Cargo.toml
  src/
    main.rs      ← CLI entry
    cli/         ← `rq <query>` default command, arg parsing, output
    core/        ← symbol model, repo identity — NO language specifics
    store/       ← SQLite schema, migrations, queries (WAL)
    index/       ← walker, incremental indexer, coverage
    search/      ← staged pipeline, scoring (score.rs), --explain
    lang/        ← language plugins (ruby on prism; rust, go, python, typescript on Tree-sitter)
      ruby/      ← first plugin
      rust/      ← rq dogfoods on its own source
    tests/       ← tests through the crate's internals + fixtures/<lang>/
  docs/          ← user docs (USAGE, OUTPUT, EDITORS), design docs (ARCHITECTURE, DECISIONS, …)
  tests/         ← CLI tests: drive the built binary (common/ is the harness)
```

Keep it a single crate until there's a concrete reason to split into a
workspace (e.g. a reusable library extracted for editor adapters). Simpler
wins.

## Building, testing, linting

```sh
cargo build                 # dev build → target/debug/rq
cargo build --release       # optimized → target/release/rq
cargo run -- refund         # run the CLI from source
cargo test                  # unit + integration tests
cargo clippy --all-targets  # lint — keep it clean
cargo fmt                    # format — run before committing
```

Before committing: `cargo fmt && cargo clippy --all-targets && cargo test`.

## Testing conventions

- Write tests for new code, but keep them focused on quality, not quantity —
  edge cases and error handling over restating the happy path.
- Ranking is the heart of the tool: test it with **fixture repos** under
  `src/tests/fixtures/` and assert on *ordering* (the right result ranks first),
  not just membership.
- A new language plugin ships with a fixture file of source + expected symbols.
- **Use generic, non-identifying test data** — neutral placeholders (`Widget`,
  `Foo`, `HandlerA`, `Account`) over real class names, company/product terms, or
  anything tied to a specific employer or codebase. This is a public repo; keep
  fixtures and assertions domain-neutral.
- Spec descriptions stay simple and resilient ("ranks the exact match first",
  not a brittle exact-string assertion).
- **Verify through `cargo test`, not by hand-running the binary.** CLI behavior
  is covered by `tests/cli_e2e.rs`, which drives the built binary
  (`CARGO_BIN_EXE_rq`) with an isolated `RQ_DB` and a temp repo — reproducible,
  CI-checked, and no permission prompts. Extend that test rather than running
  ad-hoc `rq …` invocations to confirm a change. Logic that would otherwise
  need a manual run (e.g. git-log parsing) is factored into a pure function with
  its own unit test.
- **Ranking changes also run `make recall BASE=main`** — recall over
  thousands of queries on pinned Ruby (rails, discourse) and Rust (tokio,
  ripgrep, rq, trekr) corpora, per language, listing every source that lost #1 or the top
  10 ([docs/RECALL.md](docs/RECALL.md)). It is outside `cargo test`
  and CI (network, minutes), so run it by hand and cite its numbers in the
  decision.
- **A refactor of the search path also runs `script/diff/run.py BASE NEW`** (add
  `--quick` for a sample), two release builds asked the same things over real repos
  and over edited, deleted and renamed files: output, exit codes, usage rows and the
  index left behind should match. Outside `cargo test` and CI, as it reads the
  checkouts under `~/code/lib` that `corpora.py` names. Trace each difference to an
  intended change.

## Adding a language plugin

1. Add the parser dependency — a Tree-sitter grammar unless the language has a
   better parser of its own (Ruby uses prism, D70).
2. Implement `LanguagePlugin` in `src/lang/<lang>/`: `extensions()` +
   `extract(source) -> Vec<Symbol>`.
3. Register it in the extension→plugin registry.
4. Add a fixture (source + expected `Symbol`s) under `src/tests/fixtures/<lang>/`,
   and assert on *ordering* end-to-end (see `src/tests/rust_fixture.rs`).

`index/` and `search/` should not need to change — if they do, a language
specific leaked and the design doc needs revisiting. The exception is the shared
`core::Kind` vocabulary: a language may add a kind it genuinely needs (Rust
added `struct`/`enum`/`trait`): add it to `Kind::ALL`, and the compiler points
at the kind-keyed matches in `search/score.rs` (weight + the path-only "primary
definition" gate); give it `--kind` spellings in `canonical_kind` in `cli/`.
That's generalizing the model, not a leak — prefer it over a one-off, and keep
the new kind language-neutral.

**Dogfooding.** `make dogfood Q=<query>` fully indexes a repo into a throwaway
DB and runs a query from inside it, so you can feel the ranking on real code.
Use it to catch quality regressions a unit test wouldn't.

`REPO=` picks the target; it defaults to this repo, which makes Rust the
default dogfood language. Reach for someone else's code whenever the question
is about *ranking* rather than extraction: rq's own source is too small for
same-name collisions and ambiguity to appear at all, and it can only ever
exercise the Rust plugin. `~/code/lib/ruby/rails` is a good large Ruby
corpus (~3k files, indexes in seconds):

```sh
make dogfood REPO=~/code/lib/ruby/rails Q=Middleware
```

## Schema changes

`store/` owns the schema and migrations. A schema change is a migration plus an
update to the schema block in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — keep
them in sync in the same commit; `the_documented_schema_is_the_schema` fails
when they drift.

A change to what a plugin extracts reaches existing indexes only through a
schema step that requeues that language's files (v24 is the pattern).
`src/tests/extraction_guard.rs` hashes each language's extraction of its
fixtures and fails when one moves under an unchanged schema version; an
extraction fix adds its input to `src/tests/fixtures/<lang>/` so the guard
sees it.

## Landing changes

No pull requests for this repo — commit or merge directly to `main` and push.
It's a solo project; the PR ceremony is overhead we skip here.

Keep changes small, focused, and logically connected; change behavior or
structure, not both at once. Make sure CI is green before pushing:
`script/check.sh` runs what CI does — fmt, clippy `-D warnings`, tests, and
`RUSTDOCFLAGS=-D warnings cargo doc --no-deps --document-private-items`.

## Versioning / releasing

Bump the version when a change reaches users — i.e. it alters the **built
binary** (behavior, a flag, ranking, even `--help`/output wording). Stay below
1.0 for now — **only minor or patch bumps**, never a major:

- **patch** (`0.1.x`) — the default. Fixes, performance, output/`--help`
  wording, internal cleanups, **and ranking changes** — a new scoring signal
  reorders results without giving anyone something new to call.
- **minor** (`0.x.0`) — a caller can now write something they couldn't before:
  a flag, an output field, a status, a language plugin.

The test is this repo's own definition of its public API — *flags, output shape,
exit codes*. A change that touches none of those is a patch however much work it
was. If you're arguing about whether it's minor, it's patch.

Repo-only docs (README, CLAUDE.md, `docs/`) **don't** bump — they don't change
what `brew` builds, so a bump would only force an identical rebuild.

The `/semver` skill has the full rules, including the inverted one for plugins.

Releasing is one command — **don't do these steps by hand**:

```sh
release 0.41.0 --steps         # the checklist: what to do, in order, with ✓ on what's done
release minor --summary "…"    # or run the whole thing
release 0.41.0 --dry-run       # what an automated run would do and skip
release --audit                # is anything out of sync, across every tool in the tap?
```

`--steps` is often the right one. The script's value is knowing the ordering,
the derived values, and the steps that get forgotten — not executing them. Use
it to drive a release yourself and keep judgment at each stop; it works on a
dirty tree and part-way through.

`release` lives at `~/.claude/bin/release` and is shared by every tool in the
`dpep/tools` tap. It bumps `Cargo.toml`/`Cargo.lock`, runs `script/check.sh`,
pushes `main`, **waits for CI**, tags, publishes `reference-query` to crates.io,
hashes the tag tarball into `~/code/lib/homebrew-tools/Formula/rq.rb`, builds +
tests + audits the formula, pushes the tap, opens the GitHub release from the
changelog section, and syncs the skill with a plugin-version bump. Every step is
idempotent, so a run that dies partway is just re-run.

Ordering that the script enforces and a hand-run forgets: CI has to be green
before the tag exists, and the tag has to be on GitHub before its tarball can be
hashed. Skip the formula bump and installs serve a stale cached build.

rq ships through **four** channels — tag, crates.io, tap, plugin skill — each
forgettable on its own. `release --audit` compares all four across every tool in
the tap and is the way to catch one that was missed weeks ago.

`CHANGELOG.md` keeps a rolling `## Unreleased` heading: log a change under it in
the commit that earns it, and `release` retitles that heading as the version and
date. Four commits once shipped with no entries at all, and reconstructing them a
week later is worse than writing them cold.

## The skill has three copies; keep them one

`claude/rq-skill.md` is the source. It is copied verbatim — no edits, no
stripping — to:

- `~/code/lib/claude/plugins/code/skills/rq/SKILL.md`, the public marketplace
- whatever a user installed, which updates only when the **code plugin's
  version** moves in `plugins/code/.claude-plugin/plugin.json`

`release` does the copy and the plugin-version bump for you, and `release
--audit` reports a skill copy that has drifted. If you change the skill *without*
releasing, do both by hand in the same change — or it reaches nobody: `claude
plugin update` compares versions, not content, and reports a plugin current
while serving the old file. That has already happened once, to gqls — four
skill-touching commits under one plugin version.

Install guidance for humans lives in `claude/INSTALL.md`, deliberately outside
the skill so the copy stays a copy.
