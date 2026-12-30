rq — Reference Query
====================

**rq finds the code you're looking for.** Name a class, method, function, struct or constant, and rq shows where it's defined.

In a Rails checkout:

```sh
rq HashWithIndifferentAccess  # → activesupport/lib/active_support/hash_with_indifferent_access.rb
rq hwia                       # → the same class: fuzzy and abbreviation-aware
rq 'Hash*Access'              # → wildcards work too (quote them)
rq ActiveRecord::Base         # → the Base defined inside ActiveRecord
rq Persistence#save           # → the save defined inside Persistence
```

It reads Ruby, Rust, Go, Python, TypeScript and JavaScript. There is nothing to
set up: the first search in a repo indexes it, and the index keeps itself current
as you edit, commit and switch branches.

## Why not grep / ctags / an LSP?

- **grep / rg** give every textual mention; rq gives the one place a symbol is *defined*, ranked.
- **ctags** is static and relevance-blind; rq ranks by match quality, your current repo, recency, and the branch you're on.
- **an LSP** is heavy — per-language, per-project, slow to warm. rq is one binary across all your repos, and answers in milliseconds.

## Install

```sh
brew install dpep/tools/rq      # builds from source; no runtime deps
```

Or with Rust, a C compiler and `make`:

```sh
cargo install reference-query   # the crate is reference-query; the binary is rq
```

## Everyday use

```sh
rq Widget                     # ranked definitions, best first
rq Widget app/models          # only under these directories
rq method save                # only this kind (or -k method)
rq Widget -x ruby             # only this language
rq Widget -a                  # every repo you've indexed, not just this one
rq Widget --show              # print the definition's source
rq Widget -o                  # open it in your editor
rq Widget -w                  # open it on GitHub, pinned to a pushed commit
rq --symbols app/widget.rb    # outline a file's definitions
rq Widget --explain           # why each result ranked where it did
```

`rq --help` lists every flag, and [docs/USAGE.md](docs/USAGE.md) explains them.
[docs/EDITORS.md](docs/EDITORS.md) covers choosing the editor, the VS Code
extension (Cmd-click Go to Definition), Neovim and an fzf picker.

## For agents and scripts

`-j/--json` prints an array and `-J/--ndjson` one object per line. Each result
says where the definition is and how sure rq is of it:

```sh
rq Widget --json                                 # root, file, line, end_line, confidence, …
rq Widget --show --json                          # locate and read in one call: adds body
rq save --anchor app/models/widget.rb:12 --json  # rank as if asked from that line
rq < names.txt                                   # one query per line, NDJSON answers
```

Pass `--anchor` whenever you know which file the question comes from: it's the
biggest ranking win you can give rq. For a list of names, pipe them in: rq then
opens the index once instead of once per name.

| Exit | Meaning |
| --- | --- |
| `0` | Found. Check `confidence`: a weak guess exits 0 too. |
| `1` | Nothing by that name in the index. It may still exist: a new file isn't seen until it's `git add`ed. |
| `2` | No answer yet: the index is still being built. Ask again. |
| `64` and up | An error. With `-j` or `-J`, stdout describes it as JSON. |

[docs/OUTPUT.md](docs/OUTPUT.md) is the full reference.

**Claude Code.** rq ships with a skill, so Claude reaches for it instead of
grepping the tree:

```
/plugin marketplace add dpep/claude
/plugin install code@dpep
```

[claude/INSTALL.md](claude/INSTALL.md) covers the alternatives.

## How good is it?

**Fast.** As of 2026-12-29, on an M2 MacBook Air with other work running:

| | |
|---|---|
| `rq Middleware` in rails, whole command | 6 ms |
| `rq usr` in rails, a short fuzzy query | 20 ms |
| `rq -a usr` over 28 repos, 211k definitions | 105 ms |
| `rq --index` on rails, from nothing | 0.34 s |

**Accurate.** Measured with 0.63.2 on pinned checkouts of real projects, including
rails, tokio and next.js. The 76% is a stress test: four in five of those queries are
abbreviations, typos or wildcards, such as `teflli` for `test_float_limits`.

| What rq was asked | Ranked first | In the top 10 |
|---|---|---|
| A symbol's full name (700 queries, Rust only) | 91% | 95% |
| Everything in the stress test (6,815 queries) | 76% | 90% |
| A name from a real call or import, most with several definitions (1,585) | 52% | 95% |
| The same, with `--anchor` | 93% | 99.7% |

[docs/RECALL.md](docs/RECALL.md) has the method and the breakdown by query type.

Ruby is parsed by [prism](https://github.com/ruby/prism), the rest by
[Tree-sitter](https://tree-sitter.github.io/).

## What it doesn't do

- **Find behaviour.** rq finds *names*. If you know what the code does but not
  what it's called, use text search (`rg`).
- **Trace code.** It indexes definitions only: no call graphs, references, type
  inference or inheritance.
- **List everything.** Fewer, better, ranked results are the goal, not
  completeness.

## Documentation

Using rq:

- [docs/USAGE.md](docs/USAGE.md) — queries, reading source, ranking, indexing, environment variables
- [docs/OUTPUT.md](docs/OUTPUT.md) — JSON fields, misses, exit codes, errors, batch mode
- [docs/EDITORS.md](docs/EDITORS.md) — opening results, VS Code, Neovim, fzf
- [CHANGELOG.md](CHANGELOG.md) — what changed in each release

Working on rq: [ARCHITECTURE](docs/ARCHITECTURE.md) (the design),
[DECISIONS](docs/DECISIONS.md) (what was tried, adopted and rejected, with the
numbers), [RECALL](docs/RECALL.md) (how ranking is measured) and
[ROADMAP](docs/ROADMAP.md) (what's next, and non-goals).

## License

[MIT](LICENSE.txt) © Daniel Pepper.
