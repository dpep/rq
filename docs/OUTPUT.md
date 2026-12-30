# Structured output

The reference for editors, scripts and AI agents that call `rq`.

`-j/--json` prints an array and `-J/--ndjson` one object per line. Every command
that prints output honors them, not just search; a command with a single result
prints one object. `-o/--open` and `-w/--web` hand off to an editor or browser
instead, so they refuse `--json` (exit 64).

- [Exit codes](#exit-codes)
- [Result fields](#result-fields)
- [`--show`](#--show)
- [Misses](#misses)
- [While the index is being built](#while-the-index-is-being-built)
- [Errors](#errors)
- [Batch mode](#batch-mode)
- [Other commands](#other-commands)

## Exit codes

Every code means one thing, so a script can branch on the number:

| Exit | Meaning |
| --- | --- |
| `0` | A match. For [other commands](#other-commands), it ran. |
| `1` | [No match](#misses). |
| `2` | [No answer yet](#misses): ask again. |
| `64` and up | [An error](#errors), which `kind` names. |

Every miss is non-zero, so `rq … && …` reads as "found something".

## Result fields

A search result, a `--show` result and a `--symbols` row share one shape. A field
that doesn't apply is **omitted**, never `null`.

| Field | Present | Meaning |
| --- | --- | --- |
| `name` | always | The symbol's name. |
| `kind` | always | `class`, `module`, `method`, `function`, `struct`, `enum`, `trait`, `constant`, `type`, `macro`, `variant` or `field`. |
| `language` | always | `ruby`, `rust`, `go`, `python`, `typescript` or `javascript`. |
| `file` | always | Path relative to `root`. |
| `root` | when rq knows a checkout for the repo (always for `--symbols`) | Absolute checkout root. Per result, because `-a` spans repos: join `root` and `file` to read it. |
| `line` | always | 1-based first line of the definition. |
| `end_line` | when known | Last line: `line..=end_line` is the whole definition. |
| `parent` | when nested | The enclosing scope, e.g. `ActiveRecord::Migration`. |
| `visibility` | when the language expresses one | `public`, `crate`, `private`, `protected` or `local` (a function nested in another). |
| `singleton` | when true | The definition belongs to the type itself, not its instances. [More below](#singleton). |
| `repo` | always | Repo identity: `github.com/org/repo`, or `local:/abs/path`. |
| `source` | search | `index`, or `live` when it came from a scan of files on disk. [More below](#live-results). |
| `confidence` | search | 0–1: match quality × how far it leads the runner-up. Near 1 means take it; about 0.5 means it's level with the next result, a coin flip. Below about 0.3 it's a guess, often a weak fuzzy match, and still exits 0: verify it. |
| `features` | search | The scoring signals that fired, strongest first. |
| `signature` | when the line is non-empty | The definition's first source line, trimmed. |
| `body` | `--show`, on each definition printed | The full `line..=end_line` source. |
| `not_shown` | `--show`, when not zero | How many other exact matches were left out, for a clearly better one or past `--limit`. |
| `declarations` | when more than one | How many places declare this name (a reopened nested module, `impl` blocks across files), folded into one result. |
| `also_in` | with `declarations` | `file:line` of the other declarations. |
| `total` | search | Matches the window was drawn from, before `--limit`. |
| `explain` | `--explain` | Feature name → score contribution, in whole points. |
| `query` | batch mode and `--show a,b`, on every row but a refusal | The stdin line or name this row answers; on a line that isn't UTF-8, its text with each invalid byte as `\u{FFFD}`. |
| `warming` | search, while the checkout's index is still being built | How far indexing got. [Fields below](#while-the-index-is-being-built). |

### `singleton`

`true` on a Ruby class method (`def self.x`, anything in `class << self`, a
`module_function`), a Python `@classmethod`/`@staticmethod`, a
TypeScript/JavaScript `static` member, and a Rust associated fn without `self`.
Constants never carry it, and Go has no such member. Text output says
`singleton method`.

### Live results

`"source": "live"` means no index pass has finished for this directory yet: one rq
doesn't track, or a repo asked with `--no-wait` before its first index (or after
`--drop`). The hit is real; only its ranking is provisional. In a repo it carries
`warming`, and its `confidence` is scaled as an index hit's is.

## `--show`

With `--json`, one match is an object and several are an array; `--ndjson` prints
one per line. Several names (`--show a,b`) take only `--ndjson`; `--json` is refused
(exit 64). [USAGE.md](USAGE.md#reading-the-source) says which definitions print.

- When rq prints the ranked list instead, its rows have no `body`.
- A match rq couldn't read, or that changed and couldn't be indexed again, counts in
  `not_shown`; only stderr says which file and why. With nothing else to print you
  get the list, without `body`.
- A definition declared in several places prints its best declaration, and `also_in`
  says where the others are.

## Misses

A miss is one `{"status": …, "query": …}` object instead of results:

| `status` | Exit | Meaning |
| --- | --- | --- |
| `no_match` | 1 | Nothing by that name in the index. |
| `scope_not_found` | 1 | Nothing in the scope you named; `found_in` says where the name does live. |
| `warming` | 2 | The index is incomplete; retry. |
| `interrupted` | 2 | Indexing was stopped (Ctrl-C) before it could answer; run again. |

**`no_match` is not proof it's absent.** rq indexes what git tracks, so a new file
isn't seen until it's `git add`ed or `rq --index` reads it, and definitions after a
syntax error can be lost (worst in TS/JS). Under `-a`, `incomplete` lists the roots
of checkouts that aren't fully indexed, which the miss can't speak for; a search in
one indexes it.

**`warming` comes mostly with `--no-wait` or a short `--wait`**, since otherwise a
cold repo blocks until it can answer. It carries:

- `warming`, as on a result: how far indexing got in the checkout holding the answer
  back. Under `-a` that may be another checkout being indexed, which its `hint` names.
- `provisional`, the matches so far, when something matched but a file not read yet
  could hold a better match.

Two other cases answer `warming`:

- **Right after an edit**, while rq reads the change. On a complete checkout its `read`
  equals `of`.
- **Outside git**, when a live scan ran out of time. `read` is the files it parsed, and
  `hint` names `rq --index`.

**`--symbols`** answers `{"status": "no_match"}` for a file with no definitions, plus
`"reason": "minified"` when the file is [minified](USAGE.md#minified-files).

## While the index is being built

A result from an incomplete checkout carries `warming`:

| Field | Meaning |
| --- | --- |
| `read` | Files the index holds. |
| `of` | Files the tree spans. Omitted outside git, where nothing counts the tree. |
| `interrupted` | Whether nothing is indexing it. |
| `phase` | What a live pass is doing: `reading` or `finishing`. Omitted when no pass reports one, such as an older rq's. |
| `phase_secs` | How many whole seconds it has been in that phase. Omitted with `phase`. |
| `hint` | What to run. |

- **`of`** counts what git tracks, less a sparse checkout's files outside its cone,
  plus anything else the index holds.
- **`finishing`** means rebuilding the name index and reading commit times. `read`
  stands still for a while; the pass isn't stuck.
- **`confidence`** is scaled by `read / of`, because a better match may be in a file not
  read yet. That applies to every result from the checkout, `live` ones too, so they
  compare. Without `of`, it is 0.

**When a partial index answers.** A match answers only when no file left to read could
beat it on its name. That is either:

- an exact match in the capitals you typed, or
- any exact or prefix match, once every file containing the name has been read.

It still carries `warming`, since another definition of the name may not be indexed
yet. Any other match comes back as [`provisional`](#misses), in a `warming` miss.

**Under `-a`**, what counts is whether a retry would read more:

- **A checkout nothing is indexing** answers from what it holds, with
  `warming.interrupted` and the `rq --index <root>` that would finish it.
- **A checkout another process is indexing** makes the search wait. Until it's done, it
  holds back every match but an exact one in your capitals, even a match from a
  complete checkout. The search stops waiting once that process has written nothing for
  5 seconds.

## Errors

When a run fails under `--json`/`--ndjson` — a bad flag or value, an empty query, an
index that can't be opened, a `--symbols` file that doesn't exist — stdout carries
one object instead of results:

```json
{ "error": "rq: unknown --kind \"widget\" (class, module, method, function, struct, enum, trait, constant, type, macro, variant, field)", "kind": "usage", "code": 64 }
```

`kind` is stable, and `code` is the exit code. The message also goes to stderr. Codes
come from `sysexits(3)`, so none is ever mistaken for a miss or a retry:

| `kind` | Exit | Meaning |
| --- | --- | --- |
| `usage` | 64 | The command line is wrong: an unknown or conflicting flag, a bad value, an empty query. Fix the command; it won't succeed on retry. |
| `not_found` | 66 | A file or directory the command names doesn't exist (`--symbols`, a search's PATH), or a directory `--index` names can't be read. |
| `no_remote`, `launch` | 69 | Nothing to hand off to: `-w` on a repo with no git host, or an editor or browser that won't start. |
| `internal` | 70 | rq couldn't render its own output — a bug. |
| `database`, `index` | 74 | The index can't be opened, read or written. |
| `busy` | 75 | Another rq is at work on what this one would change: `--drop` of a checkout a live `--index` or background warm is filling (the message names its pid; retry once it finishes), or an `--index` whose checkout a drop removed part-way (run it again). |

A command line rq can't parse at all (`--bogus`) answers in JSON only when it also
passes `-j` or `-J`, even with queries piped on stdin: until it parses, rq can't tell
a batch from a single query.

## Batch mode

Pipe queries on stdin, one per line, and rq answers each as NDJSON; no flag needed.
It resolves the repo and opens the index once instead of per query, which on a large
repo is most of what a lookup costs:

```sh
printf 'HashWithIndifferentAccess\nNoSuchThing\n' | rq -l 1
```

```json
{"query":"HashWithIndifferentAccess","name":"HashWithIndifferentAccess","kind":"class",…}
{"query":"NoSuchThing","status":"no_match"}
```

**Reading the rows.** Key them on `query`, not on line position: blank lines are
skipped, and each query answers with up to `--limit` rows (default 10). A miss row
carries its own `status`.

**Timing.** Each line is answered as it arrives, so a caller can hold the pipe open
and ask one name at a time. A cold repo is indexed up front, within the `--wait`
budget, before the first answer. A line that arrives after the pipe sat idle (an edit
made between questions) first takes in what changed in the worktree; lines piped
together are answered against one look.

**Exit code.** The run exits `0` if any query matched, so read each row's `status`
(and a hit's `warming`), not the exit code: other rows may still be misses or
`warming`. Only when none matched is it non-zero, with the code a caller can act on
most — an error's, else `2` if any row was `warming`, else `1`. Piped stdin with no
queries on it prints nothing on stdout and exits `1`.

**Errors** are NDJSON rows too.

- A line that isn't UTF-8 gets a `usage` error row carrying its `query`, stderr names
  its line number, and the batch goes on.
- A bad value (`-k widget`) refuses the whole batch with one error row, as do `--json`
  and `--show`/`--open`/`--web` (exit 64) and an index that can't be opened (exit 74).
  A refusal is the only row and carries no `query`: no line was answered.

## Other commands

These exit `0` whenever they ran, including when there's nothing to report: an empty
`--status`, `--storage` or `--usage`, an `--index` that found nothing new, or a
`--drop` of a repo that isn't indexed. They exit non-zero only with an
[error code](#errors).

### `--status`

One row per checkout. Worktrees and clones of one remote share a `repo`, and each has
its own `root`.

| Field | Meaning |
| --- | --- |
| `repo`, `root` | The repo identity and the checkout. |
| `status` | `complete`; `warming` while the index is partial — a first index still running (even before it has written a file), or a pass cut short that the next query continues; or `unindexed` for a checkout rq knows but holds nothing for, such as a repo's other worktrees after an upgrade, until a search there indexes it. |
| `files`, `symbols` | What the checkout holds so far. |
| `of`, `phase`, `phase_secs` | On a partial checkout, as in a result's [`warming`](#while-the-index-is-being-built). |
| `interrupted` | On a partial checkout: `true` when nothing is filling it (an indexer killed part-way, an `rq --index <subdir>`, an upgrade's re-read no search has started; the text row names the `rq --index` that finishes it), `false` while a pass is. |

### `--index`

`files_added` and `symbols_added` are what this run parsed, beside the checkout's
totals (`files`, `symbols`), `repo` and `root`. `scope` is `full`, or `subtree` with
`--path`. A file whose content a sibling checkout already stored isn't parsed again and
counts in neither, so a new worktree often adds nothing.

### `--drop`

What it removed: `repo`, `root` for a checkout, and `files` and `symbols` as `--status`
counted them, summed over the checkouts for a repo. `dropped` is `false` when there was
nothing to drop; `repo` is an identity even then.

### `--storage`

The index file, read in one snapshot with its background cleanup:

| Field | Meaning |
| --- | --- |
| `file` | The one in use: beside a newer rq's, this rq's own. |
| `bytes` | Its pages, as SQLite counts them. |
| `free_bytes` | Those free inside it. |
| `cleanup.checked_at` | When the cleanup last measured; a new index is stamped at creation. |
| `cleanup.ran_at`, `cleanup.reclaimed_bytes` | Its last pass that gave space back. |
| `cleanup.skipped` | Why its last pass left the free pages: `no_room`, `busy` or `failed`. |
| `cleanup.retry_at` | After `busy`, when it looks again. |
| `cleanup.error` | After `failed`, what went wrong. |

Each `cleanup` field is absent until it applies.

### `--usage`

One row per day, caller and flags. [USAGE.md](USAGE.md#usage-counts) says how calls are
named and counted.

| Field | Meaning |
| --- | --- |
| `day`, `source`, `flags` | The day, the caller, and the command and flags. |
| `searches` | Calls. |
| `misses`, `warming` | How many found nothing, and how many had no answer yet. |
| `on_complete` | How many ran against a fully indexed repo. |
| `live` | How many a live scan answered. |
