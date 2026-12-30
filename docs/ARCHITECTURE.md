# rq architecture

This is the design rq is built to, and the contract the code keeps: a change
to the design changes this document in the same commit.
[ROADMAP.md](ROADMAP.md) tracks what ships in which phase.

## Core principle

`rq` is a **navigation engine**. It optimizes for reaching the one result a
developer most likely wants, fast — not for enumerating every match. Three
ranked priorities resolve every design tension:

1. relevance over completeness
2. navigation over discovery
3. speed over exhaustiveness

The latency target is **< 50 ms perceived** for index-backed results in one
repo (`--all-repos` pays for the wider question, ~100 ms on a 28-repo index,
D68), then
*progressive improvement across calls*: a search answers from what is indexed
and never waits to finish the index; warming carries on behind the answer, and
the next search sees more. One limit on "answer now": a guess a half-built
index can't yet stand behind is held back until it settles (D52) rather than
printed and corrected. Everything below assumes the index may be partial.

## Implementation language

Rust. The latency target effectively requires a compiled language with
near-zero startup cost; Rust also has first-class bindings to the parsers rq
extracts with (Tree-sitter, and Ruby's own prism) and
ships as a single static binary (the `rg`/`fd`/`fzf` feel we are matching). A
scripting-language runtime's startup alone would consume the whole 50 ms
budget.

## The common symbol model

Every language plugin emits the same shape. The core never sees a
language-specific concept.

```text
Symbol {
  repository   # which repo it belongs to
  language     # ruby, go, ts, ...
  name         # RefundProcessor, perform, User
  kind         # class | module | method | function | struct | enum | trait | constant | type | macro | variant | field
  file         # root-relative path
  line         # 1-based
  parent       # enclosing symbol (cheap nesting, NOT a call graph)
}
```

`parent` records lexical nesting only (`Foo::Bar#baz`). It is **not** reference
tracking or inheritance — those are explicit non-goals for the MVP.

## Repository identity — two levels

Identity answers two different questions, so it is modeled at two levels
(DECISIONS D50):

- **Logical project** — `github.com/org/repo` (from the upstream remote) or
  `local:/abs/path` fallback. The `repo` every result names, the unit `-a`
  spans, and the unit file versions and the name index are stored under: every
  worktree, clone and detached checkout of one remote shares them.
- **Local checkout** — a canonical root path. **The index unit**: each checkout
  maps its paths to the versions it holds, and owns its coverage, its caches
  (indexed HEAD, edited files, warm lock and verdict, branch files) and its
  git-aware ranking. A search is scoped to the checkout it runs in, so two
  worktrees on different branches each answer from their own files. A checkout
  whose path no longer exists is pruned, with the versions only it held, before
  anything reads checkouts other than the one asked from: `-a`, `--status` and
  every index pass (a stat per checkout). A repository whose last checkout goes
  goes with it, name index and all.

The system is designed for **many** repositories and millions of symbols from
day one. It never assumes a single repository.

## Module layout

Language-agnostic core; language specifics quarantined under `lang/`.

```text
src/
  cli/        # `rq <query>` default command, arg parsing, output
    query.rs  # one search: what's asked, the steps from answer to exit
    wait.rs   # waiting on an index still being filled, and when it may answer
    fresh.rs  # whether what the index says is still true of the disk
  core/       # symbol model, repository identity, scoring — NO language specifics
  store/      # SQLite schema, migrations, queries (WAL mode)
  index/      # walker, incremental indexer, coverage tracking
  search/     # staged pipeline, scorer, --explain
  lang/       # language plugins: ruby (prism), rust, go, python, typescript (Tree-sitter)
    ruby/     # the first plugin
    rust/     # what rq dogfoods on its own source
```

A `LanguagePlugin` trait is the only seam languages plug into:

```rust
trait LanguagePlugin {
    fn extensions(&self) -> &[&str];
    fn extract(&self, source: &str) -> Vec<Symbol>;
    fn family(&self) -> &'static str; // languages that can refer to each other
    // where a name the file imports is defined: (file, name) per hop
    fn resolve_import(&self, root: &Path, file: &str, line: usize, name: &str)
        -> Vec<ImportTarget>;
}
```

A registry maps file extension → plugin. Adding Java/C# is a new
plugin. A plugin picks its own parser: Tree-sitter for most, prism — Ruby's
own parser, faster and better at recovering from a syntax error — for Ruby
(D70). The one shared thing a language may extend is the `core::Kind`
vocabulary — Rust added `struct`/`enum`/`trait`, then `type`/`macro`/`variant`, and
`field` came to four languages at once (D48) — which generalizes the model
rather than leaking a language into `index`/`search`/scoring.

## SQLite schema

WAL mode is mandatory — the background indexer writes while searches read.
Reads go through a memory map (D8), so each connection's page cache is a small
4 MB, holding mostly a writer's pages.

The planner has no statistics, on purpose (D81): a query's plan depends on its text
alone, so one that seeks in a test seeks everywhere. Don't run `ANALYZE` or
`PRAGMA optimize`; where the planner's own order is wrong, a `CROSS JOIN` fixes it.

```sql
PRAGMA journal_mode = WAL;

-- a logical project
repositories (
  id INTEGER PRIMARY KEY,
  identity TEXT UNIQUE NOT NULL,     -- github.com/org/repo | local:/abs/path
  default_branch TEXT,
  created_at INTEGER, updated_at INTEGER
);

-- a local checkout of a repository (a clone, worktree or detached tree):
-- the index unit
checkouts (
  id INTEGER PRIMARY KEY,
  repository_id INTEGER NOT NULL REFERENCES repositories(id),
  root_path TEXT NOT NULL UNIQUE,    -- canonical
  current_branch TEXT
);
-- a repository's delete looks its checkouts up: every foreign key's child
-- column is indexed, or each deleted row scans the child table
CREATE INDEX idx_checkouts_repo ON checkouts(repository_id);

-- a file version: a path's content in a repo, stored once however many
-- checkouts hold it. The path is part of the key because extraction reads it
-- (plugin by extension, `.d.ts` stubs). A requeue migration marks hashes
-- stale per version (`'stale:' || content_hash`) rather than blanking them.
files (
  id INTEGER PRIMARY KEY,
  repository_id INTEGER NOT NULL REFERENCES repositories(id),
  path TEXT NOT NULL,                -- root-relative
  language TEXT,
  content_hash TEXT NOT NULL,
  generated INTEGER NOT NULL DEFAULT 0, -- header declares it generated (v19)
  UNIQUE(repository_id, path, content_hash)
);

-- which version each checkout holds at each path (v23). A version no row
-- maps is deleted in the transaction that let go of it: nothing to collect.
checkout_files (
  checkout_id INTEGER NOT NULL REFERENCES checkouts(id),
  path TEXT NOT NULL,
  file_id INTEGER NOT NULL REFERENCES files(id),
  mtime INTEGER,                     -- unix *nanoseconds* (racy-edit protection)
  git_ts INTEGER,                    -- last commit touching the path, on this
                                     -- checkout's history
  PRIMARY KEY (checkout_id, path)
) WITHOUT ROWID;
-- the search join: covering, so a candidate row costs one seek
CREATE INDEX idx_checkout_files_file ON checkout_files(file_id, checkout_id, mtime, git_ts);

symbols (
  id INTEGER PRIMARY KEY,
  repository_id INTEGER NOT NULL REFERENCES repositories(id),
  file_id INTEGER NOT NULL REFERENCES files(id),
  name TEXT NOT NULL,
  name_lower TEXT NOT NULL,          -- prefix / ranking
  kind TEXT NOT NULL,                -- class|module|method|function|struct|enum|trait|constant|type|macro|variant|field
  language TEXT NOT NULL,
  line INTEGER NOT NULL,
  end_line INTEGER,                  -- 1-based last line of the definition body
                                     -- (NULL for rows indexed before v4)
  parent TEXT,                       -- enclosing symbol's qualified NAME
                                     -- (lexical nesting only), e.g. Foo::Bar
  visibility TEXT,                   -- public|crate|private|protected|local;
                                     -- NULL when unknown (pre-v9 rows
                                     -- backfill lazily)
  stub INTEGER NOT NULL DEFAULT 0,   -- declares what is defined elsewhere
                                     -- (a .d.ts entry, an overload signature)
  singleton INTEGER NOT NULL DEFAULT 0 -- the type's own member, not its
                                     -- instances' (a class method, a static
                                     -- member; v24, D55)
);
-- exact and prefix recall: every name query is scoped by repository, even
-- unscoped (`-a`) ones, which seek it once per repo through `repositories`
-- (also serves the per-repo counts the old repository_id index did). The
-- trigram FTS table and the name_lower-only index went in v18 (D26).
CREATE INDEX idx_symbols_repo_name ON symbols(repository_id, name_lower);

-- the name index (NAME_INDEX.md, D23): each repo's distinct symbol names
-- (kind 0) and file paths (kind 1, signed by their stem) as 40-byte
-- signatures, in append-order chunks of up to 512 — over every version any
-- checkout holds, a screen whose fetches join the searching checkout's map
name_sigs (
  repository_id INTEGER NOT NULL,
  kind INTEGER NOT NULL,
  chunk INTEGER NOT NULL,
  n INTEGER NOT NULL,                -- keys in the chunk
  sigs BLOB NOT NULL,                -- n signatures, back to back
  keys BLOB NOT NULL,                -- n end offsets (u32), then the keys' bytes
  PRIMARY KEY (repository_id, kind, chunk)
);

-- a repo's name index is read only while current: built under this format
-- (score::NAME_INDEX_FORMAT) and maintained since. Missing or another format
-- is rebuilt before recall reads it; -1 while a cold pass suspends it (built
-- then holds the pass's pid: recall rebuilds one whose pass has died).
name_index (
  repository_id INTEGER PRIMARY KEY,
  format INTEGER NOT NULL,
  built INTEGER NOT NULL             -- keys the last rebuild wrote
);

-- partial-indexing state, per checkout (or directory scope)
coverage (
  id INTEGER PRIMARY KEY,
  checkout_id INTEGER NOT NULL REFERENCES checkouts(id),
  scope TEXT NOT NULL DEFAULT 'full',   -- 'full' or a directory prefix
  files_seen INTEGER, files_indexed INTEGER,
  status TEXT NOT NULL,                  -- warming | complete (no row: no pass has finished)
  last_indexed_at INTEGER,
  UNIQUE(checkout_id, scope)
);

-- cumulative usage counters, read by `--usage`, never by ranking.
usage_daily (
  day TEXT NOT NULL,                -- local date, YYYY-MM-DD
  source TEXT NOT NULL,
  flags TEXT NOT NULL,
  searches INTEGER NOT NULL,
  misses INTEGER NOT NULL,          -- answered nothing, against a ready index
  warming INTEGER NOT NULL,         -- answered nothing because it wasn't ready
  on_complete INTEGER NOT NULL,     -- ran against a fully indexed repo
  live INTEGER NOT NULL,            -- answered from a live scan, not the index
  PRIMARY KEY (day, source, flags)
);

-- small key/value store, per checkout: indexed HEAD, warm lock, warm
-- verdict, branch-file cache, the passes running over it and the files its
-- tree spans (D52), and the files the index holds as uncommitted
-- edits (by checkout id where a pass writes them, by root where a search
-- reads them before any pass registered the checkout); and for the database,
-- the rq versions that created it and wrote its schema (`created_by`,
-- `schema_by`), what its background cleanup last did (`cleanup:*`, D65), and
-- the highest checkout and repository id dropped (`retired_id:*`, D64)
meta ( key TEXT PRIMARY KEY, value TEXT NOT NULL );
```

Decisions worth calling out:

- **A database rq can't use is set aside and rebuilt, or kept for a newer rq**
  (D51). Opening sorts failures three ways: damaged or a failed upgrade moves
  the file to `<name>.broken-<time>` (one kept) and starts fresh, with one
  stderr line; a newer rq's database is left alone and this rq uses
  `<stem>.v<version>.<ext>` beside it; busy, disk full and permissions are
  reported as before. A `<db>.lock` flock, shared while opening and exclusive
  while moving, makes exactly one process move a broken file.
- **The name index** holds, per repo, a signature for every distinct symbol
  name and file stem across every checkout's versions: which characters it has and which pairs of them a query
  could step across under `align`'s rules. Fuzzy recall screens every
  signature, verifies the survivors with the scorer's own match chain, and
  fetches rows only for the names it accepts, so its candidates are exactly
  what `score` would take from any row of the searching checkout (NAME_INDEX.md,
  D23, D50): a name only another checkout defines screens in and fetches
  nothing. The default
  since D24 fixed the ranking weaknesses complete recall exposed, and the only
  fuzzy recall since D26 removed the trigram FTS nets it replaced. A repo whose
  index is missing or from another format is rebuilt before recall reads it,
  and one suspended by a live cold pass is verified from its rows (D25), as is one
  whose rebuild finds another writer holding the lock past the busy timeout
  (D26).
- **`content_hash`** detects staleness so partial/old indexes don't silently
  point at moved lines, and keys a version: a file whose `(path, hash)` the repo
  already holds is mapped, not parsed (D50).
- **An extraction change re-extracts by migration.** When a plugin starts
  emitting something new, a schema step clears the language's `mtime` and
  `content_hash` so neither skip keeps the old rows (the hash to `''`, not
  NULL, which the write path can't read), and demotes its repos' coverage to
  `warming` so the next search sweeps them. Since v23 a version's hash is part
  of its key, so a requeue marks it stale per version (`'stale:' || hash`)
  rather than blanking it, and demotes checkouts' coverage. v14 did this for the Go, Python and
  TS/JS constants, v19's re-read of every file (for the `generated` flag)
  also picked up Rust's variants, aliases, macros and macro-body items, and v20
  re-reads Go, Python and TS/JS for their types, variants and nested defs, and v21
  re-reads TS/JS for ambient declarations and overload signatures and Python
  for its local classes, v22 re-reads every language but Ruby for fields,
  v24 every language but Go for `singleton`, and v25 TS/JS for `export
  let` and CommonJS member assignments, and v26 TS/JS for the visibility a
  CommonJS export of a local (`exports.x = x`) gives it, and v27 TS/JS
  for minified bundles, held without definitions (D67), and v28 every
  file without definitions plus Ruby, Rust, Python and Go for that rule's
  final form, and v30 Ruby for prism's extraction (D70), and v31 TS/JS for
  tree-sitter 0.26's parse (D69), and v32 Ruby for where a heredoc ends
  (D83). Users upgrade and the symbols appear, with no `--drop`. Old
  symbols stay readable until each file is rewritten; meanwhile the checkout
  reads `warming` with `read` equal to `of`, since a stale file still counts as
  held.
- **`coverage`** lets search know its own confidence and decide whether to
  append a live-scan tail. It is per checkout: a new worktree of an indexed
  repo is `warming` until its own pass completes.
- **A miss and a not-yet are counted apart.** rq already separates them in its
  exit codes (1 = absent, 2 = index still warming); netting them into one
  number would overstate how often it truly finds nothing, and the two call for
  opposite responses — index more, versus the symbol isn't there.
- **`usage_daily` is observability, not ranking input.** Nothing reads it
  back into scoring, so counting a search can never move a result. Counters
  are incremented on write rather than kept as a raw log: the question "how
  much is rq used, and by whom" needs a total, and a bounded log can only give
  a ceiling.
- **Counted after the answer.** A search's usage write runs once its results
  are printed, so a slow write never delays them (DECISIONS D13). `--open`
  and `--web` count before they fork, since `--open` `exec`s. A
  command (`--symbols`, `--status`, …) counts after it has run, as a row whose
  flags lead with its name; `--completions` counts only in an index that
  already exists, so printing a script never creates one. `source` is the
  caller: `RQ_CALLER` when set, else a guess from the environment
  (`src/origin.rs`).

## Indexing model

Indexing is **decoupled** from search — a background worker parses and writes;
search only reads.

- **One core, two entry points** — explicit (`index_under`, unbounded) and
  opportunistic (`index_budgeted`, time-bounded) both call `run_index`, which
  differs only by parameters (active files, subtrees, deadline): one
  enumeration (an explicit index walks the tree on every core) streams
  candidates to parse workers, whose results are written in
  batches as they arrive — never collect-then-parse, so a pass cut short
  still keeps what it wrote; a cancelled one leaves the parsed backlog the
  writer hadn't reached to the next pass, so stopping is prompt.
- **Incremental** — a cheap `mtime` match short-circuits before any read; the
  content `hash` then guards the write. One walk (`walk`: `.gitignore`,
  `.ignore`, git's excludes, hidden entries skipped, symlinks not followed)
  decides what any pass reads. An explicit index enumerates with it; a warm
  lists with `git ls-files --recurse-submodules` and keeps what that walk
  reaches (`walk_reaches`, which descends only into directories holding a
  listed file), as does the moved-detector for dirty files. So a tracked file
  matching an ignore rule — vendored or compiled code, usually — is out for
  both (D62). A name git spells differently from the disk where the filesystem
  folds case or Unicode normalization is matched by the file it names (device
  and inode) and held under the walk's spelling. Every enumeration also asks
  `index_key` (a source file below the root, named in UTF-8) and `on_disk` (one `lstat`: a regular file,
  absent, or unknown on an I/O error), and the indexed set is the same
  whichever pass finishes. A symlink, FIFO or device is never read; an error
  is never taken for a delete.
  Untracked files are in a checkout's index too: an explicit index walks the
  disk and reads them, and a warm, which can't list them cheaply, re-reads the
  ones the index holds while they're still on disk rather than reconciling
  them away (D53).
- **Minified sources are held, not parsed** — `parse_file` holds a source of
  16 KB or more whose lines average over 200 bytes and over 10 names each
  outside string and number literals: path, hash and `generated` flag
  recorded, no definitions (D67). It
  reads bytes and lines, so it runs ahead of every plugin, and `--symbols`
  reports such a file's miss with `reason: minified`.
- **Parallel parse, batched write** — parsing (the expensive step)
  fans out across CPUs; the parsed files are written in **one** transaction (one
  `fsync` per batch, not per file). Writes stay serialized; parsing doesn't.
  A pass over a cold repo — one no checkout holds a version of yet — (explicit
  or a first search's warm) suspends the name index and rebuilds it at the end,
  before coverage is recorded, and
  meanwhile fuzzy recall verifies the repo's committed names directly. Every other write appends the names and files new to the repo in
  the transaction that writes them, and every pass ends by rebuilding an index
  that is missing, from another format, or holding a quarter more keys than its
  last rebuild wrote.
- **Shared across checkouts** — a pass loads the repo's `(path, hash)` set up
  front; a worker that hashes a file to one of them skips the parse, and the
  write maps the checkout's path to the stored version. A second worktree costs
  a read and a hash per file plus parses of what differs: rails, a same-commit
  worktree 120 ms against 340 cold, one 300 commits away 260 ms (D50). The
  version a path stops using is deleted once no checkout maps it.
- **Opportunistic + time-bounded** (`index_budgeted`) — the first query warms the
  index without blocking on a full walk: a small inline budget indexes the active
  (branch) files first and answers, then the deferred pass warms more per query
  until a full sweep marks coverage `complete` (reconciling deletions + capturing
  commit times). Explicit `rq --index` is the same path, unbounded.
- **Block-until-answered (cold start)** — the time-boxed warm exists so a query
  never hangs, but on a *huge, cold* repo it can expire before the symbol is
  indexed, turning a real hit into a false "no matches". Correctness beats the
  first query's latency (and once warm the repo answers fast), so a query against
  a genuinely warming repo keeps indexing until the answer appears or the sweep
  completes — for humans **and** programs alike. Small/medium repos finish inside
  the normal budget and are unaffected; only a large cold repo waits, once.
  - **Humans** (a TTY, plain text) also get a one-line "indexing…" progress
    heads-up on stderr after ~500 ms and a graceful **Ctrl-C** (a `SIGINT` handler
    over `libc`, installed only on this path) that aborts and prints the best
    partial results if it can within half a second, and is killed if not (D82). Interactive waits are unbounded — Ctrl-C is the escape —
    unless `--wait` names a bound.
  - **Programs** (`--json`/`--ndjson` or any pipe) block silently, bounded by a
    wait budget (`RQ_WAIT_BUDGET_MS`, default 1 min; `0` = non-blocking) since
    there's no one to interrupt. **`--wait <dur>`** (`50ms`/`2s`/`1m`/bare seconds)
    overrides that budget per-call, for humans and programs alike. A caller that prefers *fail-fast over
    block-until-answered* passes **`--no-wait`** (shorthand for `--wait 0`): it
    answers from the committed index immediately — never blocking, and skipping
    the in-process warm so a query issued mid-rebuild neither waits on nor contends
    with the writer — while leftover warming still detaches to a background child.
    A `--no-wait` miss on an incomplete index still reports `warming` (exit 2).
  - The poll that watches the warming index re-queries every `POLL_INTERVAL`
    (100 ms) — coarse enough that these read transactions don't steal CPU or
    read-lock churn from the active writer, fine enough that an early answer or a
    completed sweep surfaces within a frame. Once the warm has read every file
    holding the name (`query_names`) and a poll finds no literal match here, it stops
    re-querying until the warm ends: what's left unread holds only fuzzy and
    path matches, which wait for a complete index anyway (D52). Before the
    demand walk ends, only an exact match in the capitals typed can answer, so a
    query whose name has none stops re-querying until it does. Either event
    also interrupts a poll already in flight, which on a cold pass's suspended
    name index can outlast both by seconds.
  - A miss distinguishes **definitive** (index `complete` → exit 1) from
    **indeterminate** (still `warming`, e.g. the wait budget was hit on a huge
    repo → exit 2 + a one-line stderr note), so a caller isn't misled into
    treating "not yet" as "absent". Both are non-zero, so `rq … && …` is
    unchanged. Committed batches persist, so a re-run resumes.
  - `index_budgeted_cancellable` carries the abort flag (Ctrl-C, a wait timeout,
    or an early answer) down into the walk so the pass stops promptly without
    losing committed work.
- **Discovery vs tracking** — a *git work tree* is auto-discovered (a stray query
  may warm it); a *non-git* dir is only indexed when asked (`rq --index`), after
  which it's **tracked** (has coverage) and treated like any repo. Git-ness gates
  auto-discovery and branch-awareness; tracking gates the current-repo boost and
  self-healing warm.
- **Prioritized** — active (branch) files first, so the working set is indexed
  and kept fresh ahead of the rest of the repo. A search's warm then parses the
  files that contain the query's leaf name (a read-and-substring pass,
  uncapped, several times cheaper than parsing), because an exact or prefix
  match — the only answer a warming search accepts — must live in one. The
  substring test skips word joiners on both sides and ignores case
  (`may_hold_name`), since ranking calls `parse_file` an exact `ParseFile`; a
  constructor call (`Widget.new`) also reads files naming its owner
  (`query_names`), since `initialize` needn't say `new`. Then
  everything else in walk order, files whose name resembles the query first.
  Parsed files commit at least every 50 ms, since a warming search only sees
  committed rows. See D11 for why this is two tiers rather than a priority heap.
- **Coverage-aware** — every walk updates `coverage` (`warming` until a full
  sweep completes, then `complete`). A subtree index (`--index --path`) is a
  *seed*, not a fence: it gets the named files in first and leaves coverage
  `warming`, so normal warming continues over the rest of the repo through use.
- **Git off the hot path** — `is_git_repo` is native (walk up for `.git`),
  HEAD, branch and trunk are read from the git dir (a linked worktree's `.git`
  file is followed to its own dir and `commondir`), identity is cached by
  checkout root, and the `git log` for commit-time recency
  runs only when a sweep actually (re)indexed something; on a first index it
  runs on its own thread alongside the parse. The one remaining
  per-search question — has the worktree moved since it was indexed? — forks
  `git status`, which grows with the worktree; a hit hands it to the detached
  warm child rather than wait on it, so a hit on an indexed repo forks no `git`.
  A miss still asks inline, since its exit code (absent vs. still warming)
  depends on the answer. "Moved" means a new HEAD or a dirty source file whose
  mtime differs from the indexed one — dirty-but-indexed is unchanged. The
  index also remembers which files it took in as edits (the dirty set at each
  check and at the end of a sweep, plus any file revalidated singly), and checks
  those too: a discarded edit (`git checkout -- f`) is clean, so status no
  longer names it, yet the index still holds the edit until it's reindexed.
  Where git can't speak for the tree — outside git, or before a first commit
  with nothing staged — the question is answered by walking the tree and
  comparing paths and mtimes with the index, leaving out a file no pass could
  open (it would read as moved forever); the walk runs in parallel, since its
  stats are a miss's whole cost. A child or a miss that finds nothing moved
  records the verdict with a git-state stamp (HEAD commit + `.git/index`
  mtime), and for 10 s (`RQ_WARM_RECHECK_MS`) a hit whose stamp still matches
  skips the spawn too. Staging, commits, checkouts and pulls change the stamp;
  an unstaged edit doesn't, so it waits out the window (D16). Outside git the
  stamp is the root alone, so any change waits it out — on a hit only; a miss
  always checks.
- **Language-isolated** — the indexer is blind to language; plugins emit the
  common symbol model.

Parsing is the expensive step and is kept **off the search critical
path**: the inline warm is time-boxed, and the bulk of extraction persists for
the *next* query rather than blocking the current one.

## Search / ranking pipeline

The budget for a first answer is 50 ms, for a search in one repo; `-a` asks a wider
question and can take longer (D68). A search in a 2,000-definition library, in
process, takes 0.3 ms at p50 and 1.2 ms at p95 (2026-12-29, M2 MacBook Air with
other work running).

Staged, early-exit on confidence:

| Layer | What | Notes |
| ----- | ---- | ----- |
| 0 | parse query | case, separators, looks-like-a-path? |
| 1 | exact / prefix symbol | indexed `name_lower`; fastest, highest confidence |
| 2 | fuzzy symbol | the name index's exact candidate set (D23) → abbreviation-aware scorer; an fst over names was slower (D21), and the trigram FTS nets it replaced are gone (D26) |
| 3 | path / filename | |
| 4 | live scan | bounded, when coverage is low |
| 5 | opportunistic extraction | parse newly-seen files, persist for next time |

**Confidence gate:** a strong exact match in the current repo returns
immediately and stops the pipeline. Otherwise layers 1–3 answer, a bounded live
scan fills in when coverage is low, and layer 5's extraction improves the next
query.

### Scoring — simple, additive, explainable

Ranking is an additive sum of named features so `--explain` can print exactly
why a result ranked where it did:

- **match quality** — exact > prefix > camel-hump abbreviation > subsequence
  A query may leave out the word joiners `_`, `-` and `.` and still match
  exactly, 50 behind the spelled-out name (`separators`). Any other character is
  part of the name, so `save` is a prefix of `save!`, not an exact match (D19).
  A fuzzy query that begins with a sigil (`_dshrz`) favours the names that
  begin with it: it scores, but never decides what matches (D24)
- **case** — a query carrying any uppercase rewards the candidate spelled the
  same way, so `Symbol` finds the type rather than a `symbol` method that
  matches case-insensitively. An all-lowercase query is how people type
  casually, so it stays case-agnostic and neither spelling is favoured. Large
  enough to outweigh `recency`, or which of two same-named symbols won would
  come down to file mtimes
- **kind weight** — tunable (e.g. class/module slightly above method)
- **definition shape** — `kind`, `extent` (log of body lines), `path`, `depth`
  (nesting past two levels) and `private` pick among names that answer the
  query about equally well. Each is scaled by the match quality, so they keep
  full weight between two exact matches and shrink to about a third on a fuzzy
  one, where they used to outweigh the name itself (D24)
- **top level** — for an unqualified query, a type with no enclosing scope earns
  10 (`top_level`) when a type of the same name is nested somewhere among the
  results, so `Account` answers the top-level model before a
  `Billing::Providers::Account` that `depth` leaves tied with it (D43). With an
  owner typed, the member of that owner earns 40 when an owner that only ends in
  it has a member of the same name: `Account#open?` over `Admin::Account`'s (D76).
  In a language that records whole namespaces it also makes up what `recency` and
  `branch` give the others, so an edit doesn't change which one a name means. Asked
  from inside `module Admin`, `Account` is `Admin`'s, and that one earns it instead
- **test path** — a definition under `test/`, `spec/` and the like, or in a
  `_test`/`_spec` file, takes −400 on a literal match, enough to cross from exact
  to prefix. A fuzzy or typo match gives up 0.4 × its name evidence instead, so a
  test definition that reads as the query clearly better still outranks a weak
  match elsewhere (D24)
- **generated** — a file whose header declares it generated (`Code generated …
  DO NOT EDIT`, `@generated`, read at index time into `files.generated`) takes
  the test penalty, under its own name: secondary code the same way (D28)
- **example path** — so does a definition under an example, demo or docs app
  (`examples/`, `example/`, `_examples/`, `demo/`, `demos/`, `docs/`,
  `dev-docs/`; not `doc/`, often a library's own package) — `example_path` (D29).
  None of the three applies in the `--anchor`'s own file: asked from inside a
  test, that file's definitions are the context (D31). Nor to a definition in
  the anchor's own tree, the innermost test or example directory holding it and
  one level below (`examples/blog/`, `test/e2e/`), unless it is private and
  outside its language's private scope as the plugin declares it: its own file
  for TS/JS, its directory otherwise (a Go package, a Rust module and its
  children; D60, D61)
- **support path** — benchmarks (`bench/`, `benches/`, `benchmark(s)/`, unless
  inside `lib/`, `src/` or `app/`), root `sample(s)/` and `integration/` trees
  (D78), and database migrations: a numbered file directly in a directory named
  for them (`db/migrate/2024…_x.rb`, `shop/migrations/0001_x.py`; D79). Such a
  definition gives up 200, and its `recency` and `branch`, only when the results
  hold one of the same name outside secondary code. It never falls behind a longer
  or differently spelled name on that account. Settled over the results
  (`support_path`, 0 when nothing shares the name), and not at all for a
  definition in the anchor's own support directory
- **visibility** — a definition its language marks private/protected takes a
  small penalty (public API over internal helpers; a tiebreaker, never a
  filter — and unknown visibility carries no signal). Sourced per language:
  Rust `pub`, Ruby access sections and retroactive access calls (D55
  addendum), Python underscore convention, Go
  capitalization, TypeScript member modifiers, ESM `export` and CommonJS
  member assignment. A `local`
  definition (Python's nested `def`) takes a larger one, `local`, which ranks
  it below every same-named definition outside a function body (D36)
- **stub** — a declaration whose body is elsewhere (TypeScript's ambient
  `declare` and `.d.ts` values, overload signatures; `symbols.stub`; a
  declared interface or type is the definition, not a stub) takes the
  same size as `local`: the implementation ranks first when it's indexed, and
  the declaration is the answer when it isn't (D38)
- **qualifier** — a scoped query (`Foo::Bar`, `Foo::Bar#baz`, `Foo.baz`; `::`,
  `#` and `.` are all scope separators) matches its leaf against the name and
  requires a `parent` ending with the named scope chain (`Bar` inside `Foo`) —
  a candidate outside it drops out. Scopes no parent records (a Go package, a
  Python module, a Rust `mod` file) are read off the file's path instead: the
  segments the parent doesn't hold must appear in order among the repo's name,
  the file's directories and its stem (`path_scope`, halved per directory
  between the scope and the file). Only the best-scoped results stay: a parent
  over a path, a scope's own directory over its subdirectories (D27). Godoc's
  `(*T).M` reads as `T.M`. `Foo.new` also matches the constructor a
  plugin names via `LanguagePlugin::constructor` (Ruby `initialize`, Python
  `__init__`, JS/TS `constructor`); when `Foo` declares none (inherited or
  implicit — rq doesn't track inheritance), the class itself answers, flagged
  `constructor_owner` at 0.75 confidence. The constructor must be the owner's
  own: its recorded parent ends in `Foo`, never a path holding it, and the
  class the query names in full (outside tests) displaces the constructor of
  one that only ends in it, a `Dev::Foo` (D71). The typo retry forgives up to two edits in
  the scope too (a `scope_typo` feature, typo-level confidence). A `.` query
  that no scope answers tries `.` as a one-char wildcard before any typo retry
- **path** — query also matches the file's name (Layer 3)
- **current-repo scope + boost** — results are restricted to the checkout you're
  in by default (a search there answers about *that* tree, never leaking another
  indexed repo or a sibling worktree's branch; `--all-repos` opts into every
  checkout). A search's PATHs that lie outside the cwd's checkout pick theirs
  instead — `rq X /other/repo/src` is `rq X src` asked from `/other/repo`,
  warmed like any first search there — and an untracked non-git dir a PATH
  names is the whole search (its live scan), not every repo; asked from with no PATH, it searches every repo plus its live scan. Within it the current checkout's rows still carry the boost
  (the feature keeps its name, `current_repo`). Under `--all-repos`, a
  definition several checkouts hold — same repo, path, name, kind and parent,
  on whatever line — is one result, the current checkout's copy first, else
  the newest's
- **recency** — symbols in recently-active files (~14-day half-life), sourced
  from the more recent of file mtime and last git commit time (captured once per
  index, not on the search path)
- **branch** — on a feature branch, symbols in files that differ from the trunk
  (committed since divergence + uncommitted) get a strong boost; symbols in
  those files' directories a smaller one. This is the one git signal computed *at
  search time* (a few `git diff --name-only` calls) because it tracks live
  working state; it's gated to feature branches, so the trunk pays nothing.
  The active-file set also drives proactive pre-indexing — `index_budgeted`
  warms those files first.
- **anchor** — `--anchor FILE:LINE[:COL]` names where the query is asked from.
  Two features, both boosts, never filters. `enclosing`: the candidate's
  `parent` is a leading run of the scope chain of the innermost definition
  whose `line..end_line` span holds the anchor line, 60 per shared level, capped
  at 180. `proximity`: 90 in the anchor's own file, else 60 in its directory,
  halving per directory step and dropped below 5; anchor's checkout only. Built
  only from stored spans and parents (or a live parse of the anchor file when
  the index doesn't hold its current version), so it is language-blind. No
  inheritance, so an inherited method earns no `enclosing` (D18). A third,
  `reachable` (400): the candidate's language is one the anchor file's can refer
  to, its plugin's `family` (TypeScript and JavaScript share one). Any checkout;
  no feature when no plugin reads the anchor file, or when every candidate is
  reachable, where it would lift all alike and only dilute confidence (D59).
  Candidates are every one recalled, before `--lang` or the relevance gate
  narrow them; index and live-scan results are decided as one set when merged.
  A fourth, `imported` (450): the anchor file imports the query's name, and its
  plugin's `resolve_import` names the file the import resolves to and each it
  re-exports from; a top-level definition of that name in one of those files,
  in the anchor's checkout, takes it. The plugin reads its own import syntax
  and module resolution from disk, per query; the core sees only (file, name)
  pairs. Only TypeScript/JavaScript resolves imports: relative specifiers by
  TypeScript's probing, and bare ones naming the checkout's own workspace
  packages; never `node_modules`. A declaration (`.d.ts`) it lands on names the
  implementation beside it too, which `stub` then ranks first (D63).

Match quality and the static features live in the pure `score()` function. The
dynamic, context-dependent signals (`recency`, `branch`, `enclosing`,
`proximity`, `reachable`, `imported`) are computed by the search layer — which owns the clock, the
branch state and the anchor — and passed in via a `Boosts` struct, so a new git signal (recent commit, branch, ownership) is a new
field, not a new parameter. Prefer understandable scoring over sophisticated
algorithms; tuning a weight must never require re-indexing.

### Abbreviation matching

`refundproc → RefundProcessor`, `usr → User`, `perf → perform`:

1. Tokenize the candidate on camel-case / underscore boundaries
   (`RefundProcessor` and `refund_processor` both → `[refund, processor]`).
2. Greedily match the query against token prefixes and initials.
3. Score by contiguity and token-boundary alignment. Letters matched before
   the alignment reaches its first word start earn no credit (D15).

Intra-token fuzz (`paymnt → Payments`) falls back to subsequence matching with
a penalty. A near miss (`sleect → Select`, up to two edits) competes with those
fuzzy matches whenever nothing matched literally. It is scored by the letters it
keeps (D14) and ranks beside them on its score (D24). Quality of ranking matters more than the cleverness of the
algorithm.

## Partial indexing

The index is **never assumed complete**.

- `coverage.status` tells search its own confidence (`warming | complete`,
  or no row until a pass finishes). `warming` is indexing in progress — whether
  opportunistic or seeded by a subtree `--index --path`. `--status` lists one
  row per checkout and reports one with no coverage as `warming` too: only a
  pass registers a checkout, so it's one whose first pass is running (or was
  cut short).
- A `warming` repo **blocks until answered** (see the indexing model), so
  incomplete coverage yields a delayed-but-correct answer rather than a
  confident-looking wrong one. "Answered" means the top match is *settled*: an
  exact match in the capitals typed, or any exact or prefix match once the
  search's warm has read every file containing the name (D52) — more
  generally, once no file a retry would read can beat it: under `-a`, the
  demand walk vouches only for this checkout, another checkout counts as unread
  while another process indexes it (holding back a match from any checkout,
  complete ones included, and the search waits on that process), and one
  nothing is indexing is as read as it will get. A prefix, fuzzy
  or path match before then is no answer: when the wait ends without one, the
  search reports `warming` (exit 2) with its matches as `provisional`. The wait
  continues while *anyone* is indexing the checkout — this search's warm, or
  another process's pass (marked in `meta` by `src/store/marks.rs`, `pass:<root>:<pid>` stamped and
  renewed each minute, or holding the warm lock; either past its 10-minute TTL is
  a crashed process's) — so one warm ending isn't taken for the index being done.
  Following other processes stops once nobody has committed to the index for 5 s
  (`PRAGMA data_version`): a stopped indexer, or a stale mark, costs that much,
  not the wait budget. At a terminal the progress line names the checkout waited
  on and Ctrl-C prints the provisional answer, as on the search's own warm.
- **Every index hit from an incomplete checkout says so**: `warming: {read, of,
  interrupted, hint}` (files held, files the tree spans as the last pass
  enumerated them — `span:<root>` in `meta`, git's tracked files (less a sparse
  checkout's outside its cone) plus any the index holds that git doesn't, so
  `read` and `of` count one population; counted once, and kept, when no pass
  recorded it; dropped once complete — whether nothing is
  indexing it, and what to run), with `confidence` scaled by `read / of`,
  floored to whole hundredths, and 0 when nothing could count the tree (outside
  git). `--status` reports the same `of`, and a checkout a live pass holds as
  `warming` even before its first file is written. A live pass also says what it
  is doing (`phase`: `reading`, or `finishing` — the name index rebuild and
  commit times, which hold `read` still — and `phase_secs`, D54), from
  `phase:<root>:<pid>` in `meta`: written at the pass's start, moved to
  `finishing` when its reads end, cleared with its mark, and counted only beside
  a live mark or warm lock. The same shape trekr reports (its DEC-320). A dir with no finished pass that this query
  isn't warming — untracked and non-git, or a git repo asked with `--no-wait` —
  gets a bounded in-memory live scan, merged with whatever the index offered
  (merged by absolute file, so one the index and the scan both reach is one
  row); only that tree's own exact or prefix hit makes the scan unneeded,
  never another checkout's. A scan stopped at its budget can't vouch for a
  miss: `warming`, not `no_match`. Each
  result carries its `source` (`index` or `live`), so a blended answer says
  which parts were never persisted. In a git repo, where the scan stands in for
  an index rq is building, a live hit carries the checkout's `warming` and is
  scaled by the same `read / of` as an index hit (0 of the tree before a pass
  registers it), so one answer holds one confidence scale.
- **Opportunistic extraction** grows coverage through normal use.
- **Staleness** is asked of two things, both in `cli/fresh.rs`. *The files under
  the hits:* a `content_hash` mismatch marks a file's symbols stale; search
  lazily validates only the **top-N** results (stat, re-parse if changed) before
  presenting — cheap because it touches a handful of files, not the index — and
  ranks again if any changed or went, checking what moves up in turn; `--show`
  goes on until every body it prints is from the content its row was read from
  (D80). A changed file the walk no longer
  reaches (ignored since) isn't re-read: it waits for a sweep to drop it, as
  every pass would (D62). *The worktree under a miss:* a name in no hit may be in
  an edit, so a miss on a complete index is definitive only once `git status`
  says nothing moved, and a search after that still finds nothing.

Degradation ladder:

```text
zero index      → pure live scan (works, slower)
warming index   → index results, blocking until the answer is settled; marked `warming`
complete + fresh → index only, sub-50 ms
```

The user never needs to know which layer a result came from.

## Behavioral learning — removed

Ranking once learned from which definition got used: `--open`, `--show`, and a
`--record` hook logged picks, a rollup aggregated them into `selection_stats`,
and a decaying `learned` boost fed the scorer. It was deleted after six weeks
of real use left the table empty — see [DECISIONS](DECISIONS.md) D10 for the
numbers, and why `--show` could only ever have confirmed static ranking. Search
is now a function of the index, recency, and the branch.

### No daemon — detached post-interaction work

Proactive work like warming the index is **not** a resident daemon. Each `rq`
invocation prints results first; leftover index warming is handed to a
**detached child**: after results print, the search re-execs `rq --warm <root>`
with null stdio in its own process group and exits — the shell only ever waits
on the answer. The
child runs niced (and with throttled disk I/O on macOS), each pass on a
seconds-scale budget (`RQ_WARM_BUDGET_MS`), sweeping until coverage completes
or a pass makes no progress — at most half the lock's TTL, so a live child's
lock never reads as a crashed one's — and is
single-flighted per checkout via a pid-stamped lock in `meta`, so a burst of
queries runs at most one warmer. On a complete repo the child is spawned after
a hit and first asks whether anything moved; usually nothing has, and it
exits after one `git status`, recording that verdict so hits over the next few
seconds don't spawn at all (D16). Still no daemon: the child does one job and
exits. `RQ_WARM_DETACH=0` never spawns the child: the index is then only what
a search's own warm reads and `rq --index` writes (recall runs, and tests that
stage a half-built index). `RQ_WARM_DETACH=wait` spawns it as usual and waits
for it to exit: the test harness's default, so tests run production's path
without racing the child.

The store cleans up after itself the same way (D65). Once `rq --index`, or a
warm child that ran a pass, is done, it looks at the file's free pages at most
every two hours, and when they are at least 16 MB and a quarter of the file it
claims the cleanup and starts a detached, niced `rq --cleanup STORE` that hands
them back a chunk at a time, pausing between chunks so a queued writer goes
first. New stores are created in incremental auto-vacuum mode; an older one is
rewritten once, which switches it, when the disk holds the copy. A live indexer
anywhere in the store, or a writer holding the lock past a search's wait, makes
it skip and retry sooner. It holds no mark, so neither `--drop` nor a waiting
search ever mistakes it for an indexer. `--storage` reports the file.

Git-awareness (current branch, recent commits, ownership, recently-modified
areas) enters later as additional **ranking hints — never hard filters**.

## Editor integration

No editor-specific coupling in the core. Result locations are `path:line`, so
any editor can jump to them, and `rq -o/--open` hands the best match to a
launcher. VS Code, Neovim, and JetBrains are all just result openers — see
[EDITORS](EDITORS.md).

## Open risks (tracked, not yet resolved)

1. **Fuzzy-over-millions latency** — mitigated by the name index's signature
   screen (D23); needs measurement against the 50 ms budget at scale.
2. **Cross-repo ranking** — resolved for the common case by scoping to the
   current repo by default (`--all-repos` opts out); cross-repo ranking priors
   (recency) still matter under `--all-repos`.
3. **Ranking explainability** — `--explain` from day one is the mitigation.
4. **Scope creep** — Layers 4–5 are a streamed tail, not a second search engine;
   keep them lean for the MVP.
