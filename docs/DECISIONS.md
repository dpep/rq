# Decisions

ADR-lite, borrowed from `rwr`. Each entry records what was decided, why, and **what would
reverse it** — so a rejected idea comes back with new evidence rather than fresh
confidence.

Performance entries state the number they were measured at. A decision without a
measurement is an opinion with a date on it.

---

## D1 — Two-phase candidate fetch: rejected on architecture

**Rejected**, 2026-08-21.

Recall hands the scorer up to `CANDIDATE_LIMIT` (8,000) fully-hydrated rows, and the
name-match chain rejects ~99.9% of them. Fetching a lite row (id, name, kind, parent),
running the name gate, and hydrating only survivors would save ~6 ms on a query with no
exact match.

Rejected because the seam falls in the wrong place. Today `score()` is one function over
one complete `SymbolRow` producing one `Vec<Feature>`, and adding a ranking signal is a
single `features.push(...)` — four were added in one day. Splitting it means every future
signal must first answer "which phase am I in?", and a signal needing a field the lite row
lacks either widens the lite row (erasing the win) or forfeits the early exit. That is a
permanent toll on the highest-traffic edit in the codebase, to buy 6 ms inside a budget we
are already comfortably within (~15 ms worst case against a 50 ms first-answer target).

The boundary would also be drawn by what SQLite charges rather than by what the domain
means, which is the kind of seam that reads as arbitrary once the storage changes. It
would additionally complicate the `--explain` guarantee, which is a stated first
principle rather than an implementation detail.

*Reverses if:* the first-answer budget is missed in normal use — not on a synthetic
worst case — or `--usage` shows no-exact-match queries are common enough that their cost
is the typical experience rather than the tail.

## D2 — Slimming candidate rows: deferred, not measurable yet

**Deferred**, 2026-08-21.

`language` and `repo_identity` are never read during scoring (`score.rs` mentions them
only in comments). Both are needed solely for rows that become results — `language` for
the `--lang` post-filter, `repo_identity` for display and the declaration-collapse key —
so recall fetches two columns for 8,000 candidates to use them on ten.

Removing the `identity` column and its `repositories` join is a contained change that
doesn't move any boundary, and on that basis it is defensible regardless of speed. It was
not adopted because the win could not be demonstrated: candidate materialization costs
~1 µs/row (measured by slope: 2,000 rows → 3 ms, 4,000 → 5 ms, 8,000 → 9 ms), so one of
six string columns is worth roughly 1 ms — inside the noise of a 10 ms measurement, and
well inside it on a machine that turned out to have another process on five cores.

An earlier note recorded this as "measured at zero". That was wrong: *unmeasurable* and
*zero* are different claims, and only the first is supported.

*Reverses if:* someone wants it for clarity rather than speed — the argument that ranking
data and display data are different things stands on its own — or a quiet-machine
benchmark resolves the ~1 ms.

## D3 — Trigram recall: inside budget, stop

**Closed**, 2026-08-21.

The trigram FTS pass costs ~9 ms on a query with no exact match. Warm, the SQL itself is
~3 ms; the rest is materializing rows. Three levers were measured and none paid: dropping
the `repositories` join (nothing, warm — the 35 ms it appeared to cost was cold cache),
dropping the identity column (see D2), and the two-phase fetch (see D1).

Crucially the cost **does not grow with the corpus**: rows fetched are capped at 8,000
whatever the index size, so a monorepo pays the same ceiling Rails does. What rises with
scale is how often a query reaches the cap, not the cost of reaching it. This is the
opposite of the `LIKE`-scan defect fixed in 0.47.0, which scaled with the whole symbol
table.

*Reverses if:* the FTS search half — the ~3 ms that *does* grow with corpus size — starts
to dominate on a much larger index.

## D4 — `documented` ranking signal: probed, not built

**Deferred**, 2026-08-21.

A definition preceded by a comment block is more likely to be the canonical one. Probed
on Rails: `ActiveSupport::Inflector` carries 12 doc lines against `Rails::Autoloaders::Inflector`'s
zero, and prevalence sits in the useful band — 21% of definitions in Rails `lib/`, 47% in
rq's own Rust. Ruby's `# :nodoc:`, which would invert the signal, is written trailing on
the definition line 1,674 times and on its own line 3 times, so a "comment on the line
above" rule never sees it.

Not built because its value shrank while the session ran: the three cases that motivated
it (`where`, `delegate`, `redirect_to`) were all fixed by `extent`, leaving two known
cases for the largest change on the list — a `core::Symbol` field, a migration, extraction
in six plugins, and lazy backfill.

*Reverses if:* more ranking failures turn up that separate on documentation and not on
body size, or a plugin needs the field for another reason and the marginal cost drops.

## D5 — Parse-job auto default: one per core, not a cap of 8

**Decided**, 2026-08-24. Supersedes the `clamp(1, 8)` cap and its rationale.

The cap's stated reason was that parsing is CPU-bound "but writes serialize through
one SQLite writer, so flooding every core rarely pays". Measured, that is not what
limits the pass.

Corpus: a GitLab checkout, 38,402 source files → 170,426 symbols (31k Ruby, 7k JS).
Machine: Apple M2, 8 cores, release build, cold index into a throwaway DB. Method:
job counts interleaved round-robin rather than run in blocks, so drift hits every
condition equally; 9 reps per job count, medians of the fused walk+parse+write phase.

| jobs | 1 | 2 | 4 | 6 | 8 | 12 | 16 |
|---|---|---|---|---|---|---|---|
| fused ms | 20105 | 10262 | 7300 | 5354 | 4657 | 5059 | 4451 |
| speedup | 1.00x | 1.96x | 2.75x | 3.76x | 4.32x | 3.97x | 4.52x |
| writes ms | 1030 | 959 | 1135 | 1331 | 1632 | 2272 | 2206 |
| writes as % of phase | 5% | 9% | 16% | 25% | 35% | 45% | 50% |

**Conditions, stated because they qualify the entry.** This is a shared laptop and
another agent was building concurrently for part of the run; sampled 1-minute load
average ranged 2.8–6.0. So the absolute milliseconds are not a clean-room number and
individual cells move by 10–20% between reps. The *slope* survives that: 4→8 jobs is
1.57x at the median, an effect several times the inter-rep spread (IQR at 4 jobs
6332–8238, at 8 jobs 4604–5167 — the two ranges do not overlap). The flat region
above 8 is the weaker claim, and it is recorded as flat-within-noise, not as zero.

**The writer is not the ceiling.** Writes are 5% of the phase at 1 job and 35% at 8 —
a growing *share* of a shrinking total, which is Amdahl arithmetic, not saturation.
Absolute write time rises only 1030→1632 ms across that range, and it rises because
the consumer thread is contending for a core, not because there is more to write (same
files, same symbols, same batch count every run). Writes also *overlap* parsing rather
than queueing behind it — the consumer writes while workers parse — so the phase never
approaches write time as a floor. The curve flattens at 8 because this machine has 8
cores, not because of SQLite. The cap was therefore correct here only by coincidence,
and bound well below the core count on anything larger.

**The field report this came from** — a monorepo user measuring ~25% faster indexing
with jobs raised toward their physical core count — could not be reproduced directly:
this box has 8 cores, so a cap of 8 never bound. The reproducible analogue is lifting a
cap that sits at half the core count, 4→8, which is 36% off the phase (1.57x). Same
shape, same order of magnitude, consistent with the report.

**`available_parallelism()` rather than a physical-core probe.** On Apple Silicon the
two coincide. On SMT x86 it reports logical, roughly 2× physical, and this machine
cannot settle whether that is right: 16 workers on 8 real cores is oversubscription,
not SMT, so it is a pessimistic stand-in — and even that measured flat (8→16 = 1.05x,
inside the spread), so the downside is bounded. Against that, `available_parallelism`
reports the cgroup/affinity budget inside a container, where a physical-core probe
returns the *host's* count and would oversubscribe a 2-CPU CI runner by an order of
magnitude. It is also std, so it costs no dependency. `RQ_JOBS` still wins over
auto, unchanged.

*Reverses if:* an SMT x86 machine measures logical-count workers slower than
physical-count on a large corpus — the one case no measurement here covers — or a
writer change (a second connection, a different journal mode) makes write time rather
than core count the thing that flattens the curve.

*Lead, not chased here:* with `--profile` now covering indexing (same session), a warm
pass on a 40-file repo shows `index: enumerate 5.9ms  git ls-files, 40 path(s)`.
`git_source_candidates` (`src/index/mod.rs`) forks `git ls-files` with one pathspec glob
per registered extension, and that cost is paid before any parsing starts — a plausible
suspect for the startup floor monorepo users report, and now directly measurable rather
than inferred.

## D6 — `symbols(repository_id, name_lower)` index: adopted

**Adopted**, 2026-09-25. Replaces `idx_symbols_repo(repository_id)`, which it subsumes.

Recall is scoped to the current repository in SQL (it used to be filtered afterwards,
which let other repos crowd out the cap). With only `idx_symbols_name_lower`, a scoped
prefix or first-character scan still walks every repo's names and discards the others.

Measured on an index of eight Ruby repos (175,935 symbols) searched from inside rails,
release build, 15 interleaved reps, quiet machine (load ~2.4):

| query | recall before | recall after | first answer before | after |
|---|---|---|---|---|
| `usr` (first-char anchor) | 9.4 ms | 4.7 ms | 11.3 ms | 6.9 ms |
| `Base` | 0.9 | 0.4 | 2.4 | 2.0 |
| `Foo.new` | 19.9 | 18.5 | 25.5 | 24.2 |
| `conpool` (FTS-bound) | 13.5 | 13.9 | 17.4 | 17.6 |

A single-repo index is unchanged (every row shares one `repository_id`). Output was
byte-identical throughout. Cost: store writes on a cold rails index 193 → 235 ms, but
writes overlap parsing so the index total moved 585 → 606 ms (+3.6%); the migration
builds the index once (~0.6 s on 176k symbols); the DB grows ~10%.

The trigram FTS layer can't use it: `MATCH` enumerates every repo's postings and the
scope filters after. Per-repo FTS tables would fix that and are not worth their weight
at this scale.

*Reverses if:* write cost starts to matter more than recall on the short-query path —
e.g. a warm that re-indexes large files continuously — or FTS-bound queries come to
dominate usage so the win lands on too few searches to pay for the writes.

## D7 — Per-search write batching, pre-decode dedup, `PreparedQuery`: rejected

**Rejected**, 2026-09-25. Rails, release build, back-to-back runs.

*Merging the per-search writes into one transaction.* A search writes its usage row
(`events` + `usage_daily`, one transaction) before printing, then rolls up and prunes
after. (Since D10 there is only the `usage_daily` write.) The usage write is 0.4–0.5 ms at the median; rollup + prune together 0.1 ms.
Merging saves at most the post-answer ~0.1 ms. Moving the usage write after the output
would take ~0.45 ms off `first answer` (≈2.0 ms) and nothing off the process's wall
time. It would also split one count across the three exits (`--show`, `--open`,
list). That's imperceptible, and a toll on every future exit path. (Revisited in D13
with a loaded-machine tail, and adopted.)

*The warm child checking "did anything move?" before taking its lock*, so the common
case writes nothing. The search's `record usage` p90 was 2.2–2.6 ms back-to-back with
detached children against 0.5 ms without them, which looked like lock-write contention.
It isn't: with the check ahead of the lock, children stop single-flighting and run
`git status` concurrently. p90 got worse (2.6–2.9 ms) and a 20-search burst took
204 ms to go quiet against 165–174 ms. The tail is CPU contention, which the lock
limits.

*Decoding a recall row only after checking its id against rows already found* (the
layers overlap on paper: exact ⊂ prefix ⊂ first-char). Counted on an 8-repo index:
duplicates are 0% of fetched rows for `usr`, `conpool` and `actconn`, and 14% for
`Foo.new` (constructor lookups). No measurable win.

*A `PreparedQuery` built once per search instead of per candidate.* Sampled over 300
`actconn` searches (6,186 candidates each): of 2,065 samples in `cmd_search`, recall
is ~1,300 and `score` ~590. Query-side work inside `score` (`parse_qualified`,
lowercasing the leaf, `align`'s query `Vec<char>`) is ~45 samples, about 2% or ~0.2 ms.
It would change `score`'s signature, the edit D1 protects, for that. The real cost
inside `score` is `align`'s DP (411 samples), which is candidate-side and can be
worked on without moving any seam.

*Reverses if:* scoring becomes the dominant share of a fuzzy search, or a signal needs
query-derived state expensive enough that computing it per candidate shows up on its
own.

## D8 — `PRAGMA mmap_size`: adopted. Fat LTO + one codegen unit: rejected

**Decided**, 2026-09-25. Release build, 15–25 interleaved reps, load ~3.7.

*mmap (256 MB cap).* Recall materializes thousands of rows on a fuzzy query (D2/D3),
and mmap reads pages in place instead of copying them through `read()`. Byte-identical
output throughout.

| query | index | recall before | after | first answer before | after |
|---|---|---|---|---|---|
| `conpool` | 8 repos, 176k symbols | 12.6 ms | 10.0 | 16.5 | 13.6 |
| `actconn` | 8 repos | 15.8 | 12.3 | 20.2 | 17.0 |
| `Foo.new` | 8 repos | 17.6 | 14.3 | 23.1 | 19.9 |
| `conpool` | rails only | 5.7 | 4.8 | 9.3 | 8.5 |
| `Middleware` (exact) | either | 0.2 | 0.2 | 1.5 | 1.5 |

The exact path is flat within ±0.1 ms. The mapping is shared page cache, not
per-process memory, and the 256 MB cap is above any index measured here (46 MB for 176k
symbols).

*Fat LTO + `codegen-units = 1`.* Clean release build 18–20 s → 48 s; binary 13.1 → 11.9
MB. Search on the 8-repo index moved −0.4 to +0.4 ms (e.g. `actconn` first answer 20.6
→ 20.2, `usr` 6.5 → 6.6); startup (`--version`) 6.5 → 6.6 ms. Nothing to buy with
2.4× the build time.

*Reverses if:* mmap — a platform where mmap I/O errors surface as SIGBUS in practice
(a network filesystem under the DB), or an index large enough that the cap binds and
needs revisiting. LTO — a profile showing cross-crate inlining matters (tree-sitter's
C is already compiled separately and doesn't benefit).

## D9 — Indexer micro-work: not pursued; the parser is the cost

**Deferred**, 2026-09-25. Candidates: lowercasing names on the worker threads rather
than the single writer, dropping per-symbol `file`/`language` `String`s, moving the
incremental walk's mtime `stat` from the walk thread onto the parse workers, and
flattening `align`'s DP table.

Sampled (`sample`, 1 ms) over a cold rails index, top-of-stack, busy samples only:
tree-sitter 80.4%, malloc/free 10.4% (mostly tree-sitter's own trees), filesystem
syscalls 3.9%, SQLite 2.2%, rq's own Rust 0.4%. The first two items live in that 0.4%,
and the writer isn't the ceiling anyway (D5). Removing the walk's stats outright took an
incremental `rq --index` walk from 114 to 88 ms at load ~20, so perhaps ~10 ms of a
quiet ~46 ms walk. Parallelizing would recover part of that, on paths that are explicit
or run in the background. `align`'s DP is ~20% of a fuzzy search's samples, so ~1 ms of
a ~10 ms rails first answer, inside budget and in subtle code.

Adopted instead, from the same investigation: bulk FTS on a cold budgeted warm, where
the per-row trigger was bounding the pass (writes 1,151 ms against 236 ms; first search
in a fresh rails 920 → 343 ms).

*Also noted:* `content_hash` uses `DefaultHasher`, which std doesn't promise is stable
across releases. A toolchain bump changes every stored hash, but hashes are consulted
only after an mtime mismatch (the walk and `refresh_file` both skip on mtime first), so
the cost is re-parsing files that were edited anyway. Not worth a hash dependency.

*Reverses if:* a language plugin's extraction (not its grammar) shows up in a profile, or
an incremental re-index becomes something users wait on interactively.

## D10 — Behavioral learning: deleted

**Deleted**, 2026-09-26. Measured on the author's own database, the one place it had
real traffic, six weeks after 0.40.0 gave the feature its first source of data.

`selection_stats` had **0 rows**. `usage_daily` shows why: 346 of 349 searches came from
Claude Code, and not one used `--show`, `--open`, or `--web`. Human `--open` and editor
`--record` traffic was effectively nil, and no editor hook was ever installed.

The bulk feed couldn't have rescued it either. `--show` records a pick only when the top
hit already clears the 0.85 confidence gate — so by construction it can only confirm the
result static ranking put first, never move a different one up. A signal that can only
agree with the ranker adds nothing to it.

ROADMAP Phase 3 set the rule in advance: an empty table by 2026-10-01 means delete. Gone:
`selection_stats` and the `events` log that fed it (a v13 migration drops both), the
rollup, the `learned` feature, and the `--record` and `--no-record` flags. `usage_daily`
stays, so `--usage` is unchanged, and `search` is now a function of the index, recency,
and the branch.

*Reverses if:* a source of picks appears that isn't already the top hit — an editor
integration where people choose from a list, say — at a volume that can outvote noise.
Rebuild it against that source, and measure before billing it as a feature.

## D11 — Best-first indexing: two tiers, not a priority heap

**Adopted in reduced form**, 2026-09-26. The [PRIORITY_INDEXING.md](PRIORITY_INDEXING.md)
design (shared heap, content / git-recency / neighbor signals, lazy deletion) was
measured against what users hit on a cold repo before anything was built.

*The problem is real above a few thousand files.* A warming search blocks until an
exact or prefix match is committed, and walk order decides when that is. Cold first
search, fresh DB, programmatic (piped), release build, load 15–60 (a shared machine —
the absolute ms are noisy, the ratios are not):

| repo | files | full index | first answer, walk order | with demand tier |
|---|---|---|---|---|
| rails | 3.3k | ~1.6 s | median 420 ms, max 1.2 s (16 queries) | median 140 ms, max 250 ms |
| discourse | 14.4k | ~1.8–2.4 s | median 1.4 s, max 7.0 s (20 queries) | median 245 ms, max 570 ms |

Queries were unique method names sampled across walk-order percentiles, none in their
file's path — path-guided warming already catches class names. Walk-order time tracks
the file's position almost linearly.

*Above the per-pass cap (`COLLECT_CAP`, 50k files) walk order stops answering at all.*
Simulated on discourse with `RQ_COLLECT_CAP=2000` (a repo ~7× one pass): 5 of 6
late-walk queries came back `warming` (exit 2) under walk order, and under a demand
tier bounded by the same cap; with the tier uncapped all 6 answered in 250–380 ms.
That is the monorepo case, and why the tier ignores the cap: the deadline bounds its
reading instead.

*What was built.* A search's warm first streams the candidates through the existing
`stream_walk` with a content needle — the query's leaf name, which any exact or prefix
match must contain — parsing and persisting only files that hold it; the walk-order
pass then skips those. And `BatchWriter` commits at least every 50 ms, since matches
arrive too sparsely to fill a 512-file batch and the poll only sees committed rows.
Cost: one read pass over the repo (discourse ~0.34 s at load 23, against ~11 s of parse
CPU), paid *before* walk order starts, so a query with no literal match — a typo, a
fuzzy abbreviation — waits for it: rails `usr`/`conpool`/`Middlewear`, 5 reps each,
medians +10 to +110 ms. Explicit `rq --index` is unchanged (discourse 2.40 → 2.31 s,
4 reps, within noise).

*Not built:*
- **The heap.** The two signals known before parsing (content match, then path
  resemblance) give a total order of two tiers. A heap earns itself only when
  priorities arrive late and interleave; none do.
- **Git recency.** `git log` over a big repo is itself seconds, and "recently
  committed" is a weak proxy for "what this query names" next to the content match,
  which is exact for every answer a warming search accepts.
- **Neighbor expansion.** It orders what to index *after* the answer, which the
  detached warm child covers in walk order anyway.

*Reverses if:* a repo large enough that the demand read itself overruns the wait budget
(extrapolated at ~40k files/s: ~2M files ≈ 50 s against the 60 s default) — then the
read, not the order, is the cost, and a persisted content index or `git grep` is the
lever; or fuzzy-query waits on a cold huge repo draw complaints, which interleaving the
two tiers would address.

## D12 — Fuzzy recall filter: adopted, then a 4× window for the filtered nets

**Adopted**, 2026-09-26. Rails (51k symbols) and discourse (73k) in one index, searched
repo-scoped; release build, shared machine (load 5–15, so every number is interleaved
against the baseline in the same run).

*Harness.* 2,372 fuzzy queries: 58 hand-picked, the rest derived from 440 randomly
sampled real names (word-prefix abbreviations, dropped vowels, adjacent transpositions,
globs), kept only if nothing matches by exact or prefix, so every one reaches the fuzzy
layers. The oracle is today's top 10. Each derived query also has a ground truth, the
name it came from. The ground-truth half is committed as `make recall`
([RECALL.md](RECALL.md)), over the same commits of both repos; it reproduces the
"today" and "D14 + D15 + window" rows below to within two queries per cell.

*Where the time went.* The two broad nets (first-letter range, trigram OR) hand the
scorer everything they catch, up to the 8,000 cap: a median of 3,784 rows, of which
`align`'s first check rejects nearly all. Walking the net is cheap (FTS postings plus a
symbols seek are ~3 ms for `conpool`). The cost is decoding each row, joining its file
and repo, and allocating it (D2's ~1 µs a row).

*What was built.* `score::could_match(name, kind, file)` is a necessary condition for
`score` to accept a row: the query's letters in order in the name, or in the file stem
for a primary kind, or a possible near miss. Recall registers it as a SQLite function
and applies it to the rows each net's cap already takes, so rejects are never decoded.
It is spelled once, next to the match chain. A test checks that the filter keeps
everything `score` accepts, on both passes, and it fails if either route is dropped.

| 35 queries, 21 reps | today | filtered |
|---|---|---|
| query phase (recall+score+sort), median | 10.3 ms | 6.9 ms |
| query phase, p90 | 16.6 | 10.7 |
| score | 1.8 | 0.4 |
| first answer, median | 12.3 | 9.2 |
| candidates scored | 3,784 | 322 |

Output is byte-identical on all 2,372 queries, both the top 10 and `--limit 0`. The
largest nets are faster too (`tescon`, `testag`: first answer −20 to −35%). The exact
path never reaches the filter and is unchanged. Cold cache was not measured, since
purging the page cache needs root. The filter reads the same symbol pages, so a cold
run should gain less.

*Widening the cap: adopted as its own change.* The cap truncates in the net's own order
(rowid for FTS, name for the first letter), before anything is scored. Net sizes are a
median of 5.9k rows, p90 22.8k and max 40.5k; 913 of the 2,372 queries (38%) exceed
8,000. With the filter in place, a wider window costs a fraction of what it used to:

| window | source ranks #1 | in top 10 | found at all |
|---|---|---|---|
| 8k (today) | 39.6% | 58.2% | 67.8% |
| 16k | 45.2 | 64.8 | 76.5 |
| 24k | 48.5 | 68.4 | 80.3 |
| 32k (= unbounded here) | 48.8 | 68.7 | 80.6 |

At 32k, 254 queries that answer nothing today find a match, often the obvious one:
`test_floa_tlimits` → `test_float_limits`, and `newconnection` reaches the
separator-exact `new_connection`. The filtered nets now read `NET_WINDOW` (4×) past
the cap.

A complete net exposed two ranking weaknesses that the truncated one had hidden, so
the window waited for their fixes: the typo retry's trigger (D14) and letters
matched before a word start (D15). With both in, against today:

| | source #1 | top 10 | found |
|---|---|---|---|
| today | 39.6% | 58.2% | 67.8% |
| D14 + D15 + window | 49.0% | 69.3% | 81.5% |

Of 2,314 sources, 379 move up and 84 down. Six lose #1 and three the top 10. They
are either genuinely ambiguous or decided by a deliberate rule:
- **Ambiguous.** `teswri` has `test_write` and `test_writer`. `scorse_for` and
  `twedele` are covered in D14. For `loatest`, `load_tests` (fuzzy 161) edges
  `LoadingTest` (154). For `tesm`, `TestMailer` is a fair reading of four letters.
  For `causch`, `canUseChat` and `CreateUserChat…` are both two-letter
  abbreviations of three words.
- **The test-path rule.** For `dectest`, `tes*red` and `tes*und`, the source lives
  in a test file. Once the net holds any non-test match, the −400 test-path penalty
  ranks it first, as that penalty intends. A truncated net used to hold only test
  candidates. *Rejected:* making the penalty a share of the match (0.4 × the match
  value, still 400 at exact). The aggregate rose (#1 49.8%), but test definitions
  flooded fuzzy results: 10 queries lost #1 and 10 the top 10. The flat cliff is
  doing real work. *Adopted in D24* for fuzzy and typo matches, once side features stopped
  deciding among the compressed test matches.

Cost, at load ~7 over 15 reps: the typical query keeps most of the filter's win
(query phase median 10.3 → 7.7 ms, p90 24.7 → 13.8; 7.1 ms without the window). The
largest nets pay: the worst-case set's query phase is +25% against today, with p90
32 → 49 ms. It stays a constant ceiling, which keeps D3's property.

*Rejected:*
- **First letter as the only net** (the anchor already takes a letter range for ≤ 6
  chars). 8% of queries have a top-1 that starts elsewhere, and 28% have one in the top
  10: `aicreator` → `PostActionCreator`, `iman` → `SiteIconManager`. Names led by a
  sigil are rare (9 of ~10k top-10 hits).
- **A standalone subsequence scan** (`name LIKE '%u%s%r%'` over the repo). ~7 ms on
  discourse, ~95 ns a row, linear in repo size, which gives up D3's constant ceiling. A
  char-set bitmask column has the same shape, plus a migration.
- **`LIKE` in SQL instead of the scorer's gate.** Strict, it drops path-only hits (131
  top-10 hits across 83 queries come from a class named only by its file). With a
  primary-kind hatch it keeps every class in the net (1,320 against 304 candidates for
  `conpool`), which gives back half the win. It also spells the gate twice.
- **Filtering in Rust on borrowed columns.** Each rejected row still pays SQLite's
  joins and column reads: `twdl` recall 14 → 24 ms.
- **A stem-in-order path layer plus a dedicated near-miss net.** These reach candidates
  no net reaches today. `sleect` found `IsolatedExecutionState` by its file name, which
  suppressed the retry that finds `Select`, and displaced top-10s doubled.

*Lead, not chased:* since every search now records usage (0.52.0), about 9% of
searches in both builds spend 5–15 ms in `record usage`, before the first answer.
D13 found the cause and moved the write after the output; the lock suspicion was
wrong.

*Reverses if:* a new way to match can't be decided from name, kind and file (then the
filter can't be a necessary condition); or per-search function registration shows up
in a profile. The window reverses if the largest nets' cost starts to matter more
than their recall: first answers near the 50 ms budget on real use.

## D13 — The usage write after the answer: adopted. The lock was never contended

**Adopted**, 2026-09-26. Revisits D7's rejection. Rails, release build, the fuzzy
queries from D12 plus ten exact names; every burst interleaves the two builds search by
search on identical copies of one DB.

*The lead.* D12 saw about 9% of searches spend 5–15 ms in `record usage`, before the
first answer, and suspected the write lock: the detached `rq --warm` child writes too,
and `busy_timeout` sleeps 1, 2, 5, 10 ms between retries. The shape fits. The cause
doesn't.

*What the tail is.* It appears on a saturated machine: under 8 CPU spinners on 8 cores,
9–18% of usage writes take over 3 ms (max ~20 ms), against 0–2% without them. Probed
with a throwaway build:
- With `busy_timeout` set to 0 for the write, **0 of ~700** loaded searches got
  `SQLITE_BUSY`. Nothing held the lock.
- No detached child (`RQ_WARM_DETACH=0`): unchanged, 14%. `synchronous=OFF`: unchanged,
  14%. No checkpoint on close, so the next process appends to a live WAL instead of
  restarting it: unchanged.
- Split inside the write: preparing the statement is 0.02 ms, stepping it carries all of
  it. A second identical upsert in the same process is 0.02 ms (max 0.07), and a plain
  file append 0.16 ms at worst.

So it is the process's first write transaction stretching under CPU contention, not a
wait on another process. The mechanism inside SQLite and the kernel wasn't pinned, and
doesn't need to be: nothing about the write made it cheaper, so the fix is to move it.

*What was built.* The ranked list counts its search after printing, before the warm child
is spawned. A miss counts after its answer too, and `--show` since D80. `--open` and
`--web` still count before they fork, since they leave by their own exits and `--open`
`exec`s. D7's objection, a
count split across exits, now covers only those rare exits (none of the 349 searches in
D10 used them). A test checks the order in `--profile`, and that a `--show` that prints a
body and one that falls through count as two.

| 300 searches a build, 8 spinners | before | after |
|---|---|---|
| exact: first answer p50 / p90 / p99 / max | 3.4 / 7.2 / 14.6 / 22.4 ms | 2.5 / 4.3 / 6.9 / 8.8 |
| exact: wall p50 / p90 | 12.7 / 19.1 | 12.5 / 18.2 |
| fuzzy: first answer p50 / p90 | 11.4 / 28.3 | 9.7 / 26.3 |
| fuzzy: wall p50 / p90 | 21.8 / 37.3 | 21.2 / 37.7 |

Output and exit codes are identical on all 600 search pairs, and `--usage` totals match
the searches run (900 and 900): no count is dropped. On an unloaded machine the change is
the ~0.45 ms D7 measured.

**Wall time does not move**, and it's what an agent waits on: the shell returns at exit,
not at the last line. The win is for a person at a terminal and anything reading the
stream.

*Rejected:*
- **Try once, drop the count on `SQLITE_BUSY`.** There's no contention to skip, and it
  would lose counts exactly when some is real (a search during `--index`).
- **Handing the count to the warm child**, the only route off wall time. The child isn't
  spawned on a miss, outside git, or with detach off, so it needs a second path, for
  0.5–0.7 ms of a 12–22 ms wall at the median.
- **A writer thread alongside `signatures` and render.** A connection isn't `Sync`, a
  second one costs about what the write does, and the process still joins it before
  exit.

*Reverses if:* a search must read back something it wrote, or the usage write grows past
bookkeeping.

## D14 — Near misses compete with fuzzy matches, scored by the letters that agree

**Adopted**, 2026-09-26. Same harness and index as D12: 2,372 fuzzy queries, 417 of
them adjacent transpositions of real names, each with the name it came from.

*The trigger.* The typo pass ran only when every first-pass hit scored ≤ 0. So any
name that merely held the query's letters in order hid the typo reading:
`fethc_version` → `fetch_conversations`, and `iteraet!` → `register_range_type`.
It went unnoticed because the capped nets rarely held such a name; D12's complete
nets would have made it routine. A typo now competes with fuzzy matches but never
with literal ones. Without a positive exact, prefix, glob or constructor hit, near
misses join the ranking, provided the name evidence (the `typo` value) is at least
the best first-pass `fuzzy` value. That gate compares names before kind, extent
and recency, which every candidate carries: without it, `shft` → `Sheet`,
`updget` → `Update` and `cmlz` → `Cli` rode in on those. With nothing above zero,
every near miss joins, as before. A scope typo (`Widgit.new`) stays last-resort.

*The score.* The flat 120 − 40·edits became evidence. A near miss scores as the
fuzzy alignment of its longest common subsequence with the query, times the share
of those letters not undone by an edit, less the usual unmatched-tail charge.
`sleect` → `Select` is 89, against 48 for a scattered in-order `IsolatedExecutionState`.

*Tried first:*
- The name's self-alignment × (1 − edits / query length). It credits contiguity the
  user never typed: 21 queries lost their source from #1, 22 from the top 10.
- The common subsequence alone, with no per-edit charge. A 2-letter overlap scored
  like a 4-letter abbreviation, and `windows` (2 edits) tied `Window` (1): 30 lost
  #1.
- Per-edit discount without the evidence gate. Weak guesses won on side features: 4
  lost #1, 12 lost the top 10.

*Result against today.* Source at #1 is 916 → 916, top 10 1,347 → 1,358, found
1,568 → 1,588. 21 sources move up and 4 down, and top-10s change in 13 of 2,372
queries. Two lose #1. Both are genuinely ambiguous: `scorse_for`, where
`score_for` and `scores_for` are each one edit away (166 vs 163); and `twedele`,
where `tweedle_deedle` holds every letter in order and outranks the one-edit
`tweedle`, whereas the old retry used to discard first-pass hits wholesale. Cost:
query phase median 7.1 → 7.3 ms, since near misses are now scored on every fuzzy
query.

*Reverses if:* typo candidates start winning on queries whose in-order reading was
right. The gate is the lever: it compares evidence, not totals. *Gate dropped in D24*:
once side features scale with match quality, totals compare evidence, and the gate only
hid near misses that ranked below the in-order reading anyway.

## D15 — Letters matched before a word start earn no credit

**Adopted**, 2026-09-26. Same harness as D12 and D14.

*The weakness.* `align` requires every word after the first to be entered at its
start, but the first matched letter may land anywhere. So the only scattered match
it allows is one that begins inside a word and picks letters there before reaching
a boundary: `testag` → `ac[t]iv[e]Storage`. Those letters earned the same base
credit as letters at word starts, and a large module's kind and extent then
carried it past names that actually read as the query.

*The rule.* The DP tracks whether the alignment has matched a word start yet.
Letters before that earn no base credit, and neither do their boundary bonuses;
gap and contiguity scoring are unchanged, so a contiguous run inside a word
(`cache` in `Precache`) still counts for something. The penalty is graded by the
alignment itself: one stray leading letter costs little, several cost more, and an
alignment that starts at a boundary is untouched. There is no threshold.

*Result, on top of D14, against today.* Source at #1 916 → 920, top 10 1,347 →
1,361, found 1,568 → 1,588. 83 sources move up and 5 down; no source leaves the top
10 and none loses #1 beyond D14's two ambiguous cases. The two-state table left
the query phase flat (7.0 → 7.1 ms median).

## D16 — A warm child's "nothing moved" spares the next hits the spawn

**Adopted**, 2026-09-26. Release build, rails (3.3k indexed files) and discourse
(14.4k), isolated DB. Each run is bursts of 20 back-to-back exact searches, with
the two builds interleaved burst by burst. Between bursts the harness waited for
every `--warm` child to exit. Other work kept the machine loaded throughout
(load average 20–45), so absolute walls are inflated and vary between runs. The
direction held in every run.

*The cost.* Since b7678d6 every hit on a complete repo spawns `rq --warm`, which runs
`git status` and usually exits having found nothing. The parent pays for the spawn.
A burst's searches also compete for CPU with the children's `git status`, which grows
with the worktree.

*What was built.* When the child finds nothing moved, it records the verdict in `meta`
with a stamp: checkout root, HEAD commit (which must still be the indexed one) and the
`.git/index` mtime in nanoseconds. A hit reads the stamp back and skips the spawn when
it matches and the verdict is under 10 s old (`RQ_WARM_RECHECK_MS`). The read is two
small file reads, a stat and a meta read, 0.1 ms in `--profile`. The window starts
*before* the child's `git status`. The stamp is read *after* it, because status can
rewrite `.git/index` itself. Unchanged:
- A miss still checks inline.
- The single-flight lock and the dirty-worktree rule (a101921) work as before.
- A sweep writes no verdict, so the hit after a real change still spawns a child to
  confirm.

| wall to exit, 20-search bursts | before p50 / p90 | after p50 / p90 |
|---|---|---|
| rails, clean (3 runs) | 9.6–12.8 / 16.7–46.6 ms | 9.3–12.5 / 15.7–42.7 |
| rails, dirty but indexed (2 runs) | 6.9–20.3 / 9.9–57.9 | 5.9–17.1 / 8.0–49.7 |
| discourse, clean (3 runs) | 12.0–18.5 / 29.2–37.1 | 8.5–12.1 / 14.8–21.1 |
| discourse, dirty but indexed (2 runs) | 22.0–24.1 / 39.8–46.7 | 14.7–16.0 / 24.4–33.2 |
| burst to quiet (last child exits), median | 30–76 ms | 21–41 ms |

On rails the paired median drops 0.3–0.5 ms clean and 1.0–3.2 ms dirty. Each
discourse child's `git status` is heavier, and there the median drops by about a
third and p90 by about half. Output and exit codes are identical.

*What the window allows.* Every git operation changes the stamp, so the next hit
spawns. Commit, checkout, reset and pull move HEAD. Merge, stash and `git add`
rewrite `.git/index`. An unstaged edit to a tracked file touches nothing in `.git`,
so the window is what catches it: the first hit more than 10 s after the verdict
spawns the child. Until then the edit can only hide a symbol in a file that isn't
among the hits, because a miss checks inline and a top hit's file is revalidated on
read. New untracked files were never seen by the child (`git status
--untracked-files=no`), so they are no worse off. The only usage evidence is a small
sample from local agent transcripts:
- 12 of 23 gaps between consecutive searches were under 10 s.
- 1 of 25 searches came within 10 s of an edit.

*Why this isn't D7's rejected pre-lock check.* D7 moved the child's `git status` ahead
of the lock, so children ran it concurrently. Here the parent reads a stored verdict and
forks nothing. Fewer children run, not more, and the lock still serializes the ones that
do.

*Rejected:*
- **Catching bare edits without a window.** Only a stat of every tracked file sees
  them. That is the work `git status` does, and it would move the child's cost into
  the parent.
- **Stamping before `git status`.** On a freshly written tree (the e2e fixture),
  status's racy-entry refresh rewrote `.git/index` after the stamp was taken, so the
  next hit spawned anyway.
- **Reusing the branch-files stamp.** It holds whole-second mtimes of `.git/HEAD` and
  `.git/index`. A commit updates the branch ref, not `.git/HEAD`. A whole second is
  also coarse next to a burst of searches.

*Reverses if:* staleness from an unstaged edit shows up in real use (shrink the
window first), or spawning gets cheap enough that the stamp isn't worth its window.

## D17 — Constants in Go, Python and TS/JS: what counts, per language

**Adopted**, 2026-09-26. Recall harness (D12) against main, release builds.

Ruby and Rust already emitted `constant`. Each of the other plugins now does too,
with the rule each language's own syntax supports:

- **Go:** package-level `const` (single, grouped, `iota`), one symbol per bound
  name at its spec's line. **Package-level `var` is out.** It is mutable state,
  and `constant` would mislabel it. The cost is the `var ErrFoo = errors.New(…)`
  sentinels, which are constant in all but name and are real jump targets.
- **Python:** an `UPPER_SNAKE` assignment at module or class level (annotated,
  tuple and chained forms too), parented by its class. Python has no `const`, so
  the naming convention is the only declaration of intent. Lowercase module
  variables are state. A single capital (`T = TypeVar("T")`) is not a constant.
- **TS/JS:** every module- or namespace-level `const` that is not a function
  (already emitted as one) and not a `require(…)` binding, **whatever its
  casing**. Plus a class's `static readonly` field. Out: `let`/`var` (mutable,
  as in Go), destructuring (binds names, defines nothing), anything below module
  level, and enum members (the enum is the target; Rust doesn't index variants
  either, and `Red`/`None`/`Default` would collide everywhere). *Reversed by
  D37:* members are now `variant`s, as Rust's are.

*Why all `const`s in JS, not just `UPPER_SNAKE`.* In JS the keyword is the
declaration. `export const router = createRouter()`, `const Button =
styled.button`, `export const store = configureStore(…)` are definitions people
jump to, and their casing says nothing about that. Measured against an
`UPPER_SNAKE`-only build of the same change:

| vs main | sources down | lost #1 | lost top 10 |
|---|---|---|---|
| all module-level `const` (adopted) | 45 | 2 | 2 |
| `UPPER_SNAKE` only | 39 | 1 | 1 |

Of 2,314 sources. Both runs gained nothing: every source was sampled from main's
index, so a new definition can only push one down. Every loss is in discourse's
JS and each is ambiguous rather than wrong: `boo*met` now finds
`BOOLEAN_METHODS` over `bookmark_metadata`, `logchannel` finds `LOG_CHANNEL`
over `LOGS_CHANNEL`, and the camelCase increment is `tes*pag` → `themeTestPages`
and `rnscrp` (`run_script` #10 → #11). Discourse gains 1,413 JS/TS constants
(1.9% of its symbols; 436 not upper-case). The camelCase rule costs 6 slips and
one ambiguous #1.

*Indexing throughput* is unchanged within noise (median of 5 fresh indexes each,
interleaved, load average about 20): django 1.08 → 1.09 s (+5% symbols), twirp's
vendored Go 0.12 → 0.13 s (+30%, mostly generated protobuf consts), discourse
4.39 → 4.20 s.

*Reverses if:* camelCase consts crowd real answers in use (drop to
`UPPER_SNAKE` for JS; the table is the price), or a `variable` kind joins the
model, which would be the honest home for Go's `var` sentinels.

## D18 — `--anchor`: rank from the position a query is asked from

**Adopted**, 2026-09-26. Recall harness (D12) plus a new anchored set, release builds,
against main.

A query now says where it is asked from: `--anchor FILE:LINE[:COL]`, an editor's cursor
or the file an agent is reading. Two additive features, both boosts, never filters:

- **`enclosing`**: the innermost definition whose `line..end_line` span holds the
  anchor line gives a scope chain (`Shop::Widget#persist` → `shop, widget, persist`).
  A candidate whose `parent` is a leading run of that chain earns 60 per shared level,
  capped at 180. A bare `save` inside `Widget` then prefers `Widget#save`.
- **`proximity`**: 90 in the anchor's own file. Otherwise 60 in its directory, halving
  per directory step between the two and dropped below 5. Anchor's repo only.

Both read only stored spans and parents, so no language logic reaches the core. The
anchor file comes from the index when its stored mtime matches, else a live parse,
because an editor's file is often dirty or new. That costs 0.1–0.3 ms from the index and
about 2.6 ms for a live parse of a 1,900-line file. rq records no inheritance, so a
method the enclosing class inherits earns nothing from `enclosing`.

*The set.* `script/recall/anchored.tsv`: 446 Ruby call sites (190 rails, 256 discourse).
Names were sampled from those defined at least twice. The truth is the one definition
`trekr --def` resolves the call to at confidence 0.9 or more, ranked by location.

| 446 call sites | #1 plain | #1 anchored | top 10 plain | top 10 anchored |
|---|---|---|---|---|
| all | 213 (47.8%) | 351 (78.7%) | 432 (96.9%) | 439 (98.4%) |
| truth in the anchor's file (276) | 115 (41.7%) | 258 (93.5%) | 269 | 276 |
| truth elsewhere (170) | 98 (57.6%) | 93 (54.7%) | 163 | 163 |
| bare/implicit call (303) | 131 (43.2%) | 273 (90.1%) | 296 | 303 |
| `Const.call` (82) | 51 | 50 | 80 | 80 |
| `local.call` (47) | 25 | 22 | 42 | 42 |

170 sources moved up and 9 down. Most of the gain is the 62% of call sites whose
definition sits in the anchor's own file, which is what implicit Ruby calls mostly are.
Where it doesn't, the anchor costs 5 #1s and no top 10s. The 9 losses are the two known
limits:
- **An inherited method.** `read_message` inside `MessageEncryptor` runs a prepended
  module's.
- **A call on another class, asked as a bare name, from a class that defines the same
  name.** `TopicSubtype.notify_moderators` from inside `Topic`. `rq TopicSubtype.notify_moderators`
  is the query for that.

*Unanchored ranking is unchanged.* The full recall run against main changed 0 of 2,372
top 10s (1,132 / 1,602 / 1,886 #1 / top 10 / found, both). `--json --limit 0 --explain`
over 300 rails queries on one shared index is byte-identical: 26,557 rows.

*Weights.*

| variant | #1 | top 10 | #1, truth elsewhere |
|---|---|---|---|
| adopted (60/180, 90/60) | 351 | 439 | 93 |
| `enclosing` only | 347 | 437 | 91 |
| `proximity` only | 344 | 436 | 93 |
| both at half weight | 352 | 438 | 95 |

Each signal alone gets most of the gain, because in Ruby the enclosing class and the
same file usually coincide. Both are kept: `enclosing` reaches a class reopened or
`impl`-ed in another file, and `proximity` serves top-level functions (Go, JS) with no
enclosing definition. Half weights measure the same, but the harness zeroes `recency`,
which spreads 0–120 in real use. The anchor is a deliberate signal and should not lose
to a file's mtime, so the weights sit at `recency`'s scale, below `branch`'s 180 per
file, and well under the gap between match tiers.

*Rejected:*
- **Filtering to the anchor's scope.** Navigation, not search: the definition you want
  is often the inherited or external one rq can't see.
- **Inferring the receiver from the source line.** That is a language's semantics, and
  trekr's job.

*Reverses if:* an inheritance model lands (then `enclosing` should walk ancestors), or
anchored use shows the same-file boost crowding out a better definition elsewhere
(shrink `proximity` first, since `enclosing` carries the scope case alone).

## D19 — Only word joiners are separators: `save!` is not an exact `save`

**Adopted**, 2026-09-26. Recall harness (D12) and the anchored set (D18), release builds,
against main.

The separator-insensitive exact match compared names with every non-alphanumeric
character dropped. So `save!`, `valid?` and `name=` were exact matches for `save`,
`valid` and `name`, 50 behind the real one (`separators -50`). In rails,
`rq 'ActiveRecord::Persistence#save'` scored `save` 1456 and `save!` 1401, confidence
0.61, and `--show` fell back to the list on a name typed exactly.

Now only the word joiners `_`, `-` and `.` may be left out. Any other character is part
of the name, so `save!` is a prefix match for `save` (699), and `save` scores 1456 at
confidence 1.00. `save!` still finds `save!` exactly. The rule is about characters, not
languages: `!`, `?` and `=` only turn up in the names of languages that allow them.

| 2,314 sourced queries | #1 | top 10 | found |
|---|---|---|---|
| main | 1,132 | 1,602 | 1,886 |
| adopted | 1,133 | 1,602 | 1,886 |
| also separator-insensitive prefix | 1,139 | 1,599 | 1,881 |

Adopted: 2 up, 1 down, top 10 changed in 8 of 2,372 queries. The one loss is `hasicon`
for `has_icon?`, #1 → #10, now fuzzy rather than exact-with-separators. It left out
both the joiner and the `?`, and main already reads a separator-less *prefix* as fuzzy
(`parsefil` for `parse_file`). Anchored call sites are unchanged: 351 #1, 439 top 10
of 446.

*Rejected: separators left out of a prefix too.* That keeps `hasicon` at #1, and gains 7
#1s overall. But it loses 3 top 10s and 5 found (`setview` for `setup_view` now finds
only `set_view_paths`). A separator-less prefix counts as a literal match, which
suppresses the fuzzy tail (D12) where main kept it. That's a change to what counts as
literal, with ambiguous queries on both sides, not a fix for sigils.

*Rejected: a `sigil` penalty on an exact match.* That needs a list of sigil characters in
the core, and a size to tune. Reading them as part of the name gets the same result from
the prefix tier.

*Reverses if:* separator-less prefixes are taken up on their own merits (the rejected row
is their price), or a language has names where a non-joiner punctuation character is
routinely left off when typing.

## D20 — Storage audit: trigram positions dropped; durability and page size left alone

**Decided**, 2026-09-26. Release builds, cold and incremental rails indexes plus searches
from inside rails, 5 reps interleaved build by build on a shared machine (load 10–15).
Sizes are from `dbstat`, on a rails + discourse index (126k symbols, 34.7 MB) and one of
nine repos (171k symbols, 43.2 MB).

*Where the bytes are* (rails + discourse, before):

| object | MB | share | rows | avg payload |
|---|---|---|---|---|
| `symbols` | 12.1 | 37% | 126k | 89 B |
| `symbols_fts_data` (trigram postings) | 6.3 | 19% | | |
| `idx_symbols_repo_name` | 3.9 | 12% | 126k | 25 B |
| `idx_symbols_name_lower` | 3.7 | 11% | 126k | 23 B |
| `files` + its `(repository_id, path)` key | 3.7 | 11% | 18k | 102 B |
| `idx_symbols_file` | 1.5 | 5% | | |
| `symbols_fts_docsize` | 1.2 | 4% | | |
| everything else (`usage_daily`, `meta`, …) | < 0.1 | | | |

*Adopted: `detail=none` on the trigram table.* Recall's `MATCH` is an OR of single
quoted trigrams, which never reads token positions, and positions were most of the
postings. Candidates come back in the same rowid order, so output can't move; checked
byte-identical on the benchmark queries and on the full recall set (`make recall`, no
source moved). The cost is a constraint, not a regression: a `MATCH` on anything longer
than one trigram is a phrase query, which `detail=none` refuses (one test used one).

| rails, cold index | before | after |
|---|---|---|
| database | 15.1 MB | 12.3 MB (−19%) |
| FTS sync (serial, after the parse) | 94 ms | 68 ms |
| cold index total | 658 ms | 631 ms (inside the noise) |
| one-file refresh, writes | 0.5 ms | 0.6 ms |
| fuzzy query phase (`conpool`, `actconn`, `sleect`) | 4.4 / 6.2 / 12.4 ms | 4.4 / 6.1 / 11.9 |

On the nine-repo index the postings go 7.7 → 3.0 MB. Schema v15 recreates the table and
rebuilds it from `symbols` (0.25 s at 171k symbols); nothing is re-parsed. SQLite
doesn't shrink the file, and later writes reuse the freed pages.

*Rejected, measured flat:*
- **`synchronous=OFF`.** In WAL with `NORMAL`, a commit doesn't `fsync`; only a
  checkpoint does. Cold total 638 vs 658 ms (control), one-file writes 0.5 ms both, the
  per-search usage write 0.5 vs 0.6 ms. Nothing to buy with the durability, even though
  every byte can be rebuilt. D13 already found the usage write's tail is CPU, not I/O.
- **8 KB or 16 KB pages.** Size within 0.5%, FTS sync −14 ms at 16 KB, queries within
  ±0.3 ms. Not worth a setting that only a fresh database can take.
- **`temp_store`, checkpoint policy.** Already `MEMORY` and the default auto-checkpoint;
  the last connection checkpoints and removes the WAL at close, and nothing in the
  profile waits on either.

*Rejected, measured and not worth it:*
- **Dropping `idx_symbols_name_lower`** (12% of the database, and 18% off the writer on a
  cold rails index: 231 → 189 ms, overlapped with parsing). Every name query joins
  `repositories`, so the planner already seeks `(repository_id, name_lower)` once per
  repo, with or without planner stats. The one exception is the unscoped first-letter
  net (`-a`, or a search outside any repo), whose inner query has no join. Without the
  index it needs a skip-scan plus a sort to keep its name order. Output stayed
  identical, but on the nine-repo index (7 interleaved reps) that net's recall got
  slower: `usr` +5 ms, `acn` +6, `sleect` +4 to +8, `tes*lim` +12 to +16. Those
  unscoped searches are already the slowest ones rq runs.
- **Interning `kind`, `language`, `visibility`** as small integers. They're ~17 of a
  symbol row's 89 bytes, so about 6% of the database. That would touch the write path,
  the candidate decode, the path layer's `kind IN (…)` and the `rq_keep` signature, all
  to shrink the database with no speed gain (D2: materializing a row costs ~1 µs of
  which a column is noise).
- **Dropping the `name_lower` column** for an index on `lower(name)` (~7%). SQLite's
  `lower()` folds ASCII only and the indexer uses Rust's full Unicode `to_lowercase`,
  so non-ASCII names would stop matching the same way. A custom collating function
  would make the database unreadable to anything that hasn't registered it.
- **`WITHOUT ROWID`.** The only key-only tables are `usage_daily` and `meta`, one page
  each.
- **Removing the trigram table.** After `detail=none` it's 3.6 of ~31 MB, and it's the
  only fuzzy net for a query longer than six characters: the first-letter net stops
  there, and D12 measured the scan alternatives at linear cost. D21 tried an fst
  instead.

*Reverses if:* a query needs a real substring or phrase `MATCH` (then `detail=column`
buys nothing either: it measured 6.1 MB against 6.2). The name index goes if unscoped
fuzzy search gets a net that doesn't need name order across repos.

## D21 — An fst over names as the fuzzy net: rejected, slower than FTS

**Rejected**, 2026-09-26. Spike on branch `storage-fst`: rails + discourse at the pinned
recall commits, release build, interleaved query by query against FTS (load 15–36, so
the ratios are the result, not the milliseconds).

*What was built.* One `fst::Map` per repo from `name_lower` to symbol ids (shared names
point into a postings array). It was stored as a blob, built from the
`(repository_id, name_lower)` index in name order, and walked with an automaton for
today's two broad nets together: holds any of the query's trigrams, or starts with its
first letter (≤ 6 characters). The ids then went through the same `rq_keep` filter and
cap as today. The nets have no window, so this is today's recall minus truncation.

*Recall is nearly the same.* 8 sources up, 6 down, the top 10 changed in 12 of 2,372
queries. #1 held at 1,133, top 10 went 1,602 → 1,601, and found went 1,886 → 1,883.
The one lost top 10 is `tes*tra` (#9 → gone). Its complete net passes more than 8,000
rows through the filter, so the cap cuts in id order rather than the order the old
window read. Anchored call sites were unchanged (351 #1, 439 top 10).

*Latency is worse everywhere.* A trigram can sit anywhere in a name, so the automaton
can prune nothing, and the walk visits every key. For rails (32k distinct names),
streaming all of them costs as much as the whole FTS recall.

| recall, median ms | FTS | fst |
|---|---|---|
| rails `usr` / `conpool` / `sleect` / `twdl` | 4.7 / 10.5 / 16.0 / 27.0 | 20.6 / 23.9 / 30.0 / 37.2 |
| discourse `usr` / `conpool` / `sleect` / `twdl` | 10.1 / 11.0 / 29.8 / 10.4 | 47.5 / 44.4 / 50.8 / 41.4 |

Output was byte-identical on all 16 of those queries. The cost is linear in the repo's
distinct names, which gives up D3's property that recall doesn't grow with the corpus.
FTS postings grow with the matches.

*Size is a wash.* Rails' fst plus postings is 785 KB against 1.7 MB of trigram
table after D20. That's ~7% of the database, for a slower net.

*Freshness would add machinery.* An fst is immutable. Rebuilding one from the name index
cost 76 ms for rails, paid by every warm that changes a file, and until then the names
just edited, the likeliest query, are invisible to fuzzy recall. The workable design is
a base fst plus a delta of symbols above a watermark id. That needs `AUTOINCREMENT`,
since a re-indexed file otherwise reuses ids below the watermark, plus a background
rebuild threshold. That's a second recall path for no gain.

*Where an fst does win, and why it isn't enough.* A Levenshtein automaton prunes: at
distance 1 it walked rails in 0.1–0.5 ms. But typos are already rq's best row (94.5% #1,
97.6% top 10 through the trigram net), and prefix and exact are B-tree seeks that cost
0.2–0.4 ms.

*Reverses if:* a net that *can* prune (Levenshtein, or a prefix-anchored abbreviation
automaton) replaces a broad net rather than joining it. Or the corpus grows until FTS's
postings, not the row decode, dominate recall (D3's reversal), and a sharded or
per-repo fst beats per-repo FTS tables.

## D22 — Errors exit with sysexits codes, apart from every verdict

**Adopted**, 2026-09-27.

Before this, clap's usage errors exited `2`, the code rq gives `warming`, and rq's own
errors exited `1`, the code it gives a miss. A script branching on the number read a
typo'd flag as "ask again" and retried it forever, and read an unopenable index as "this
symbol does not exist" — the confident wrong answer the warming code exists to prevent.
The README told callers to branch on `kind` instead, which only a JSON caller can do.

Now each code means one thing:

| Exit | Meaning | `kind` |
|---|---|---|
| 0 | matched | |
| 1 | miss (`no_match`, `scope_not_found`) | |
| 2 | no answer yet (`warming`, `interrupted`) — ask again | |
| 64 `EX_USAGE` | the command line is wrong | `usage` |
| 66 `EX_NOINPUT` | a file the command names doesn't exist | `not_found` |
| 69 `EX_UNAVAILABLE` | no git host, editor or browser to hand off to | `no_remote`, `launch` |
| 70 `EX_SOFTWARE` | rq couldn't render its own output | `internal` |
| 74 `EX_IOERR` | the index can't be opened, read or written | `database`, `index` |

*Why sysexits.* It is the only convention for error codes a reader might already know,
and its range starts above anything a verdict will ever need. `64` was the user's call
and nothing argued against it: it sits clear of the shell's reserved `126`–`128+n`.

*Why a code per remedy, not per `kind`.* The number is for the caller that can't read
JSON, and what that caller needs is what to do next. `database` and `index` are both "rq's
storage failed; look at the disk or `RQ_DB`", and `no_remote` and `launch` are both "the
thing rq hands off to isn't there". `kind` still tells them apart for a JSON caller.

*Why not `2` for usage, as clap and most Unix tools do.* `2` already means ask again, and
the whole value of that code is that a caller can retry on it blindly. A retryable code
that is sometimes a typo is not retryable.

`Failure::exit_code` is the one mapping, and the JSON `code` is read from it, so the
object and the process can't disagree. The VS Code extension already treated anything
but 0–2 as an error. It now also reads an older rq's exit-2 JSON error as an error, not
as warming.

*Reverses if:* a caller shows up that needs two errors under one code told apart without
JSON — split that code, never reuse `1` or `2`.

## D23 — A name index for fuzzy recall: built, exact, and the default since D24

**Built behind `RQ_RECALL=scan`**, 2026-09-27; **the default** later that day, once D24
fixed the ranking below (final numbers at the end of D24). `RQ_RECALL=fts` forces the
old nets, which also remain the fallback while a repo's index is missing or rebuilding. Rails and discourse at the
recall pins, release builds, every timing interleaved against main on a shared machine
(load 5–20). How it works is in [NAME_INDEX.md](NAME_INDEX.md), along with the spike it came from.

*What.* Per repo, a 40-byte signature for every distinct symbol name and every file (signed
by its stem): which characters it holds, a Bloom filter of the character pairs a query can
step across under `align`'s rules, and a typo key. Recall screens every signature,
verifies the survivors with the scorer's own chain, and fetches rows only for what `score`
accepts. It replaces the first-letter net, the trigram net, the path `LIKE` net, `rq_keep`
and `NET_WINDOW`. This is D21's reversal clause: a net that prunes, replacing the broad
ones rather than joining them. The spike's pair postings were 2–6× faster again at these
sizes, but need a base, a delta and a background rebuild. The scan is append-only, and the
postings can be layered on the same `transition_pairs` later.

*Exact, and tested as exact.* A property test compares the index with rq's real `score` on
the harness's queries and names, plus derived and edge-case ones (non-ASCII, sigils,
acronyms, a name longer than the bit-parallel verifier takes). An ignored test runs every
harness query against every name in rails (32,987) and discourse (44,708): **0
disagreements over ~92M pairs.** D12's recall test now asserts that the index's candidates
are exactly what `score` takes from every row in its store. The format stamp,
`NAME_INDEX_FORMAT`, rebuilds an index written under other matching rules.

*Storage: SQLite, not a mapped file.* Measured in process with a fresh connection or
mapping per query, over all 2,372 harness queries:

| | median | p90 | p99 |
|---|---|---|---|
| in memory (floor) | 172 µs | 628 | 2,564 |
| flat file, mapped per query | 280 | 730 | 2,663 |
| SQLite chunks of 512, fresh connection | 540 | 1,008 | 3,044 |

The file is ~0.26 ms faster. SQLite gets appends in the symbols' own transaction, crash
safety, and `--drop` and a replaced `RQ_DB` for free. The file would need a cross-process
publish protocol, a way to reconcile names committed to SQLite but never appended, and
its own lifecycle. Chunk size (256, 1,024, 4,096) moved the scan by under 10%.

*The path net had to go into the index too.* With only the name index plus the old `LIKE`
net, D12's recall test failed: `widgetcontroller` lost `Widgets` in `widget_controller.rb`,
a primary definition named only by its file, which the trigram net used to carry in
through `rq_keep`'s stem branch. D12 counted 131 top-10 hits from such definitions. Files
are the second key kind, and every primary kind counts, where the `LIKE` net took only
classes and modules.

*Recall (`make recall`, main against scan).*

| | source #1 | top 10 | found |
|---|---|---|---|
| main | 1,133 (49.0%) | 1,602 (69.2%) | 1,886 (81.5%) |
| scan | 1,218 (52.6%) | 1,677 (72.5%) | 1,991 (86.0%) |

`abbr2` carries it (#1 119 → 212, found 272 → 378). `consonants` loses (#1 108 → 103, top
10 235 → 219), and so does `typo` (#1 394 → 391). 110 sources move up and 258 down. Anchored
call sites are identical in every cut (351 #1, 439 top 10 with `--anchor`): they are defined
names, answered by the exact and prefix layers. Two runs gave the same losses.

*Why it isn't the default: every loss is ranking, and read.* 14 sources lost #1 and 33 the
top 10 (46 queries). Every source is still recalled. They are weaknesses the capped nets
hid by never holding the competitor, as D12 found:
- **The test-path cliff, 22 (5 lost #1).** The source is in a test file, and complete
  recall almost always holds *some* non-test name with the letters in order, which the
  −400 penalty then ranks above it however weak its match. `coclfi` →
  `delete_action_cable_files_skipping_action_cable` (fuzzy 15) over `ConditionalClassFilter`
  (103); `tstwrt` → `Start`, a near miss that joined because every in-order hit was a test
  (score ≤ 0, so D14's bar fell to nothing). D12 accepted this for three queries and
  rejected a proportional penalty; at 22 it needs another look, probably a bar on name
  evidence like D14's.
- **Side features over name evidence, 22 (7 lost #1).** A scattered match wins on extent,
  kind, `path` and depth: `fipuno` → `BackfillPushNotificationLevel` (fuzzy 65 + extent 35
  + kind 15 + path 16) over `find_published_node` (109 + 11): a 44-point lead in name
  evidence loses to 55 points of side features. `lclztn` falls from #5 to #51 under 118
  hits.
- **D14's gate, 1.** `tets_br` loses `test_br` from its results: `test_sub_regions` holds the
  letters in order at 114 against the transposition's 102, so the near miss never joins.
- **The query's `_`, 1.** `_dshrz` now ranks the public `dasherize` over `_dasherize`;
  `align` ignores the query's separators.

*Latency.* 395 queries (every sixth, all types), 3 reps interleaved, load 8–10, ms:

| | main | scan | this build, FTS |
|---|---|---|---|
| recall median / p90 / p99 | 9.4 / 22.9 / 30.8 | 0.90 / 2.3 / 8.3 | 9.6 / 24.5 / 31.9 |
| first answer median / p90 / p99 | 12.3 / 27.9 / 40.1 | 1.9 / 4.2 / 14.5 | 12.4 / 29.0 / 39.1 |
| wall median | 32.7 | 31.8 | 32.7 |

Recall's median is 0.8–1.3 ms for every query type, against 6–14 ms. Wall doesn't move:
the git check after the answer dominates it (D13's point). The FTS column is this build
without the switch: keeping the index costs nothing at query time. `make recall --bench`
(58 hand queries, 5 reps) agrees: query phase 9.1 → 1.9 ms, first answer 10.7 → 3.3.

*Costs.* The database grows 29.7 → 36.9 MB (+24%) on rails and discourse, `name_sigs`
7.2 MB: signatures 3.8, keys 2.7, the rest page overhead. Dropping FTS gives back 3.7. A
cold index adds a serial rebuild about as long as the FTS sync: 55–71 ms on rails
(FTS 62–80), 89–124 on discourse, 5–10% of the pass; signing is half of it (~0.8 µs a
key, allocating). A one-file write of 20 symbols, five of them new names: 480 → 551 µs
median (p90 602 → 686). Appends first re-signed the whole last chunk, which cost +200 µs;
they now keep its signatures.

*Rejected:*
- **The mapped file**, above.
- **Keeping the `LIKE` path net**, above: it loses path-only hits the nets had.
- **Pair postings now.** 2–6× faster in the spike, needing machinery the scan doesn't.
  Revisit at a million names, where the scan's median is ~5 ms.

*Reverses if (becomes the default):* the test-path and side-feature losses are fixed as
ranking changes of their own, measured on this harness with `RQ_RECALL=scan`, and the
losses left are ambiguous or deliberate. Then the FTS table and its triggers go in a
migration, which has to build every repo's index first. *Reverses entirely if:* a way to
match can't be expressed as transitions between a name's characters, or a matching rule
changes in a way the property test can't keep the pairs in step with.

## D24 — Ranking for complete recall: name evidence first

**Adopted**, 2026-09-27. D23's name index recalls every name a query can match, and its
46 losses were all ranking: weaknesses the capped nets hid by never holding the
competitor. Each fix below is its own commit, measured with `make recall` against the
commit before it, under both `RQ_RECALL=scan` and the FTS nets, with `--anchored`. An
offline re-ranker over `--explain` output (every hit, unrounded) reproduced the harness
exactly and screened the variants; the chosen one was then measured for real.

### 1. Definition shape scales with match quality

*The weakness.* `kind`, `extent`, `path`, `depth` and `private` were sized as
tiebreakers between exact matches (1000), where they are small. On a fuzzy match, whose
evidence runs from about 30 to 200, they decide: a class carries extent, kind and a file
named after it (~65), a method about 11. `fipuno` answered `BackfillPushNotificationLevel`
(fuzzy 65) over `find_published_node` (109), and `lclztn` sank `localizations` to #51 under
Localization* classes.

*The rule.* Each of these is multiplied by `match_quality` (exact 1.0, prefix 0.9, glob
0.7, fuzzy 0.30–0.65, path-only 0.25). They keep full weight between exact matches, and on
a fuzzy match they shrink to about a third: still enough to order names that read as the
query about equally well. A path-only hit's `path` is its evidence and stays whole.

| 2,314 sourced | scan #1 | top 10 | found | FTS #1 | top 10 | found |
|---|---|---|---|---|---|---|
| before | 1,218 | 1,677 | 1,991 | 1,133 | 1,602 | 1,886 |
| scaled | 1,280 | 1,716 | 1,991 | 1,190 | 1,624 | 1,886 |

Scan: 373 up, 73 down. Anchored call sites unchanged (351 #1, 439 top 10 with
`--anchor`), in both modes: they are exact matches, where the scale is 1. Of the 13 lost
#1s, 12 are ambiguous by name — the new #1 reads as the query at least as well
(`fity`: `file_type` 96 over `field_type` 92; `docbaspac`: `docker_base_packages` 186 over
`dockerfile_base_packages` 170; `chngls`, `fndprv`, `mgrtps` and the rest), and the
side features that used to carry the source are now too small to. The 13th, `subtes`, is
the test-path cliff (part 2). Of the 5 lost top 10s, `chatest` is the cliff, `tstlft` and
`tstdlg` are ambiguous by name, and `tstwhr` and `dscvry` are within 5 points of name
evidence, which side features still decide. FTS loses the same queries plus `deauco`
(ambiguous: `DEFAULT_*` constants read as `deauco` better than `DECRYPTED_AUTH_COOKIE`).

*Rejected, screened offline under scan:*
- **Weighting the name instead** (fuzzy × 2: 1,259 #1, 15 lost; × 3: 1,279, 20 lost). A
  constant is the same scale without the grading, and it moves the fuzzy value that
  `match_quality` and confidence read.
- **Capping side features at a share of the fuzzy value** (0.25–0.75): 1,229–1,259 #1,
  and a cap is a kink where the scale is a line.
- **Dropping `path` on a name match** (it restates a class's name): 1,228 #1, 37 lost
  top 10s. The file still helps.

### 2. An approximate match in a test gives up a share of its evidence

*The weakness.* A definition under a test path took a flat −400, sized to clear the gap
between an exact and a prefix match. Complete recall almost always holds some non-test
name with the query's letters in order, however weak, so the cliff put it first:
`coclfi` answered `delete_action_cable_files_skipping_action_cable` (fuzzy 15) over
`ConditionalClassFilter` (103), `tefofo` `protect_from_forgery` (58) over `test_form_for`
(130). D23 counted 22 such losses.

*The rule.* A fuzzy or typo match in a test loses 0.4 × its name evidence, capped at 400;
a literal match (exact, prefix, glob, constructor) and a path-only hit keep the cliff. To
outrank a match outside tests, a test definition must read as the query 1.67× better.

This is D12's rejected formula, and it now works because of part 1. D12 found it flooded
fuzzy results with test definitions: scaling a test match's evidence by 0.6 compresses the
name differences among tests, and full-weight side features then decided between them.
Screened offline, without part 1 the share gives 1,232 #1 and 35 lost top 10s; with it,
1,303 and 7. A smaller flat penalty for fuzzy matches (40–100) scored about the same, but
isn't graded: it treats a test match that reads as the query perfectly and one that barely
does alike.

| 2,314 sourced | scan #1 | top 10 | found | FTS #1 | top 10 | found |
|---|---|---|---|---|---|---|
| before (part 1) | 1,280 | 1,716 | 1,991 | 1,190 | 1,624 | 1,886 |
| share | 1,303 | 1,741 | 1,990 | 1,207 | 1,640 | 1,885 |

Scan: 134 up, 33 down; one lost #1 and two lost top 10s. `ststmico` and `tstcrr` are
near-ties among test definitions (168 against 164, 97 against 96), where the share's
compression lets extent decide. `twedele` loses `tweedle` from its results: every
first-pass hit used to score ≤ 0 under the cliff, which let every near miss join (D14's
fallback); now `tweedle_deedle` scores above zero and sets the bar. Part 3 is that gate.
FTS: no lost #1, the same two top 10s. Anchored unchanged: their truths are exact matches.

### 3. Every near miss joins, and ranks on its score

*The weakness.* D14 let a near miss join only if its name evidence was at least the best
in-order match's, because kind, extent and recency otherwise carried weak guesses in
(`shft` → `Sheet`). With nothing above zero, every near miss joined. Complete recall
nearly always holds a name with the letters in order, so the bar rarely fell: `tets_br`
dropped `test_br` (typo 102) because `test_sub_regions` holds the letters at 114, and
after part 2 `twedele` dropped `tweedle` the same way. The old fallback had been doing
the work only because the test cliff pushed every first-pass hit below zero.

*The rule.* Without a literal hit, every near miss joins and ranks on its total. Part 1
made that total compare name evidence first, which is what the gate was for; a near miss
that reads worse than an in-order name now ranks below it rather than vanishing.

| 2,314 sourced | scan #1 | top 10 | found | FTS #1 | top 10 | found |
|---|---|---|---|---|---|---|
| before (part 2) | 1,303 | 1,741 | 1,990 | 1,207 | 1,640 | 1,885 |
| no gate | 1,303 | 1,750 | 2,000 | 1,207 | 1,648 | 1,894 |

No source lost #1 or the top 10 in either mode, and no hand-picked query's #1 changed
(D14's `shft`, `updget`, `cmlz` among them). 10 sources move down, by one to eight
places as near misses join the list: two stay in the top 10 (`updget` #3 → #8, `fedete`
#5 → #6), and the rest were already past it. `tets_br` and `twedele` find their sources again. Anchored
unchanged.

### 4. A leading sigil is read as typed

*The weakness.* `align` reads only a query's letters and digits, so `_dshrz` is `dshrz`,
and the public `dasherize` (fuzzy 83) outranked `_dasherize` (62): its `d` sits at index
0 and earns the start bonus, where `_dasherize`'s sits at 1. Typing the underscore is a
deliberate request for the internal name.

*The rule.* When the query and a name begin with the same run of non-alphanumeric
characters, the fuzzy value aligns both without it and adds 10 per character, what `align`
credits one matched letter. `_dasherize` scores 92 against `dasherize`'s 83. It changes the
value only, never what matches, so the name index is untouched: the exhaustive
index-against-`score` test still agrees on every harness query and name.

*Result.* Scan: `_dshrz` back to #1 (1,303 → 1,304), nothing else moved. FTS: no change,
as its capped net never held `dasherize` for this query. Anchored unchanged.

*Rejected:* a penalty on names *without* the sigil. It says the same thing about the
query as a bonus does, charged to every other candidate, and needs a size of its own.

### The default flips to the name index

With parts 1–4 in, `make recall BASE=main --anchored`, main's default (FTS) against the
new default (the name index):

| 2,314 sourced | source #1 | top 10 | found |
|---|---|---|---|
| main, FTS | 1,133 (49.0%) | 1,602 (69.2%) | 1,886 (81.5%) |
| D23's scan, before D24 | 1,218 (52.6%) | 1,677 (72.5%) | 1,991 (86.0%) |
| default now | 1,304 (56.4%) | 1,750 (75.6%) | 2,000 (86.4%) |

481 up, 119 down. Anchored call sites unchanged (351 #1, 439 top 10 with `--anchor`).
`--bench 5` on the hand-picked queries, load 9–25: query phase median 7.1 → 1.9 ms, first
answer 9.1 → 3.2 ms; wall is the git check after the answer, as in D23. The FTS path gains
too (1,207 #1, 1,648 top 10), so the escape hatch isn't a regression.

The bar was no lost #1 or top 10 against main unless explained. 14 lose #1 and 6 the top
10, every one read:
- **Ambiguous by name, 15.** The new #1 reads as the query at least as well as the source;
  the capped nets never held it. `fity`: `file_type` 96, `field_type` 92. `docbaspac` and
  `dobapa`: `docker_base_packages` over `dockerfile_base_packages`. `cmpths`: `compute_has_more`.
  `chngls`: `changeLightScheme` 116, `changeListener` 113. Likewise `tstlzy`, `rcrsvl`,
  `chse`, `fltrty`, `ensy`, `mgrtps`, `fndprv`, `chatest`, `tstdlg`, and `tets_br`, where
  `test_sub_regions` holds every letter in order (114) against the transposition's 102 —
  D14's `twedele` case; `test_br` is #2 rather than gone.
- **Near ties decided by side features, 3.** `tstwhr` (94 against 95), `dscvry` (78
  against 83, the source private) and `deauco` (105 against 107, among several `DEFAULT_*`
  names that read as well). Deciding these is what the scaled features are for.
- **The test rule doing its job, 1.** `hscstm`: `has_custom_context?` (95) outranks the
  page-object helper `has_custom_label?` (97) under `spec/`.
- **A residual weakness, 1.** `has_icno?`: the test helper `has_icon?` (typo 128) keeps
  0.6 of its evidence, 77, and `AdminPluginsShowHouseAdsIndexController` (fuzzy 74) passes
  it on kind and extent. A class holding a query's letters that scattered shouldn't score 74;
  that is `align`'s value, not a ranking feature, and is left for its own change.

*Not yet done:* the FTS table and triggers stay. D25 closed the gaps that fell back to them:
recall rebuilds a missing or stale index before reading it, and verifies a suspended one's
rows directly.

*Reverses if:* test definitions start displacing library ones on real use (the share is
the lever: raise it toward the cliff), or the harness's sampled sources stop resembling
what people navigate to — it samples test and library names alike, which favours
anything that softens the test penalty.

## D25 — The name index always answers; its storage audited

**Decided**, 2026-09-27. Release builds, rails and discourse at the recall pins, every
timing interleaved against main (1ad2e79) on a shared machine (load 5–17): 396 harness
queries (every sixth), 3–5 reps. Sizes from `dbstat` on a fresh rails + discourse index.

*What.* Recall no longer falls back to the FTS nets when a repo's index isn't current:
- **Missing or from another format: rebuilt, then read.** One query per search finds the
  repos in scope that are behind; each is rebuilt before the scan. That is once per repo
  after an upgrade or a format change: 62 ms for rails, 103–110 for discourse, after which
  recall is back to ~1 ms. `--all-repos` rebuilds only the repos that need it, where it used
  to fall back for all of them if any one did.
- **Suspended by a cold pass: verified from its rows.** Suspension is now a marker in
  `name_index` (and drops the repo's chunks) rather than a missing row, so it isn't
  mistaken for an upgrade and rebuilt mid-pass. Recall reads the repo's distinct names and
  file paths from `symbols` and `files`, signs and verifies each: complete over what's
  committed, where the FTS fallback saw none of the pass's rows (their FTS sync is deferred
  too). It costs 55–59 ms at full rails size and 81–120 at discourse, only while the pass
  runs; the warming poll mostly waits for an exact or prefix match or the pass's end anyway.
  *Amended in 0.55.1:* "only while the pass runs" wasn't so for a pass killed before its
  end: the marker stayed, and every `-a` search paid the row read (252 ms at discourse,
  against ~2) until a pass inside the repo rebuilt it. The marker now records the pass's
  pid, and recall rebuilds an index whose pass is gone, as it does a missing one. The warm
  lock couldn't say this: an explicit `--index` doesn't take it.

The FTS nets now run only if the rebuild fails (a writer held the lock past the busy
timeout), or under `RQ_RECALL=fts`.

| 396 queries, ms | main | this |
|---|---|---|
| recall median / p90 / p99 | 0.88 / 2.25 / 8.51 | 0.89 / 2.25 / 8.08 |
| first answer median / p90 / p99 | 1.85 / 4.16 / 14.34 | 1.85 / 4.16 / 14.69 |

`make recall BASE=main --anchored`: 0 sources moved, the top 10 changed in 0 of 2,372 queries, anchored unchanged (351 #1, 439 top 10). Database 36.62 → 36.61 MB. Unscoped (`-a`) on a three-repo index (rails, discourse, rq), 198 queries: recall 2.75 /
5.28 ms median / p90 against 2.76 / 5.32, top 10s identical.

*Rejected: appending through a cold pass instead of suspending.* The obvious fix: a
cold pass that appends like any other write is always current, with no second path. It
costs the pass nothing (rails cold index, 7 reps: 790 ms median against 781), but recall's
median went 0.88 → 1.03 ms on every rerun. Crossing binaries and databases put all of it
on the database: `name_sigs` sat in 135 runs of contiguous pages against main's 10, because
each append rewrites the last chunk between batches of symbol pages, and the rebuild at the
pass's end reuses those scattered pages. Skipping that rebuild left 127 runs and 1.00 ms.
A rebuild over a contiguous index stays contiguous (10 runs after one), so main's layout
survives normal use. A first version of this change also cost 0.03 ms of median in extra
per-search queries (a join against `name_index` in the scan, a separate lookup for
suspended repos); one query in `ensure_name_index` took it back to flat.

*Where the bytes are* (rails + discourse, 36.6 MB, before this change and unchanged by it):

| object | MB | |
|---|---|---|
| `symbols` | 12.4 | |
| `name_sigs` | 7.1 | signatures 3.8 (names 3.1, files 0.7), keys 3.1 (names 2.0 with 0.3 of offsets, file paths 1.1), page overhead 0.2 |
| `idx_symbols_repo_name` | 4.0 | |
| `idx_symbols_name_lower` | 3.8 | read only by the FTS fallback's unscoped first-letter net |
| `symbols_fts_*` | 3.7 | postings 2.5, docsize 1.3 |
| `files` + its key | 3.9 | |
| `idx_symbols_file` | 1.6 | |

*Ready, not done: dropping FTS and `idx_symbols_name_lower`.* With this change nothing
needs them but `RQ_RECALL=fts` and a rebuild that failed on a lock. Together they are 7.5
MB, 20% of the database and more than the name index costs. Vacuumed for a like-for-like
size, the rails + discourse index goes 35.2 → 31.2 MB without FTS and → 27.8 without the
index too (a migration's drop frees pages for reuse rather than shrinking the file).
Without the first-letter net nothing reads that index: every other name query joins
`repositories` and seeks `idx_symbols_repo_name` per repo, and the plans are identical with
and without it. Removed in D26.

*Rejected, measured:*
- **A 128-bit pair Bloom** (24-byte signatures). −1.5 MB (−4.3%), identical answers, but the
  screen passes 55% more names (1.29M → 2.00M over the harness) and the tail pays for it:
  recall p90 2.02–2.29 → 2.27–2.88 ms and p99 +0.4–0.9 over two runs, median flat. 64 bits:
  −2.3 MB, 2.9× the survivors, twice the in-memory scan.
- **Compressing chunks.** zlib takes the keys from 3.1 to 0.9 MB, but 46% of chunks hold a
  survivor for the average harness query, ~36 inflates a query against a ~0.9 ms recall.
  Signatures compress only to 59% and every scan reads all of them.
- **Front-coding names** (sorted within a chunk): 1.7 → 1.1 MB of name bytes, for a
  sequential decode of every chunk with a survivor and a chunk order that appends break.
- **Indexing only files with a primary definition**: 5,908 of 17,720 files hold none and
  fetch nothing, ~0.6 MB, but a file that gains a class later needs its own append
  bookkeeping. Storing a file's stem and id instead of its path saves ~0.75 MB and has to
  guard against ids SQLite reuses.

*Reverses if:* a cold pass's writes stop interleaving with the index's pages (the chunks
move to their own file or database), which would make appending through it free; or the
row verify's cost during a cold pass starts to show on real repos, where a rebuild on
demand before the pass ends is the next step.

## D26 — FTS removed: the name index is the only fuzzy recall

**Adopted**, 2026-09-27. Release builds, rails and discourse at the recall pins.

*What.* Schema v18 drops `symbols_fts`, its three sync triggers, and
`idx_symbols_name_lower`; the code that read and maintained them goes with it: the
first-letter, trigram and path `LIKE` nets, the in-SQLite `rq_keep` filter and
`score::could_match` behind it, the indexer's deferred FTS sync, and `RQ_RECALL`. The
migration drops the triggers first (one left behind would fail every symbol write) and
builds nothing: recall rebuilds each repo's name index on first need (D25). Every name query
left is scoped by repository and seeks `idx_symbols_repo_name`; unscoped (`-a`) exact and
prefix queries scan `repositories` and seek it per repo, the same plan as with the dropped
index.

*A rebuild that can't take the lock reads the repo from its rows.* D25 kept the FTS nets
for one case: another writer holding the lock past the 3 s busy timeout when recall needs
to rebuild. Three ways to answer that without them:
- **Propagate the error** (exit 74). A spurious failure: the answer is in the database,
  and a caller told `database` has nothing to fix.
- **Report warming** (exit 2). Honest that a retry will do better, but it withholds an
  answer rq can give, and `warming` means the index is incomplete, which it isn't.
- **Verify the repo's names from its rows**, as recall already does for a repo whose cold
  pass suspended its index. Complete over what's committed, 55–120 ms at rails and
  discourse size, and the rebuild is left to the next search.

The third, since it's the same answer by an existing path. Only a busy or locked error
takes it; any other error from the rebuild propagates and exits 74.

| rails + discourse, fresh index | file | vacuumed |
|---|---|---|
| 0.54.1 (FTS, no name index) | 29.7 MB | 28.0 MB |
| main (FTS and the name index) | 36.6 MB | 35.2 MB |
| this (the name index alone) | 29.1 MB | 27.8 MB |

A database migrated in place keeps its file size. From main the drop frees 1,836 pages
(7.5 MB) for reuse; from 0.54.1, whose users skip v17, the name index is built into those
pages and the file stays at 29.7 MB with 135 pages free. An older rq on a migrated
database fails any query that reaches fuzzy recall (`no such table: symbols_fts`, exit
74) and its first index of a repo; exact and prefix matches still answer.

`make recall BASE=main --anchored`: 0 sources moved, the top 10 changed in 0 of 2,372
queries, anchored unchanged (351 #1, 439 top 10 with `--anchor`).

| 396 queries × 5 reps, interleaved, load 14–27, ms | main | this |
|---|---|---|
| recall median / p90 / p99 | 1.55 / 4.18 / 14.08 | 1.52 / 4.18 / 13.91 |
| first answer median / p90 / p99 | 3.51 / 8.75 / 24.93 | 3.43 / 8.53 / 25.51 |

Flat, as expected: the nets never ran by default, so removing them changes no query's
work. Output was byte-identical on every query.

*Reverses if:* the name index has to be rebuilt somewhere recall can't afford to wait for
it, or a query shape appears that it can't screen, and a fallback earns its storage back.

## D27 — A scope no parent records is read off the file's path

**Adopted**, 2026-09-27. Language testers on hugo, gin, django and tokio; recall harness
(D12) against main.

*The weakness.* A qualifier matched only a recorded `parent`. Ruby and Python classes
record theirs, but no language records its packages or modules as one, so every scope
spelled as a package failed with `scope_not_found`: Go's `hugolib.HugoSites`,
`gin.Context` and `page.Site`, Python's `django.db.models.QuerySet` and `models.QuerySet`,
Rust's `mpsc::Sender`. `found_in` then named the bare name's #1, which for `mpsc::Sender`
was oneshot's `Sender`, and for a leaf that only matched fuzzily, some other name.

*The rule.* Where the parent doesn't answer the whole scope, the innermost segments it
does hold count as before (`parent`), and the rest must appear in order in the file's
path: the repo's name, its directories, the file's stem (`path_scope`). In order, not
contiguous, so `tokio::sync::mpsc` skips `src`; joiners are ignored, so `tokio_util` finds
`tokio-util/`. It is 30 per segment, half an owner segment, and halves per directory
between the scope's innermost segment and the file. The scope gate then keeps only the
best-scoped results, where it used to keep those with any `parent`: a parent over a
path, and a scope's own directory over its subdirectories. That decides `gin.Default`:
the repo name puts every file in gin inside `gin`, but only `gin.go` is directly in it,
where `binding.Default` (extent 33 against 18) used to win. `found_in` reports only an
exact definition of the leaf. Nothing here is per language: it reads the stored path and
parent, as `--anchor`'s `proximity` does.

| per-language set, 31 queries | #1 before | #1 after |
|---|---|---|
| all | 13 | 27 |
| qualified (17) | 1 | 17 |

`make recall BASE=main --anchored`: 0 sources moved, the top 10 changed in 1 of 2,372
queries, anchored unchanged (351 #1, 439 top 10). The one is a hand-picked query,
`ActionDispatch::Routing.draw`, which found nothing and now finds `RouteSet#draw` in
`action_dispatch/routing/route_set.rb`. Dogfooding trekr's source turned up the same miss for a Rust
file stem: `files::key` failed with `found_in` naming a Ruby stub's `Hash#key`, and now
finds `key` in `src/tree/files.rs` at confidence 1.00.

*Rejected:*
- **The innermost scope must be the file's own directory or stem.** Exact for Go, where a
  package is its directory, but Rust and Python re-export: `tokio::net::TcpStream` lives
  in `net/tcp/stream.rs`. Graded distance ranks the direct one first without losing the
  re-export.
- **Contiguous segments.** `tokio::sync::mpsc` would need `src` spelled out.

*Limits.* A crate or package whose name isn't a directory (`grep_searcher` in
`crates/searcher/`) isn't found by it. A language that records modules as parents would
answer through `parent` and never reach this.

*Reverses if:* the path puts wrong definitions inside a scope in real use (a directory
that happens to share a scope's name); then require the innermost segment to be close,
not merely present.

## D28 — Generated code takes the test penalty

**Adopted**, 2026-09-27. Language testers' corpora; recall harness (D12) against main.

*The weakness.* In hugo, `rq String` returned ten stringer files (`kind_string.go`,
`// Code generated by "stringer"; DO NOT EDIT.`) before any of the 102 hand-written
`String` methods: every one is an exact match, and the filename adds `path` 25. Generated
code is a definition like any other, and sometimes the only one (a protobuf message), but
beside a hand-written one of the same name it is rarely the one meant.

*The rule.* The indexer reads a file's first 20 lines for the tools' own marker: a comment
holding `@generated`, or both "generated" and "do not edit" (Go's standard line, protoc's,
`// GENERATED CODE -- DO NOT EDIT!`). A line starting with a letter or a quote is code, so a
generator printing the marker isn't marked. The flag is `files.generated` (schema v19), and
a generated definition takes the test-path penalty under its own name, `generated`: −400
on a literal match, 0.4 of the name evidence on a fuzzy one. One concept, secondary code,
with one size; a generated file under a test path takes it once.

Marked: hugo 11 files (all 11 carrying Go's marker, no others), gin 1 (a `.pb.go` under
`testdata/`), excalidraw 2 (base64 wasm modules), django, tokio and ripgrep none.

| | per-language set #1 (31) | recall #1 / top 10 / found |
|---|---|---|
| before | 27 | 1,304 / 1,750 / 2,000 |
| after | 28 (`String`) | 1,304 / 1,750 / 2,000 |

Recall: 0 sources moved; anchored unchanged (351 #1, 439 top 10). Reading the header costs
nothing measurable: a cold index of rails with one worker took 3.3 s of user CPU on both
builds, four interleaved runs each (wall time was unusable at load 33).

*The upgrade re-reads every file.* v19 forgets every file's stat and hash and demotes
complete repos to warming, as v14 did for three languages. The header can't be read from
the database, and a lazy backfill (the `end_line` and `visibility` precedent) would leave
the flag unset on an existing index until each file changed, which for generated files is
rarely.

*Rejected:*
- **Filename conventions** (`_string.go`, `.pb.go`, `_pb2.py`, `.generated.ts`). Per
  language and per tool, and in the core; the header marker is what the tools agree on.
- **A penalty of its own size.** Nothing distinguishes how secondary generated code is from
  how secondary test code is; a second constant would be tuned against nothing.
- **No `path` bonus for a member** (a method or function with a parent), on the theory
  that a file is named after a type, not its methods: `String` in `kind_string.go`
  belongs to `Kind`. Against this change: #1 unchanged, top 10 1,750 → 1,748, 21 sources
  up and 11 down, 3 lost top 10s, plain anchored top 10 432 → 431. In Ruby a file is
  named after the module that owns a method, and shares its words:
  `content_security_policy?` in `content_security_policy.rb`, `polymorphic_mapping` in
  `polymorphic_routes.rb`. The generated penalty already settles the stringer case.

*Reverses if:* a hand-written file carries the marker in its header (then require the
marker's line to be the whole comment, Go's regexp), or generated code turns out to be the
target people navigate to while a hand-written namesake exists.

## D29 — Example, demo and docs apps take the test penalty

**Adopted**, 2026-09-27. Language testers' corpora; recall harness (D12) against D28.

*The weakness.* In excalidraw, `rq Excalidraw` ranked the library's
`export const Excalidraw = React.memo(…)` (`packages/excalidraw/index.tsx`) third, behind a
Next.js example's local `dynamic()` wrapper (`examples/with-nextjs/…`, `path` 45) and a docs
site's scaffold (`dev-docs/…`, extent 22). Both are private, but `private` is −15, a
tiebreaker. An example is code that shows the library rather than being it, which is what
the test penalty already says about tests.

*The rule.* A definition under a directory segment `examples`, `example`, `_examples` (Go's
ignored-directory convention), `demo`, `demos`, `docs` or `dev-docs` takes the test-path
penalty as `example_path`, after `test_path` and `generated` (one penalty at most). Not
`doc`: ripgrep's `crates/core/flags/doc/` and tokio's `src/doc/` are library code.

In the testers' corpora that is 20 files in tokio's `examples/`, 12 in excalidraw's
`examples/` and 10 in `dev-docs/`, ripgrep's three `crates/*/examples/`, django's sphinx
extensions under `docs/`, rails' two `activerecord/examples/` scripts and eight
discourse files (`docs/developer-guides/`, and spec helpers under `spec/**/examples/`,
already test code).

| | per-language set #1 (31) | recall #1 / top 10 / found |
|---|---|---|
| before (D28) | 28 | 1,304 / 1,750 / 2,000 |
| after | 29 (`Excalidraw`) | 1,304 / 1,750 / 2,000 |

Recall: 1 source moved down within the top 10, top 10 changed in 2 of 2,372 queries;
anchored unchanged (351 #1, 439 top 10).

*Rejected: a heavier `private` (−15 → −30).* Asked for alongside, since both wrappers are
private and the library's component is exported. Against this change: #1 1,304 → 1,292,
top 10 1,750 → 1,746, 14 lost #1 and 9 lost top 10s. Visibility starts deciding between
names that read as the query about equally well: `polmap` finds `polymorphic_mappings`
over the private `polymorphic_mapping`, `quopar` `QuoteParamsPattern` over `quota_params`.
A tiebreaker is what `private` measures well; the example directory is the evidence here.

*Reverses if:* a library keeps its real code under one of these names (a `docs` package
that is the product), or example code turns out to be what people navigate to beside the
library's own definition.

## D30 — Upper-snake abbreviations: diagnosed, not changed

**Rejected**, 2026-09-27. Recall harness (D12) against D29.

*The report.* In excalidraw, `fontfam` never finds `FONT_FAMILY`, where `EVT` finds `EVENT`.
It read as `align` not crediting `_` boundaries the way it credits camel humps.

*Two causes, neither that one.* `_` does start a word (`boundaries` marks the letter after
any separator), so `FONT_FAMILY` and `FontFamily` have the same word starts.
- **`fontfam` is a literal prefix** of `FontFamilyHeadingIcon` and six other camelCase
  names, and not of `font_family`, since a prefix keeps its separators (D19). A prefix hit
  suppresses the fuzzy tail, and `FONT_FAMILY` is only fuzzy. That is D19's rejected
  "separators left out of a prefix too", whose numbers stand: it trades found queries
  (`setview` then finds only `set_view_paths`, never `setup_view`), and here it would also
  have to run fuzzy recall under every prefix hit, since no store range holds `font_family`
  for `fontfam`.
- **Across `_`, the step is a gap.** For `fntfam`, `T→F` is contiguous in `FontFamily`
  (+10) and a one-character gap in `FONT_FAMILY` (−3), 13 points, so `FONT_FAMILY` (fuzzy
  129) ranks fifth behind `FontFamilyKeys` (139).

*Measured: a separator is not a gap.* `align` scoring a step across separators alone as
contiguous: #1 1,304 → 1,299, top 10 1,750 → 1,748, 48 up and 52 down, 11 lost #1.
The gap is doing work: `forlin` → `bullet_for_li_node` over `format_line`, `stpo` →
`set_pool` over `StatementPool`, `addmmb` → `add_members` over `addMembers`. Crediting
a run that continues into the next word rewards reading a query across a word break the
user didn't type. Scoring only, so the name index (D23) would have been untouched.

*Reverses if:* a corpus where upper-snake constants are the usual target shows the gap
costing them first place (then try it for all-caps names alone, which needs its own
harness); or D19's prefix reversal is taken up on its own merits.

## D31 — The anchor's own file isn't secondary to itself

**Adopted**, 2026-09-27. Anchored call sites (D18) and the recall harness, against D29.

*The weakness.* With `--anchor tests/helpers/api.ts:120`, the method defined on that line
ranked #3. It took the test penalty (−400), and the anchor can add at most 270 (`proximity`
90, `enclosing` 180), so a library definition of the same name always won. Asked from
inside a test, that test file's definitions are the context, not a distraction from it.

*The rule.* A candidate in the anchor's own file takes no secondary penalty (`test_path`,
`generated`, `example_path`). Only that file: the rest of the test tree keeps its penalty,
and `proximity` already grades how near it is.

| 446 call sites, with `--anchor` | #1 | top 10 | #1, truth in anchor file | #1, truth elsewhere |
|---|---|---|---|---|
| before (D29) | 351 | 439 | 258 | 93 |
| waived in the anchor's file | 359 | 439 | 270 | 89 |

172 up, 14 down. The four new losses are all Ruby tests that define a same-named fake in
another class of the file and call the library's version (`unknown` in
`broadcast_logger_test.rb`, `build_from_database` twice in `attribute_set_test.rb`,
`decode_credentials`): D18's known limit, a call on another class asked as a bare name
from a file that defines the name. Unanchored recall is untouched (0 sources moved).

*Rejected: halving the penalty in the anchor's file.* 356 #1 (265 in the anchor's file, 91
elsewhere): half the losses and under two thirds of the gain. −200 still outweighs
`proximity` plus one level of `enclosing` (150), which is where a helper in the test's own
class sits.

*Reverses if:* anchored use from tests shows the in-file fakes winning over library calls
more often than the in-file helpers they were meant to find.

D60 widens the waiver from the anchor's file to its test or example tree.

## D32 — A literal match no longer hides the other case convention

**Adopted**, 2026-09-27. Recall's fast path skips the name index once an exact or
prefix match exists, since the relevance gate would drop every fuzzy candidate anyway.
It also dropped the one non-literal candidate that scores as exact: the same identifier
in the other case convention. `joiners_eq` scores `AbortHandle` as `exact` −
`separators` for `abort_handle`, but only if something fetches it, and `name_lower`
has no row `abort_handle`. So on tokio `abort_handle`, `join_handle` and `async_read`
never showed the type, and in rq `active_files` never showed `ActiveFiles`. The fast
path now also scans the name index for names `joiners_eq` accepts and fetches only
those rows.

`make recall` against the commit before it: 31 sources up and 2 down. Rust goes
81.0 → 81.1% #1, 88.7 → 89.4% top 10 and 89.3 → 90.0% found. The `case` type goes
88.4 → 90.1% #1 and 88.9 → 95.1% top 10. Ruby's derived queries didn't move
(56.4 / 75.6 / 86.4).

The anchored set did move, and it exposed the price. Ruby's `schema_creation` went #1
→ #5 plain, because five `SchemaCreation` classes each sit in a `schema_creation.rb`.
The path bonus (50) plus extent (up to 50) and kind (15) outweighed `separators`
(−50). The same happened on tokio, where `chunks_timeout` and `buf_writer` lost #1 to
`ChunksTimeout` and `BufWriter`. Anchored #1 went 213 → 208 plain and 351 → 348
with `--anchor`. So `separators` is now −150, more than those three can add
together. The spelling the query typed wins whenever it exists, and the other
convention ranks right behind it. Measured with the test-scope change (D33, which
moves no Ruby query) applied: anchored is back to main's 213 / 351 / 432, with 438
top 10 against main's 439 (`url_for` in `routing_test.rb`, #8 → #11 with `--anchor`, behind `UrlFor`
modules outside tests). Derived queries moved 1 up and 1 down, and none lost #1 or the
top 10. The unit test that pins `parsefile` → `parse_file` over `parse_files` still
holds: 850 against a prefix's 699.

*Considered and dropped:* doubling the penalty only when the query typed a separator
the name lacks. It is a condition where a size will do, and Ruby's `schema_creation`
needs the larger gap either way.

Latency: the fast path now pays one name-index scan. Literal queries on rails
(`save`, `find_by`, `render`, `ActiveRecord`, single runs) went from 0.3–2.2 ms to
0.7–1.9 ms in recall. The hand-picked bench (5 reps) shows a query-phase median of
2.0 ms for both, with p90 10.6 → 12.5 ms.

*Reverses if:* the scan shows up in first-answer latency on a large repo. A
`name_joined` column indexed like `name_lower` would then make this a seek.

## D33 — Tests beside the code take the test penalty

**Adopted**, 2026-09-27. The test penalty (D12, sized in D24, widened by D28 and D29)
reads the path and a generated header, so Rust's unit tests never got it: they live in the file they test, inside `mod tests`.
In the dogfood set, `braboost` found `branch_boost_adds_to_the_score` ahead of
`BRANCH_DIR_BOOST`. `rq clock` answered with `tests · clock`, the test module a path
match surfaced as clock.rs's primary definition. A definition now counts as test code
when a segment of its parent scope is `tests`, `test` or ends in `_tests`, or when it
is a module of that name. It is one more arm of the secondary-penalty chain, under the
feature `test_scope`: at most one secondary penalty applies, and D31's anchor-file
waiver covers it. The rule is about scope names, not Rust. It applies to
any plugin that records a lowercase test scope as a parent. Only lowercase segments
count, so Ruby's `Minitest::Test` and `ActiveSupport::Testing` are untouched. In the
Rust corpora the in-file test modules are named `tests` (107), `test` (2) and
`*_tests` (7, in trekr).

`make recall` against D32: 21 sources up and 7 down. rq goes 90.4 → 90.8% #1, trekr
87.3 → 87.4% and tokio 73.3 → 73.0%. Ruby didn't move, and neither did the anchored
set. All five queries that lost #1 and both that lost the top 10 have a source that is
itself test code outside a `#[cfg(test)]`-gated file tail. tokio's `run_test` and
`test_slot_for` live in `#[cfg(all(test, …))] mod tests`, which the query derivation
counts as source. These are the losses D12 accepts. The full dogfood set (7,152
queries from the last 300 commits of rq and trekr) went 85.9 → 86.2% #1 (39 up, 6
down) with no loss of #1. `glob` gained most, 83.2 → 85.2%.

*Reverses if:* a language routinely names non-test scopes `test` or `*_tests` in
lowercase.

## D34 — A Rust module file as a module symbol: measured, not adopted

**Rejected**, 2026-09-27. `mod store;` is a pointer, and Rust extraction rightly skips
it. But nothing takes its place, so a module has no symbol. `rq store` finds only
`Store`, and before D33 `rq clock` found `tests · clock`, a path match surfacing the
file's test module. The trial emitted one `module` symbol per module file: `store`
for `src/store/mod.rs` or `src/store.rs`, spanning the file, with no parent, and
skipping `main.rs`, `lib.rs`, `build.rs` and comment-only files.

`make recall` against D33: 209 sources up and 91 down. Rust went 81.2 → 84.2% #1,
89.3 → 93.2% top 10 and 90.0 → 93.9% found, and `exact` went 90.7 → 96.9%. Ruby, the
anchored set and the regress cases didn't move. Much of that gain is ground truth
that counts `mod x;` as a definition of `x`. The 41 that lost #1 are one shape: a
type and the module file named for it (`frame.rs` holding `Frame`), where the
module's whole-file extent carries it.

It also broke three of `ranking_aspirations`: `store` → the module over `Store`,
`search` → the module over `fn search`, and `budgeted` → the `budgeted_index` module
by prefix over `index_budgeted`. A one-line span (no extent) fixes the first two. But
every file stem then becomes a name that exact and prefix matches can reach, so
`budgeted` still lands on the module. Keeping it would take a rule that a file's
module ranks below the definitions in it. That is an exception, not a signal, and the
aspirations say the definitions are what people want.

*Reverses if:* modules get a container notion in the model (a symbol that other
symbols in the file belong to), so "the definition over its container" is a real
signal rather than a special case. Or daily use shows module names being searched for
and missed (DOGFOOD.md).

## D35 — `pub(crate)` takes no visibility penalty: measured, left out

**Rejected**, 2026-09-27. The Rust tester found tokio's internal `pub(crate)
block_on`s ranked above the public `Runtime::block_on` and `Handle::block_on` (#7 and
#8 of 12). Only Rust emits `crate` visibility, and today it carries no penalty.
private and protected get −15. Three settings, measured against D33 with the same
binary through an environment switch:

| crate / private | Rust #1 | Rust top 10 | Ruby #1 | up / down | `block_on` |
|---|---|---|---|---|---|
| 0 / 15 (kept) | 81.2% | 89.3% | 56.4% | | #9 |
| 8 / 15 | 81.2% (+3) | 89.4% | 56.4% | 36 / 28 | #7 |
| 15 / 15 | 81.1% (−5) | 89.4% | 56.4% | 56 / 52 | #7 |
| 30 / 40 | 80.6% | 89.3% | 55.5% | 133 / 172 | #4 |

None fixes `block_on`. `future/block_on.rs`'s `pub(crate) fn block_on` earns a path
bonus (33) and more extent, which is a bigger gap than any penalty a tie-breaker
should carry. The mild setting is +3 queries of 4,507, with 13 losing #1: churn, not
signal. Raising private too costs Ruby.

*Reverses if:* a signal lifts public API in general (re-exports at a crate root, say),
and `crate` becomes one input to it rather than a penalty of its own.

## D36 — Python's nested defs are indexed, as `local`

**Adopted**, 2026-09-27. Python tester on django; recall harness (D12) against main.

*The weakness.* A `def` body was never walked, so a closure had no symbol:
`_wrapper` in `_multi_decorate` (`django/utils/decorators.py`), the `_view_wrapper`s
of every view decorator, `decorator` inside `user_passes_test`. `rq _view_wrapper`
answered `no_match`.

*The rule.* A `def` inside a `def` is a `function` whose parent is the enclosing def's
qualified name (`_multi_decorate`, `Signal.send`, `user_passes_test.decorator`), at any
depth. A class or assignment inside a def is a local and stays out, as does everything
inside a local class. Its visibility is a new value, `local`: nothing outside the
enclosing body can reach it, which is narrower than `private`. `local` scores −150
(`local` in `--explain`) where `private` scores −15, sized as `separators` was in D32:
past what `path`, extent and kind can add together, so a nested def ranks below every
same-named definition outside a function body, above a prefix match (a literal name
still wins), and above test code (−400). An `--anchor` inside the enclosing def adds
back up to 270, so asked from there it still wins. The value is language-neutral; only
Python emits it today.

Recall is in D37, measured with it. django: 41,194 → 42,279 symbols (+1,085, of which
809 under `tests/`). 24 names are both a nested def outside `tests/` and some other
definition outside it. With the nested defs marked `private`, 4 of them ranked a nested
def above its namesake: `_save` (`LayerMapping.save`'s over `FileSystemStorage._save`),
`deconstruct` (`deconstructible.decorator`'s, carried by `path`, over
`Field.deconstruct`), `_compile` and `asend` (#2 and #3 ahead of methods). With `local`,
none do.

*Rejected:*
- **`private`.** The four above: −15 is a tiebreaker, and a closure's larger body or a
  matching filename outweighs it.
- **Local classes too.** django defines models inside test methods by the hundred; a
  local class is no more reachable than a local def, and nothing asked for it.

*Reverses if:* closures turn out to be navigated to in preference to a same-named
module-level definition (then drop `local` back to the `private` size).

## D37 — Go, Python and TypeScript adopt the shared kinds

**Adopted**, 2026-09-27. Language testers on hugo, gin, django and excalidraw; recall
harness (D12) against main.

*The weakness.* 0.56.0 gave the model `type` and `variant` for Rust, and the other
plugins still spoke the old vocabulary. Go dropped every named type that wasn't a
struct or interface: gin's `HandlerFunc` (`rq HandlerFunc` → `no_match`) and
`HandlersChain`, hugo's `type GitInfo = gitmap.GitInfo`. TypeScript labelled type
aliases `struct` and skipped enum members (`rq EVENT.MOUSE_MOVE` → `no_match`).
Python's enums were classes of constants, and lowercase members were missed.

*The rules.* All syntactic, each in its plugin:
- **Go:** any `type_spec` that isn't a struct or interface, and every `type X = Y`
  alias, is a `type`.
- **TypeScript:** `type X = …` is a `type`. Each enum member is a `variant` of its
  enum, with the enum's visibility; a quoted member loses its quotes.
- **TypeScript/JavaScript:** a binding whose value is a call whose first argument is
  (through nested calls) a function literal is a `function`: `memo((p) => …)`,
  `React.forwardRef(function F() …)`, `memo(forwardRef(…))`. The callee's name isn't
  read. `memo(BadgeBase)`, which wraps a name, stays a `constant`: the function it
  wraps is indexed under its own name.
- **Python:** a class with a base whose last dotted segment ends in `Enum`, `Flag` or
  `Choices` is an `enum`, and each name its body assigns (with a value, no leading
  underscore) is a `variant` of it.

| corpus | symbols before | after | what changed |
|---|---|---|---|
| gin | 1,639 | 1,674 | 35 `type` |
| hugo | 10,875 | 11,060 | 185 `type` |
| excalidraw | 4,818 | 4,887 | 559 `struct` → `type`, 40 `variant`, 65 `constant` → `function` |
| django (with D36) | 41,194 | 42,302 | 41 `enum` (15 outside `tests/`, all real enums), 129 `variant` |

`HandlerFunc`, `HandlersChain`, `goBinaryStatus`, `EVENT.MOUSE_MOVE` and `_view_wrapper`
now answer #1 (regress cases); hugo's `GitInfo` finds the alias first. Ranking barely
moves: `variant`, `function` and `constant` carry no kind weight, and `type` weighs 12,
so only a TS alias, 15 as a `struct`, loses 3. `make recall BASE=main` over this branch
(D36 included): 0 sources up, 1 down, the top 10 changed in 13 of 6,879 queries, none
lost #1 or the top 10. Ruby (56.4 / 75.6 / 86.4%) and Rust (81.2 / 89.3 / 90.0%) didn't
move, nor did the regress set (33 of 36 on both; four cases added here take it to 34 of
40 on main and 37 of 40 on this branch, `deconstruct` guarding D36) or the anchored set
(213 / 359 #1, 432 / 439 top 10). The recall corpora hold TS and Python too: the one
down is `res*fn`, discourse's TS alias `ResolveBlockFn`, #2 → #3, since `type` weighs 12
where `struct` weighed 15; the other changes are further down a top 10, mostly the
`script/*.py` nested helpers of rq and trekr (`rank`, `cut`, `dist`) appearing below the
Rust definition of the same name.

*D17's enum-member exclusion is reversed.* It rested on Rust not indexing variants
(it does since 0.56.0) and on collisions. In excalidraw, 8 of the 40 members share a
name with another definition; each ranks first only for its own spelling (`rq
UPDATE` finds `WS_SUBTYPES.UPDATE`, `rq update` the methods, per D32).

*Kept as they are:*
- **An interface prints as `trait`.** A per-language display name (`interface` in Go
  and TS) was weighed and turned down. `kind` is one vocabulary across text, JSON and
  `-k`; a mixed-language result list would print one kind two ways; a script
  grouping JSON by `kind` would have to know `interface` and `trait` are one; and a
  display table keyed by language is a special case per language at the edge. The
  input side already accepts `-k interface` and `rq interface X`, and the VS Code
  extension maps `trait` to its Interface icon. Aliasing text alone would make text
  and JSON disagree about the same hit. The skill and `--help` say `interface` =
  `trait`.
- **`@property`, `@classmethod` and `@staticmethod` stay `method`**, with no new field.
  A property is navigated to like any method, and `-k method` should find it; a kind
  per decorator would split one target by how it's called. A `decorators` or `detail`
  field would need a column, a migration and an output field that no filter or
  ranking signal reads. The decorator is on the line above the one rq returns.
- **Go's iota constants aren't tied to their type.** `parent` is lexical nesting, and
  a const isn't nested in its type: Go spells it `pkg.StateIdle`, never
  `State.StateIdle`. Calling them `variant` would turn a convention into an enum.
- **TypeScript overload signatures stay folded into the implementation**, which is
  the one navigation target; emitting each signature would multiply results for
  every overloaded function. A known gap, left open: a `declare function` with no
  implementation (a `.d.ts`) is a `function_signature` too, and isn't indexed.
  (Closed by D38: signatures are indexed as stubs and fold at search time.)
- **No list of wrapper names** (`memo`, `forwardRef`, `observer`, …) for the
  wrapped-function rule. It would catch `memo(BadgeBase)`, but it's a per-framework
  list to maintain. The literal-argument rule also calls `computed(() => …)` a
  function; kind carries no ranking weight between `function` and `constant`, so the
  mislabel costs only `-k`.

*Reverses if:* testers read `trait` for an interface as wrong in practice (then alias
text output only, and record why text and JSON differ); or an agent needs to tell a
property from a method without reading source (then a `detail` output field).

## D38 — Declarations defined elsewhere are indexed, as stubs

**Adopted**, 2026-09-27. TypeScript tester on excalidraw, `@types/node`; recall harness
(D12) against main.

*The weakness.* A `.d.ts` declaration with no implementation in the repo had no symbol:
`declare function`, the members of `declare module "png-chunk-text" { … }` (excalidraw's
`extract`, `decode`), `declare global` additions, a declared `var`. D37 left this open. An
overload signature was dropped too, which was harmless only because the implementation
answered for it.

*The rules.*
- **TypeScript extracts ambient declarations** like the definitions they describe:
  `declare` anything, with or without `export`, and everything in a `.d.ts`/`.d.mts`/
  `.d.cts`. `declare module "fs"` is a module named `fs` holding its members (a wildcard
  or bodiless one declares nothing); `declare global`, and the `global { … }` nested in a
  module that the grammar recovers as an error, add to the top level; a declared
  `let`/`var` is a constant, a global's definition; a namespace merged into a same-named
  function (`export namespace readFile`) adds members to it and isn't a result of its
  own. Ambient declarations read public: they describe API that exists.
- **A stub is a declaration whose body lives elsewhere**, a language-neutral flag
  (`symbols.stub`, schema v21): an ambient value and an overload signature. It takes
  `stub`, −150 scaled by match quality, the size of `local` (D36) for the same reason:
  past what path, extent, kind and visibility add together, so the implementation wins
  wherever it's indexed, and below the exact-to-prefix gap, so a declaration that is the
  only exact match still beats a longer name.
- **A declared interface or type alias is no stub.** A type has nothing elsewhere to be a
  declaration of; declared, it is the definition. The first cut marked them, and
  discourse's `declare global { interface Window }` lost `wnidow` (#1 → #2) and `wndw`
  (#2 → #32) to `windows`.
- **An unqualified name folds within one file.** `collapse_declarations` folded only
  qualified names, since two top-level `Widget`s in two files are unrelated in Rust. In
  one file they are one definition declared more than once, so overload signatures fold
  into their implementation (the stub penalty makes it the survivor), as class-method
  overloads already did through their parent. excalidraw's `useOnAppStateChange` is one
  result at line 140 with `declarations: 4`.

The vendored-library shape is what needs the flag: a CommonJS `index.js` reads private
(ESM's convention), and its `.d.ts` declares the class public, as long, and in a file
named for it, so path, extent and visibility all favoured the declaration.

| | recall #1 / top 10 / found | regress | anchored #1 / top 10 |
|---|---|---|---|
| main | 4,962 / 5,777 / 6,055 | 39 of 44 | 213 / 432 plain, 359 / 439 anchored |
| fold alone | 4,962 / 5,777 / 6,055 (10 up, 0 down) | 37 of 40 | unchanged |
| this change | 4,963 / 5,777 / 6,055 (11 up, 0 down) | 41 of 44 | unchanged |

No source lost #1 or the top 10. The regress gains are `extract` and
`png-chunk-text.decode`; `encode` (the implementation over two ambient `encode`s) and
`useOnAppStateChange` are guards. `@types/node` indexes 6,525 symbols, where it had
interfaces and namespaces only.

*Rejected:*
- **The test penalty (−400) for stubs.** A declaration that is the only exact match would
  lose to a prefix match of another name.
- **Spanning the overload group as one symbol** (first signature to the implementation's
  end), which would put the doc comment above the first signature directly above `line`.
  It lands a jump on a signature rather than the body, and class-method overloads
  already fold; one mechanism for both. The comment stays outside the span, as a leading
  comment does in every language, and `also_in` names the first signature below it.
- **Stubs for all bodyless signatures** (interface and trait methods, abstract methods).
  Those are the contract's own definition, often the one meant.

*Reverses if:* a declaration turns out to be the navigation target beside an indexed
implementation (a library whose `.d.ts` carries the docs people jump to); then the
penalty shrinks toward a tiebreaker.

## D39 — Package names from manifests: weighed, not done

**Rejected**, 2026-09-27. D27's limit: a Rust crate named other than its directory
(`grep_searcher::Searcher`, in ripgrep's `crates/searcher/`) answers `scope_not_found`.
The fix considered: read each file's nearest manifest at index time (`Cargo.toml`
`[package] name`, `go.mod` module, `package.json` name, a Python package) and let
`path_scope` match a segment against it. It needs four manifest formats in the indexer,
a column, and a re-read of every file, for a gain in the testers' corpora confined to
ripgrep's six `grep-*` crates. Go's module path ends in the repo name, which the scope
already reads; npm and Python packages are almost always their directory. The miss is
already graceful: `found_in` names `crates/searcher/src/searcher/mod.rs`, the right
definition.

*Reverses if:* crate-qualified queries into workspaces with abbreviated crate directories
show up in daily use (DOGFOOD.md), or another feature needs the package name anyway.

## D40 — A capital typed into an approximate match counts

**Adopted**, 2026-09-27. Recall harness (6,879 queries, regress cases), the anchored set
and the dogfood set (7,152 queries from the last 300 commits of rq and trekr), against
main at 9b74bed.

*The weakness.* A typed capital is a deliberate signal on an exact match (`case`, +150:
`Symbol` means the type). Nothing read it anywhere else, so a near miss that carried case
ranked the two spellings on kind and extent: `COUNTESR` answered `counters` over
`COUNTERS`, `Plaec` `place` over `Place`, `Geenrated` `generated`. 72 of the dogfood
set's 985 misses were the source's other-case twin, most of them typos.

*The rule.* When the query carries case, a prefix, fuzzy or near-miss match earns `case`
of 150 × *the share of the query's cased letters whose case the aligned letter shares* ×
match quality. The share is graded evidence (`JAVASCRPIT` agrees with `JavaScript` on 2
of 10 letters, with `JAVASCRIPT` on all), and the quality scale is the one D24 gives every
feature an approximate match earns, so it decides between readings of the same letters
without outweighing the letters. A near miss aligns its common subsequence with the name,
as its score does. An all-lowercase query stays casual, as on an exact match: `fraem`
keeps ranking `Frame` over `frame` on kind, the same answer `frame` gets.

| | #1 | top 10 | found |
|---|---|---|---|
| harness, main | 4,963 (72.8%) | 5,777 (84.7%) | 6,055 (88.8%) |
| harness, this | 4,976 (73.0%) | 5,777 | 6,055 |
| dogfood, main | 6,167 (86.2%) | 6,653 (93.0%) | 6,714 (93.9%) |
| dogfood, this | 6,198 (86.7%) | 6,653 | 6,714 |

13 up and 0 down on the harness, 31 and 0 on the dogfood set, all in the `typo` row
(90.4 → 91.7%, 90.1 → 92.9%). Ruby, the anchored set and the regress cases don't move:
their queries are lowercase or exact.

*Considered:* the near-miss tier alone. It scored the same on both sets, which carry
case only in derived typos; the rule is the exact tier's, so it applies to every tier
that approximates a name.

*Reverses if:* people type capitals casually into approximate queries (a sentence-case
habit), which would show up as the other-case twin losing in DOGFOOD.md.

## D41 — A word may be entered past a dropped vowel

**Adopted**, 2026-09-27. Same sets as D40, against D40.

*The weakness.* `align` enters every word after the first at its start. A consonant
skeleton drops vowels, including one that starts a word, so `prsnch` never found
`parse_anchor`: its `n` sits one letter into `anchor`. `hdspdl` (`HEADS_UP_DELAY`),
`mxncls` (`MAX_ENCLOSING`) and `lvrpd` (`LIVE_REPO_ID`) failed the same way. 162 of the
dogfood set's `consonants` misses were not found at all; 123 of them only for this.

*The rule.* A word whose first letter is a vowel (`a e i o u`) may be entered at its
second letter, from anywhere in the word before, as its start may. That is
`MAX_NONBOUNDARY_GAP`'s own reason (a dropped vowel) applied at a word start. A word
starting with a consonant is still entered at its start: dropping a consonant is not how
anyone abbreviates, and allowing it read coincidence into names. Measured as a screen on
the dogfood set, any first letter found 20 more #1s, all in `first+last` queries it read
by accident (`teslimits` stepping through f[l]oat into l[i]mits), and lost 7 #1s to 2.

The name index encodes it: `transition_pairs` adds the pairs from the word before to
the second letter, and `aligns` a shifted word-start mask over the vowels.
`PAIRS_VERSION` 1 → 2 rebuilds every repo's index once, on first need (D25). `make fuzz`
(20,000 names, three seeds) and the exhaustive rails + discourse test (2,372 queries,
77k names) show no disagreement.

| | #1 | top 10 | found |
|---|---|---|---|
| harness, D40 | 4,976 (73.0%) | 5,777 (84.7%) | 6,055 (88.8%) |
| harness, this | 5,052 (74.1%) | 5,915 (86.7%) | 6,213 (91.1%) |
| dogfood, D40 | 6,198 (86.7%) | 6,653 (93.0%) | 6,714 (93.9%) |
| dogfood, this | 6,301 (88.1%) | 6,774 (94.7%) | 6,835 (95.6%) |

`consonants` goes 48.3 → 56.0% #1 and 71.4 → 84.4% top 10 on the harness, 67.9 → 77.5% and
84.1 → 95.2% on the dogfood set. Every language gains: Ruby 56.4 → 57.3% #1, Rust 81.5 →
82.7%. Harness 159 up, 73 down; no source leaves the top 10. Anchored and regress
unchanged, plus a new regress case (`prsnch`).

The 10 lost #1s (2 on the dogfood set, both among them):
- **Another name reads as the skeleton, 6.** `tstkpn` → `test_keep_and_…` (k, p, [a]n),
  `tstmxn` → `test_mixed_encoding`, `tstgrd`, `nwthrd`, `addlcl` → `addUlClasses`,
  `accenc` → `AcceptedAnswerCache`. The competitor holds the query's consonants in order
  now that its vowel-initial words count; the source is #2 or #3.
- **An in-order reading beats a near miss, 4.** `wriet` → `written_at` over `write`,
  `liens` → `line_anchor_start`, `runnign?` → `running_in_rack?`, `Fraem` →
  `FramedImpl`. D14's competition: a name that holds every letter in order outranks a
  transposition whose letters agree less. The source stays #2.

*Reverses if:* skeleton matches through a vowel-initial word start show up as noise in
real use.

## D42 — A query may skip whole words, at a price

**Adopted**, 2026-09-27. Same sets as D40, against D41; latency interleaved on the recall
harness's 58 hand-picked queries.

*The weakness.* `align` never skipped a word, so a query naming a name by its first and
last words found nothing: `braboost` for `BRANCH_DIR_BOOST`, `maxbonus` for
`MAX_BODY_BONUS`, `headelay` for `HEADS_UP_DELAY`. `first+last` was the harness's weakest
row (46.3% #1, 51.2% top 10), and 172 of the dogfood set's 189 `first+last` misses were
not found at all. NAME_INDEX.md had costed the fix at design time.

*The rule.* A word start (or a word's second letter, past a dropped vowel, D41) may follow
any earlier matched letter. Each whole word stepped over costs `WORD_SKIP_PENALTY` (40),
on top of the gap its letters already cost: more than a matched word start earns (25), so
a reading that enters every word outranks one that leaves one out. The name index follows:
`transition_pairs` pairs every earlier character with each word start, and `aligns`
reaches every word start after the earliest position it holds, which is simpler than the
Kogge-Stone fill it replaces. `PAIRS_VERSION` 2 → 3. `make fuzz` (20,000 names, four
seeds) and the exhaustive rails + discourse test show no disagreement.

*Sizing the charge*, each against D41:

| per skipped word | harness #1 | down | lost #1 | lost top 10 | dogfood #1 |
|---|---|---|---|---|---|
| 25 | 5,166 | 49 | 3 | 2 | 6,383 |
| **40** | **5,158** | **25** | **2** | **0** | **6,380** |
| 60 | 5,146 | 7 | 1 | 0 | 6,374 |

With no charge beyond the gap (screened on the dogfood set), `vistno` and `visnode` lost
`visit_statements_node` from the top 10 to `visit_def_node`, which skips the shorter word.
25 lets a skip beat an adjacent reading on side features (`togsec` → `toggle_section`
#5 → #15); 60 gives back 12 #1s to save one. 40 is the smallest charge that loses no
top 10.

| | #1 | top 10 | found |
|---|---|---|---|
| harness, D41 | 5,052 (74.1%) | 5,915 (86.7%) | 6,213 (91.1%) |
| harness, this | 5,158 (75.6%) | 6,132 (89.9%) | 6,563 (96.2%) |
| dogfood, D41 | 6,301 (88.1%) | 6,774 (94.7%) | 6,835 (95.6%) |
| dogfood, this | 6,380 (89.2%) | 6,876 (96.1%) | 6,986 (97.7%) |

`first+last` goes 46.7 → 59.9% #1 and 51.9 → 78.3% top 10. Ruby's found rate goes 89.9 →
99.4%, Rust's 91.7 → 94.6%. Harness 356 up and 25 down, dogfood 151 up and none down.
Anchored (213 / 359 #1, 432 / 439 top 10, plain / anchored) and the regress cases
unchanged, plus a new one (`braboost`). The two lost #1s:
- `tesfilfiewitdiruplwheraidiruplurlisnotdef` (a 41-letter `abbr3`): both it and the
  name with an extra `tag` word saturate the alignment's 600 cap, so the skip's charge
  never lands and side features decide. The cap's limit, not the skip's.
- `admdembers` (a typo of `addMembers`): `AddJoinModeToChannelMemberships` now holds its
  letters in order through a skip. D14's in-order-versus-near-miss competition, as in D41.

*Latency.* More names match a short query, so recall fetches and scores more rows:
`rsp` 858 → 2,213 candidates (query phase 7.2 → 16.7 ms), `hwia` 112 → 663, `apc` 562 →
1,106. 7 interleaved reps × 58 queries, median / p90 of per-query medians, ms:

| | query phase | first answer | wall |
|---|---|---|---|
| D41 | 2.2 / 14.6 | 3.3 / 16.1 | 16.7 / 34.1 |
| this | 2.6 / 17.5 | 3.9 / 18.7 | 16.9 / 34.0 |
| main (before D40) | 2.0 / 11.0 | 3.3 / 12.7 | 16.2 / 33.6 |
| D40–D42 | 2.6 / 17.2 | 3.9 / 18.3 | 16.4 / 33.4 |

Inside the 50 ms first-answer budget, and wall doesn't move (the git check after the
answer dominates it, D23). Accepted for the recall it buys.

*Not revisited: D30.* `fntfam` still ranks `FONT_FAMILY` fifth: its cost is the `_`
counted as a one-character gap on a step that stays contiguous in letters, which neither
the vowel nor the skip rule touches. D30's measurement stands.

*Reverses if:* short queries' candidate counts show up in first-answer latency on a large
repo. The simpler lever is then a bound on how many words one step may skip, which the
pairs can encode; the rejected alternative is a skip allowed only into the last word,
which is `first+last`'s recipe rather than a reading rule.

## D43 — A top-level type outranks its nested namesakes

**Adopted**, 2026-09-28. User report; recall harness, anchored set and dogfood set against
main (0.58.1), plus a screen of every name defined both at the top level and nested.

*The report.* In a Rails app, `rq Account` ranked `class Account < ApplicationRecord` #2,
behind a `Billing::Providers::Account`, at confidence 0.50 each. `depth` charges nothing
up to two levels (`FREE_DEPTH`), so the model and its nested namesakes tie on every
feature but `extent`, which decides by whichever class is longer.

*The rule.* For an unqualified query, a type (`class`, `module`, `struct`, `enum`,
`trait`) with no parent earns `top_level`, 10 × match quality, when a type of the same
name among the results has one. It is relative to the results, applied after scoring
beside `constructor_owner`, because a per-candidate bonus is a bonus for *languages*: Rust
and Go record no module as a parent, so every type there is top-level. The first cut gave
any parentless type 10 and lost 30 #1s, all Rust: `copy` → the `Copy` trait over `fn copy`,
`tick` → `Tick`, `linnum` → `LineNumber` over `line_number`. That is `FREE_DEPTH`'s
`.esm.js` lesson again. Types only: a method's parent is its owner, not a namespace, so a
free function is no more canonical than a method (and `block_on`'s crate-internal free
function would have gained). A named scope or an anchor says which one is meant:
`Admin::Account` never carries it, and `--anchor`'s `enclosing` (60 a level) outweighs it.

*Sizing.* 568 names are defined both ways in rails, discourse, tokio and django. Where
their #1 lands, by bonus:

| bonus | #1 top-level | changed |
|---|---|---|
| 0 (main) | 375 | |
| 5 | 419 | 44 |
| **10** | **434** | **59** |
| 15 | 451 | 76 |
| 25 | 466 | 91 |

At 10 the changes read as intended: `UsersController`, `GroupsController` and
`EmailController` over their `Admin::` twins, the `MutedUser` and `UserFieldOption` models
over the importer's copies, `lib/search.rb`'s `Search` over `Tags::Search`, rails'
`ActiveModel` module over a generator's class, tokio's `FastRand` over a private copy in
`tokio-stream`. Ten are cross-language (a JS model over a namespaced Ruby one, rails'
actioncable `Connection` over `ActiveRecord::TypeCaster::Connection`); neither side is
more canonical, and main's pick was the longer body. 15 adds reopened builtins (core
extensions' `class String`, `Date`, `Numeric`) over `ActiveModel::Type::String` and the
like; 25 adds `Digest`, `File` and `Method`. The rest of both steps are test classes.

| | #1 | top 10 | found |
|---|---|---|---|
| harness, main | 5,158 (75.6%) | 6,132 (89.9%) | 6,563 (96.2%) |
| harness, this | 5,158 | 6,131 | 6,563 |
| dogfood, main and this | 6,380 (89.2%) | 6,876 (96.1%) | 6,986 (97.7%) |

The harness ranks by name, so it can't see an order among namesakes: 2 up, 14 down, no
lost #1. The one lost top 10, `dscrsp` (`DiscoursePluginRegistry` #7 → #12), is the
feature on a fuzzy match: `DiscourseRssPolling`, a namespace module also nested as
`Jobs::DiscourseRssPolling`, gains 4 points in a near tie. The dogfood set changes 14 top
10s and no source. Anchored call sites are unchanged (213 / 359 #1, 432 / 439 top 10,
plain / anchored). Regress 44 of 47 before, plus three new cases that main fails
(`UsersController`, `MutedUser`, `ActiveModel`).

*Rejected:*
- **A bonus for any definition with no parent**, the report's own wording. Free functions
  in every language but Ruby would outrank methods, which `FREE_DEPTH` exists to prevent.
- **Charging per level from zero.** The same language penalty, per level. Measured in D49,
  with a relative form: none beats this rule.

*Reverses if:* a language starts recording modules as parents (then every type in it is
nested, and the rule reads that language's namespaces as it reads Ruby's), or top-level
declarations that only reopen a class (Ruby core extensions) show up winning in real use.

## D44 — A tie reads as 0.50 already: no `tied` flag, no N-way confidence

**Rejected**, 2026-09-28. The same report as D43 asked that an exact tie lower the reported
confidence or say so (a `tied` field), since both halves of a tie showed 0.50.

*Measured.* On the anchored set (446 call sites, truth by location, so a namesake at #1 is
wrong), today's confidence for #1 is already calibrated where a tie lands: asked plain,
the 323 #1s reported at 0.45–0.55 are right 44% of the time. 0.50 is a coin flip, and
says so.

*Rejected:*
- **An N-way share.** Pairwise, a lead `p` over one rival; across rivals,
  `1 / (1 + Σ (1 − p) / p)`, which equals today's value with one close rival and reads a
  four-way tie as 0.25. Brier score of #1's confidence against being right:

  | | today | N-way |
  |---|---|---|
  | plain | 0.250 | 0.232 |
  | anchored | 0.121 | 0.131 |

  Better plain, worse anchored: the anchor's boosts are evidence, and discounting every
  close rival under-reads them (its 0.30–0.45 bucket is right 61% of the time). A change
  to what every caller reads, and `--show`'s gate, needs to win on both.
- **`tied: true`.** A binary on a graded judgement: 1452 against 1452 and 1443 against
  1442 are the same coin flip, and a flag would call one a tie and the other not.
  Confidence already grades it.

What changed is the wording: README and the skill say that about 0.5 means level with
the next result.

*Reverses if:* callers are seen taking a 0.5 result as an answer (then the scale needs a
word in the output, not only in the docs), or an N-way share that holds up anchored.

## D45 — `block_on` stays at #9: no signal in reach picks `Runtime::block_on`

**Left**, 2026-09-28. Revisits D35 with the scores on main (tokio, pinned):

| # | definition | visibility | score |
|---|---|---|---|
| 1 | `future/block_on.rs` free fn | `pub(crate)` | 1255 (path 33, extent 22) |
| 2–4, 7, 10 | `CurrentThread`, `CoreGuard`, `CachedParkThread`, `BlockingRegionGuard`, `MultiThread` | crate/private | 1221–1237 |
| 5–6 | tokio-test's `block_on`, `LocalRuntime::block_on` | public | 1223 |
| 8–9 | `Handle::block_on`, `Runtime::block_on` | public | 1221 |

*Why nothing here fixes it.* The #1 leads by 34, from its file being named for it, so
any visibility signal that clears it is D35's 30/40 setting, which cost Ruby 0.9 points
of #1. The brief's narrower shape, public over `pub(crate)` only among exact ties, has
no tie to act on: #1 isn't tied with anything. And the public definitions alone still
don't order right: `LocalRuntime::block_on` and tokio-test's out-extent `Runtime`'s, and
`LocalRuntime` is re-exported from `tokio::runtime` exactly as `Runtime` is, so even a
crate-root export signal (D35's reverses-if) would tie them. What makes `Runtime` the
answer is that it's the stable, documented entry point, which rq doesn't index.
`Runtime::block_on` is #1 today, and that is the query to type.

*Reverses if:* extraction records re-exports or stability (`cfg(tokio_unstable)`), and the
two together separate `Runtime` from `LocalRuntime`.

## D46 — `declare var process` is held back by `stub`, not by kind

**Left**, 2026-09-28. DOGFOOD.md read the `@types/node` miss (`process` #3) as kind weight:
`interface Process` has `kind` 15 and a declared `var` 0. On 0.58.1 (`@types/node`
26.6.3) the gap is 189: `interface Process` 1403, `declare module "process"` 1214, the
module's `var process` 1188, the global one in `globals.d.ts` 1155. Both values and the
module take `stub` (−150, D38); the interface doesn't, since a declared type is its own
definition. So a kind rule favouring values for a lowercase query would move the var 15
points of 189, and would read intent into case on an all-lowercase query, which the
`case` rule (and D40) decline to do.

The miss is D38's sizing meeting a namesake that isn't its implementation: `stub` is sized
to lose to the implementation of the same thing, and here it loses to a type whose name
differs only in case. The fix, if one is wanted, is for `stub` to apply only when a non-stub
of the same name is among the results, as D43 does for `top_level`. Not taken here: it's
a change to D38's rule and wants its own measurement on TypeScript, where the harness
has only excalidraw's regress cases.

*Reverses if:* ambient globals show up as misses in real use more than once.

## D47 — Words a fuzzy match never enters: measured, not charged

**Rejected**, 2026-09-28. Revisits D30's `fntfam` → `FONT_FAMILY` (#5) with a rule shaped
differently from its rejected one, which scored a step across `_` as contiguous.

*The idea.* `FONT_FAMILY` is the only candidate `fntfam` reads completely: `FontFamilyKeys`
leaves `Keys` untouched and `FontFamilyHeadingIcon` two words. Between matched letters a
skipped word already costs 40 (D42); before the first and after the last it costs only
its letters, through the unmatched-tail charge. So: charge each whole word the alignment
never enters, in `fuzzy_value`. It changes the value only, never what matches, so the name
index (D23) is untouched.

*Measured*, the same binary through an environment switch, against the charge at 0:

| per word | harness #1 | top 10 | lost #1 | lost top 10 | dogfood #1 | `fntfam` |
|---|---|---|---|---|---|---|
| 0 | 5,158 | 6,132 | | | 6,380 | #5 |
| 5 | | | | | | #2 |
| 10, leading and trailing | 5,210 | 6,136 | 11 | 18 | 6,404 (1 lost) | #1 |
| 10, trailing only | 5,198 | 6,128 | 12 | 21 | 6,400 (4 lost) | #1 |

The gain is where the recipe covers every word by construction: `abbr2` 73.8 → 76.5%,
`abbr3` 87.4 → 88.1%. The losses are where a query stops before the name does, which is
also how people type: `consonants` keeps six letters, and its top 10 falls 84.4 → 83.3%.
`ismtch` loses `is_match_at` #2 → #14 to `is_match`, `dblctn` `db_location_from` to
`db_location`, `updget` `update_digest_and_get` #9 → #96. Both effects are the sampler's
shape more than the rule's merit, so the net +52 isn't evidence either way, and 18 lost
top 10s fails D42's bar. 5 per word is too little to move `fntfam`.

*Reverses if:* a query set drawn from real use (not recipes) shows complete readings
losing to longer names; then the charge sized against it.

## D48 — Fields are indexed, as a `field` kind ranked below its namesakes

**Adopted**, 2026-09-28. Recall harness (D12) with the anchored set and regress cases,
against main at 2467823; symbol counts and index time on the ten pinned corpora.

*The weakness.* No plugin emitted a field, so a struct field, an interface property or a
model field had no symbol: `rq also_in` (rq's `Hit.also_in`, the source of a JSON field)
answered `no_match`, as did `AppState.zenModeEnabled`, `Permission.codename` and
`CommonDirs.PublishDir`. Earlier plugin tests asserted the gap on purpose ("a plain data
field isn't a definition worth navigating to"), so this reverses a stance, not an
oversight.

*The rules.* A new language-neutral `core::Kind`, `field`: a named slot a type declares,
parented by the type's qualified name. All syntactic, each in its plugin:
- **Rust:** each named field of a struct or union, with its own `pub`. Not a tuple
  struct's positions, nor a struct variant's fields (the variant is the target).
- **Go:** each field of a named struct type; an embedded field goes by its type's name
  (`*pkg.List[T]` → `List`), as Go names it. A nested anonymous struct's fields stay out,
  reached through the field that holds them.
- **TypeScript/JavaScript:** a class's property declarations, an interface's property
  signatures, and the properties of the object type a type alias *is* (through unions,
  intersections, parentheses). Not an object literal's properties (values, as D17 kept
  them out), a parameter's or type argument's object type, a property's own nested type,
  a computed name. An arrow-valued property stays a method and `static readonly` a
  constant.
- **Python:** any name a class body binds or annotates, unless `UPPER_SNAKE` (a constant)
  or in an enum (a variant). Not a dunder, not `self.x = …`, nothing inside a def.
- **Ruby:** nothing new. `attr_*` and the schema DSLs already emit methods, which is what
  Ruby navigates to. `Struct.new(:major)`'s members stay unindexed (the constant naming it
  is found); a field kind would mislabel what Ruby exposes as accessor methods.

*Ranking.* A field takes a kind weight of −150 × match quality, the size of `local` (D36)
and `stub` (D38): past what path, extent and kind add together, so it ranks below any
same-named definition that isn't a field; above test code (−400); and, as the only literal
match of its name, above another name's prefix (the exact-to-prefix gap is ~300).
`Type.field`, `Type::field` and `Type#field` scope to the parent as for methods.

*The flood.* Symbols per corpus, main → fields (index file size):

| corpus | symbols | added | DB |
|---|---|---|---|
| rails | 50,993 → 50,993 | 0 | 11.6 → 11.6 MB |
| discourse | 74,812 → 79,114 | +4,302 (+6%) | 17.4 → 18.0 MB |
| django | 44,675 → 54,253 | +9,578 (+21%) | 9.2 → 10.4 MB |
| hugo | 11,060 → 15,083 | +4,023 (+36%) | 2.0 → 2.5 MB |
| excalidraw | 4,919 → 7,136 | +2,217 (+45%) | 1.2 → 1.5 MB |
| tokio | 8,319 → 9,701 | +1,382 (+17%) | 1.4 → 1.5 MB |
| ripgrep | 3,463 → 4,150 | +687 (+20%) | 0.6 → 0.6 MB |
| gin | 1,674 → 1,990 | +316 (+19%) | 0.4 → 0.4 MB |
| rq, trekr (pinned) | 4,429 → 5,220 | +791 (+18%) | 0.9 → 1.0 MB |

The most repeated names: discourse's Ember injections (`@service router;` 219 times,
`currentUser` 124, 2,770 `@service` lines in all), django's `name` (599), `ordering` (174,
mostly `Meta`), `operations` and `dependencies` (migrations), tokio's `inner` (110).

*Burial, measured directly.* For every name outside test paths that is both a field and
some other definition (208 in django, 531 hugo, 559 discourse, 193 tokio, 1,907 over nine
corpora), `rq <name>` ranked a field first on 17. Each is a field over a namesake that
takes a penalty of its own: a test-scoped or test-path definition (ripgrep's `prev` in
`mod tests`, discourse's `hide_profile` in a page object), or another field.

*Recall.* Against main: #1 5,158 → 5,160, top 10 6,132 → 6,149, found 6,563 → 6,583; 22
sources up, 14 down, Ruby unchanged. The gains are not evidence for fields: ground truth is
items only, and rank is by name, so a field that shares a source's name (tokio's `uring`,
rq's `lang`) now counts as finding it. The losses are the real signal:
- `binimplicit` (ripgrep): `binary_implicit`, a field, over `binary_detection_implicit`
  #1 → #2. It reads as the query better; ambiguous.
- `src` (rq): `Source` #2 → out of the top 10, behind the fields literally named `src`.
- Anchored: plain top 10 432 → 431; `modal` (discourse) #10 → #62 plain, behind 52
  `@service modal;` injections, since the Ruby truth sits in a spec path (−400). Anchored
  it is unchanged, as is every anchored number (213 / 359 #1, 439 top 10).
- Regress: 44 → 51 of 54, the seven new field cases (`also_in`, `Hit.also_in`,
  `CommonDirs.PublishDir`, `RootConfig.BaseURL`, `AppState.zenModeEnabled`,
  `Permission.codename`, `AbstractUser.email`); none lost.

*Cost.* Index time unchanged within noise (median of 5 interleaved, load ~50: django 1.56
→ 1.49 s, discourse 2.43 → 2.54 s, hugo 0.51 → 0.49 s). Query latency on the 58 hand-picked
queries, 5 reps: first answer 4.7 / 24.3 → 4.7 / 25.6 ms (median / p90).

*Rejected:*
- **Not indexing fields.** The measurement above is the case against the flood: a field
  takes #1 from a real namesake almost never, and the one plain top 10 lost is to test
  code. Without them, `rg` is the only way to a JSON field's or a model column's source.
- **A −400 field weight** (the test-path size, so an exact field loses to another name's
  prefix). Against −150: recall 1 fewer #1 and 6 fewer top 10 (all name-coincidence
  sources, as above), and on real queries it answers the wrong thing: django's
  `verbose_name` gives `verbose_name_raw`, a method the query only begins, where the field
  is what was typed. rq's `recency` is the same shape; the aspiration test now asks for
  the field there and keeps the helper under `recency_b`.
- **Dropping bare decorated class fields** (`@service modal;`), which would cut most of
  discourse's 4,302. It needs a rule that also drops `@tracked count;` state, or a list of
  decorator names, a per-framework list as D37 turned down.
- **Instance attributes (`self.x = …`, `this.x = …`).** An assignment in a method body is
  a use as often as a declaration, and each one would be another symbol per method.

*Reverses if:* field noise shows up in daily use where a namesake exists (DOGFOOD.md; then
the weight moves toward −400, with `verbose_name` as the price), or Ember-style injections
dominate a JS codebase's results (then the bare-decorated rule).

## D49 — Nesting charged per level: measured, and D43 stays

**Rejected**, 2026-09-28. Asked after D43: rather than a bonus for one case, why not a small
charge for every level of nesting beyond the one queried? D43 had measured only "+10 for
any parentless type" and rejected per-level charging by argument. These are the numbers.

*Method.* One index per screen, built once; each variant a throwaway build reading the
constants from the environment, so every row ranks the same rows. Against main (0.59.0,
D43 on): the recall harness (sourced queries, Ruby and Rust) with regress and the anchored
set, the dogfood set (rq and trekr, Rust), and D43's 568 names defined both top-level and
nested in rails, discourse, tokio and django.

*Variants.* D43 off in all of them, since each is meant to subsume it.
- **A, absolute:** `depth` charged from level 0 or 1 (`FREE_DEPTH`) at 5, 10 or 15 a level.
  The literal reading: an unqualified query asks for depth 0.
- **B, relative:** each result charged per level deeper than the shallowest same-named
  result. A qualified query's results all sit under its scope, so the shallowest is the
  queried depth.
- **C:** B for types only (`Ct`); B replacing `depth` (`Cr`); `Ct` capped at one or two
  steps.

| variant | #1 | Ruby / Rust #1 | top 10 | lost / won #1 | regress | anchored #1 plain / anchored | dogfood #1 (lost) | names top-level (changed) | discourse JS #1 |
|---|---|---|---|---|---|---|---|---|---|
| **main (D43)** | **5,160** | **1,360 / 3,800** | **6,148** | | **54 / 57** | **213 / 359** | **6,380** | **434** | **274** |
| D43 off | 5,160 | 1,360 / 3,800 | 6,149 | 0 / 0 | 51 | 213 / 359 | 6,380 (0) | 375 (59) | 275 |
| A, from 0, 5 | 5,149 | 1,356 / 3,793 | 6,149 | 30 / 19 | 53 | 216 / 359 | 6,388 (8) | 417 (20) | 280 |
| A, from 0, 10 | 5,147 | 1,351 / 3,796 | 6,143 | 34 / 21 | 54 | 214 / 359 | 6,387 (13) | 443 (11) | 287 |
| A, from 0, 15 | 5,128 | 1,339 / 3,789 | 6,135 | 57 / 25 | 54 | 217 / 360 | 6,390 (18) | 459 (26) | 301 |
| A, from 1, 5 | 5,159 | 1,359 / 3,800 | 6,149 | 11 / 10 | 51 | 216 / 359 | 6,380 (0) | 374 (63) | 275 |
| A, from 1, 10 | 5,155 | 1,355 / 3,800 | 6,144 | 9 / 4 | 53 | 214 / 359 | 6,380 (0) | 392 (45) | 280 |
| A, from 1, 15 | 5,151 | 1,351 / 3,800 | 6,141 | 14 / 5 | 53 | 217 / 360 | 6,380 (0) | 399 (49) | 282 |
| B, 5 | 5,158 | 1,359 / 3,799 | 6,148 | 6 / 4 | 54 | 217 / 358 | 6,377 (3) | 426 (11) | 277 |
| B, 10 | 5,149 | 1,356 / 3,793 | 6,147 | 15 / 4 | 54 | 217 / 359 | 6,377 (3) | 443 (10) | 278 |
| B, 15 | 5,148 | 1,355 / 3,793 | 6,146 | 17 / 5 | 54 | 218 / 360 | 6,377 (3) | 460 (28) | 278 |
| Cr (B, no `depth`), 5 | 5,157 | 1,358 / 3,799 | 6,156 | 16 / 13 | 53 | 216 / 359 | 6,377 (3) | 417 (20) | 270 |
| Cr, 10 | 5,149 | 1,356 / 3,793 | 6,156 | 24 / 13 | 54 | 215 / 359 | 6,377 (3) | 443 (11) | 271 |
| Cr, 15 | 5,148 | 1,355 / 3,793 | 6,154 | 26 / 14 | 54 | 217 / 360 | 6,377 (3) | 459 (26) | 271 |
| Ct (B, types), 5 | 5,161 | 1,360 / 3,801 | 6,149 | 1 / 2 | 54 | 213 / 359 | 6,380 (0) | 426 (11) | 276 |
| Ct, 10 | 5,161 | 1,360 / 3,801 | 6,149 | 1 / 2 | 54 | 213 / 359 | 6,380 (0) | 443 (10) | 277 |
| Ct, 15 | 5,161 | 1,360 / 3,801 | 6,149 | 1 / 2 | 54 | 213 / 359 | 6,380 (0) | 460 (27) | 277 |
| Ct, 5 capped at 10 | 5,161 | 1,360 / 3,801 | 6,149 | 1 / 2 | 54 | 213 / 359 | 6,380 (0) | 425 (10) | 276 |
| Ct, 10 capped at 10 | 5,161 | 1,360 / 3,801 | 6,149 | 1 / 2 | 54 | 213 / 359 | 6,380 (0) | 434 (0) | 277 |

Found is unchanged everywhere (6,583 harness, 7,008 dogfood); lost / won is against main.
More top-level namesakes is not better past D43's 434: that is where reopened builtins
start to win (D43's sizing).

*A, from level 0,* is `FREE_DEPTH`'s language penalty back again. Every method has an
owner, so it loses to a free function or a type in a language that leaves those at the
top: `tick` → the `Tick` struct, `linnum` → `LineNumber`, `member` → `Member`, trekr's
`place` → `Place`, and in discourse a Ruby method → a JS helper (`to_array` → `toArray`,
`flrtyp` → `FilterTypeValueSuggester`). JS takes discourse's #1 on 6 to 27 more queries.
Ruby loses #1 at every setting. The dogfood set gains (+7 to +10) because rq's and trekr's
own free functions win there, but it also loses 8 to 18.
*A, from level 1,* leaves Rust alone (a method sits at level 1) but can't see D43's case:
`Admin::UsersController` is at level 1 too. It fails one to three regress cases D43 passes,
puts 374 to 399 namesakes at the top level against D43's 434, and still loses Ruby #1s.

*B* is the same penalty in relative form. Where a free function and methods share a name,
every method is one level deeper: tokio's `schedule` loses to the `Schedule` trait, and
ripgrep's `shortest_match` methods to `shortest_match_at`, charged for a test's free
`shortest_match`. D43's "a function's parent is its owner, not a namespace", measured.
Dropping `depth` for it (Cr) is worse.

*Ct,* types only, is clean on every screen but the namesakes. Its one lost #1 is a typo's
near tie: `sleect` → the `select` method over `ActionView::Helpers::Tags::Select`, charged
for being deeper than a test's `ReservedWordTest::Select`. Per level, it is D43 at another
size: at 5 it misses the `Admin::` controllers D43 fixed; at 10 or 15 it charges
`ActiveModel::Type::String` two levels and ranks the core extensions' `class String`,
`Date`, `Numeric` and `Method` above the real classes, the step D43 sized to stop short of.
The second level buys two right answers D43 misses, where the nested namesake's longer
body outweighs 10 (`AboutController` over `Admin::Config::AboutController`, the
`AiToolAction` model over `DiscourseAi::Automation`'s), against four builtins and three
test classes flipped the other way. Capped at one step, Ct is D43 restated as a penalty:
the same 434 namesakes, +1 net #1 on the harness (one lost, two won, fuzzy near ties).

*So:* no per-level charge beats D43. The one that matches it is a flat step, the same size,
charged to every type deeper than its shallowest namesake instead of credited to the top
level. That is a rewording with one lost source, not a simpler rule, so D43 stays.

*Reverses if:* a language records its modules as parents (D43's own reverses-if). Then
nothing is top-level there, and the capped relative form (a type one or more levels deeper
than its shallowest namesake: −10 × match quality) is the drop-in, measured here as equal.

## D50 — The checkout is the index unit; a file version is stored once

**Adopted**, 2026-09-28. The reproduction is `tests/checkouts.rs`; numbers at the end.

*The bug.* Identity is the remote (`github.com/org/repo`), so every worktree, clone and
detached checkout of one project shared one set of rows, and `files` was keyed by
`(repository_id, path)`: the last checkout to index a path won. Two worktrees where
branch A adds `Widget#alpha` and branch B renames `old_name`: index A, then B, and a
search for `alpha` from A found nothing. It said `warming` (exit 2) because A's HEAD
differed from the one recorded, which was B's, and a background warm then re-indexed A
over B; with the warm in-process it was a definitive miss (exit 1). B's next hit re-parsed
its own file back. Answers flipped with every switch, each paid for by re-indexing.
Coverage, the indexed HEAD, the edited set, the commit-times HEAD, the warm lock and
verdict and the branch-file cache were per repo too, so one checkout's state decided the
other's warm.

*What.* Two ideas, each a key change rather than a special case:
- **The checkout is the index unit.** A `checkouts` row (a root path) owns coverage and
  every per-tree cache. A search is scoped to it, and its rows carry their `root`. The
  repository stays the logical project: JSON `repo`, the grouping `-a` spans, and the
  name index's unit.
- **A file version is stored once per repo.** A `files` row is now `(repository_id, path,
  content_hash)`, and symbols hang off it as before. `checkout_files` maps each checkout's
  paths to versions, with that checkout's `mtime` and `git_ts` (commit times follow a
  branch's history, not the bytes). A second worktree reads and hashes its files, finds the
  versions, and parses only what differs; a pass loads the repo's `(path, hash)` set up
  front so a worker skips a known version's parse, not just its write.

*Why path and bytes, not bytes alone (trekr's blob).* trekr's facts are "a pure function of
a blob's bytes". rq's extraction isn't: the plugin is chosen by extension, `.d.ts`
declarations are stubs, and the TS grammar differs from TSX's. The extractor's whole input
is `(path, bytes)`, so that is the key; the only sharing it gives up is identical content
at two paths, which a rename across branches produces and which costs one parse.

*No `--gc`: a version nobody maps is deleted when the last map row lets go of it*, in the
same transaction (a path rewritten, a file forgotten, a checkout pruned or dropped). An
orphan can't exist, so nothing needs collecting. Rejected: keeping versions until a `--gc`
(trekr), so switching a checkout back to a branch parses nothing. Every saved edit mints a
version, so the store grows with editing rather than with code, and it needs a collector
with a retention policy. Switching back re-parses only the files the branches differ in,
as it did before; a sibling worktree on that branch keeps them alive anyway.

*The name index stays per repository*, over every version's names and paths. It is a
screen: a name only another checkout defines passes it and fetches no rows, because the
fetch joins the checkout's map. Candidates are still exactly what `score` accepts from this
checkout's rows (D23's property). It was already a superset over time, holding names
deleted since its last rebuild. Rejected: an index per checkout (a rebuild and a copy of
the name bytes per worktree, for keys nearly all shared) and a shared base with a
per-checkout delta (D23's declined layering). A cold pass suspends the index only when the
*repo* holds no versions: a new worktree's first pass appends the few names it adds.

*`-a`* searches every checkout. Rows of one version fold to one hit, the current
checkout's when it maps it, else the newest checkout's; so do rows of different versions
that define the same name, kind and parent at the same path, whatever line each is on,
which is what two branches that differ elsewhere in the file look like. The first cut
also required the same line, and an edit above a definition defeated it: with five
rails worktrees `rq -a find_by` listed `core.rb`'s `find_by` three times (lines 255,
259, 260), 40% of `-a` top 10s changed, and other repos' answers were pushed down —
search, not navigation. Rejected: folding only when the lines are near, a threshold
with nothing to derive it from; the path, name, kind and parent already say which
definition it is, and the one kept is the checkout you're in or the newest. The first fold happens in SQL, one
row per version, before the candidate cap: folding after it let k checkouts of one repo
cut the cap to 8,000/k definitions, which dropped 8,771 of them across five rails
worktrees and crowded out every other repo. Checkouts far enough apart still hold one
definition in several versions, so the name index's fetches count definitions against
the cap when unscoped; a fuzzy `teco` over five rails worktrees 300–2,000 commits apart
recalled 3,201 definitions against 8,000 versioned rows, and now 4,812, the union of
what each worktree finds alone. Scoped, a row is a definition and the count is rows,
as before. The current-repo boost follows
the scope: it goes to the checkout you're in (the feature keeps its name, `current_repo`).

*Surface.* `--status` is one row per checkout, with `root` beside `repo`. Hits and
outlines already named the checkout by `root`, so the field keeps that name rather than
adding a `checkout` synonym. `--drop` inside a checkout drops that checkout; given a
repo identity, every checkout of it.

*Migration (v23).* `files` is rebuilt as versions, keeping ids so symbols stay put. Each
repo's rows are mapped to one checkout still on disk, the one a search last verified
(the newest `warm_verified:` stamp) or else the newest registered, which keeps its
coverage; other checkouts start unindexed and warm on their next search, parsing only
what differs from the versions already there. The first cut took the newest registered
checkout whether or not it existed: usually a short-lived agent worktree, often gone, so
`-a` answered from a deleted tree and the live ones started empty. Per-tree caches keyed
by repo are dropped rather than guessed at: the next sweep records them again. A repo
with no checkout is unreachable and goes, name index too.

The upgrade holds the write lock throughout, 11.4 s on a store of 1.5M symbols, and
seven of eight rq processes opening it meanwhile failed "database is locked" (exit 74)
at the 3 s busy timeout. An opener that finds the schema behind now waits up to five
minutes for the lock, and the one that upgrades says so on stderr.

*Dead checkouts.* A checkout whose root is gone from disk is forgotten before `-a`,
`--status` or an index pass reads the others: a stat per checkout, a write only when one
is gone. Only pruning on a sibling's index pass left `-a` answering from deleted trees
(and preferring them, being newest) and `--status` calling them `complete`. When a
repo's last checkout goes, the repo goes with it.

*Measured.* Release builds against main (0.59.0), on a shared machine whose load is
given per table. Two rails worktrees 300 commits apart (486 files differ) and a third
on the same commit as the first.

`make recall BASE=main --anchored`: 0 sources moved, the top 10 changed in 0 of 6,879
queries, regress 54 of 57 on both, anchored unchanged (213 / 359 #1, 431 / 439 top 10,
D49's main row). A single checkout ranks exactly as before.

| rails store, vacuumed | MB |
|---|---|
| main, one checkout | 11.2 |
| this, one checkout | 11.7 (+4.5%: the map, with its path) |
| this, two worktrees | 14.3 |
| two full copies | 23.4 |

| `rq --index` of a worktree, 5 reps, load 8, ms | default jobs | one job |
|---|---|---|
| cold, main | 848 | 2,927 |
| cold, this | 847 | 3,472 |
| after a sibling on the same commit | 170 | 214 |
| after a sibling 300 commits away (12,609 new symbols) | 321 | 841 |

An earlier run at load 5 agreed: cold 619 / 620, same commit 152, 300 commits away 259
(one job: cold 1,967 / 1,963, 178, 659). What a sibling pays for is reading and hashing
every file, parsing what differs, and its own `git log` for commit times (56 ms of the
same-commit pass, since commit times follow the checkout's branch).

| 582 rails queries × 5 reps, interleaved, load 8–13, ms (median / p90 / p99) | recall | query phase | first answer |
|---|---|---|---|
| main, worktree A alone | 1.45 / 6.01 / 14.88 | 1.71 / 8.72 / 25.52 | 32.42 / 42.13 / 60.38 |
| this, A alone | 1.53 / 6.31 / 18.29 | 1.79 / 9.80 / 28.92 | 3.22 / 11.66 / 31.36 |
| this, A beside B | 1.60 / 6.69 / 18.48 | 1.84 / 10.09 / 28.05 | 3.23 / 12.24 / 30.55 |
| this, B beside A | 1.54 / 6.71 / 18.82 | 1.81 / 10.43 / 31.60 | 3.48 / 12.63 / 33.98 |

The price is one seek into `checkout_files` per candidate row: recall +5% at the median
and p90, +23% at p99, where queries fetch thousands of rows. Making its `file_id` index
cover `mtime` and `git_ts` saved a second seek (recall p90 5.37 → 5.26 in an earlier
run); dropping the `checkouts` join for the root measured within noise and stayed. A
sibling's versions cost the scan little: the screen passes its names, the fetch finds no
rows. Plain clones (`make recall --bench`, 58 hand queries × 5, load 12–15): query phase
2.8 / 18.7 → 3.1 / 22.1 ms, first answer 4.1 / 20.1 → 4.2 / 23.1.

First answer in a worktree fell tenfold for a reason next door: every fast path in the
git layer assumed `.git` is a directory, so a linked worktree forked git for HEAD and,
with no stamp for its branch-file cache, ran `git diff` on every query. They now follow
the `.git` file to the worktree's own dir and its `commondir`. Main paid the same, which
is why its first answer here is 32 ms against the 2–4 ms a clone gets.

*`-a` over five worktrees*, after the fixes above (rails clone at `main`, and
worktrees 300, 600, 1,000 and 2,000 commits back, all indexed; 1,163 rails queries,
`--limit 0`, from the 300 worktree). Against the union of what each worktree finds
alone, counting a declaration folded into `also_in` as found: D50's first cut (main)
missed 22,134 of 243,452 definition sites in 26 queries and returned 169,968 duplicate
rows in 1,006; now none missing and no duplicates. Latency, `--profile` phases, 3 reps
interleaved, load 7–23, ms (median / p90 / p99):

| | recall | first answer |
|---|---|---|
| main, one checkout | 1.53 / 6.17 / 18.27 | 3.33 / 11.79 / 31.70 |
| this, one checkout | 1.54 / 6.19 / 17.68 | 3.13 / 11.55 / 28.14 |
| main, `-a`, one checkout | 2.28 / 7.45 / 19.36 | 3.83 / 12.58 / 29.98 |
| this, `-a`, one checkout | 2.33 / 7.66 / 22.28 | 3.86 / 12.72 / 31.19 |
| main, `-a`, five | 2.72 / 15.12 / 54.01 | 4.84 / 22.88 / 70.09 |
| this, `-a`, five | 2.72 / 13.07 / 39.77 | 4.38 / 18.12 / 47.83 |

Five checkouts still cost `-a` about twice one at p90 and p99: the name index holds
every version's names, and each surviving row pays the per-version checkout pick.
Both of D50's levers were already in (the covering `checkout_files` index; the
`checkouts` join measured within noise), so nothing further was tried.

*Correct from each worktree.* All 1,163 rails harness queries, top 10 from each worktree
with its sibling indexed against the same worktree indexed alone: identical, 1,163 of
1,163 from both, and no row from the other checkout. `tests/checkouts.rs` pins the
reproduction (worktrees, clones of one remote, a detached checkout) and the sharing,
`-a`, `--status` and `--drop` behaviors. rq's own main and `checkouts` worktrees on one
database: main's first index stored 950 of its 1,511 symbols, sharing the rest.

*Migration.* v23 on a rails database built by 0.59.0: 20–27 ms including the `--status`
that opened it; foreign-key and integrity checks clean. Tables are rebuilt SQLite's way
with foreign keys off for the upgrade transaction; enforcement is back on for every write
after it. An rq older than 0.54.1 lowered the version of a newer database it opened, and
re-running pre-v23 steps on the new shape would fail, so a database that already has
`checkout_files` resumes the ladder at v23.

*Rejected: identity by path, no sharing* (each checkout its own repo row, files and name
index). No join, so search would match main exactly, and no versions table or release.
But a second worktree would cost a cold pass (847 ms at rails against 170, and minutes on
a monorepo where a first query blocks on it) and a full copy (+11.7 MB against +2.6),
paid by every worktree an agent makes for a task. The sharing is about 80 lines (the
versions table, `release`, the parse skip); the rest — checkout-scoped coverage, caches,
scope and output — either shape needs.

*Reverses if:* the per-row seek shows up against the 50 ms budget at scale, where
denormalizing the checkout onto `symbols` (a row per checkout per symbol) trades the
sharing back for a seekable `(checkout, name_lower)` index; or extraction stops reading
the path, when bytes alone can key a version and renamed files share too.

## D51 — A database rq can't use is set aside and rebuilt, or kept for a newer rq

**Adopted**, 2026-09-29. `src/store/recover.rs`; tests there and in `tests/recovery.rs`.

*The problem.* The index is a cache, but a database rq couldn't use left every command
failing until someone deleted it by hand: a file that isn't a database, a truncated one, or
an upgrade step that errors all came back as exit 74 on every run. Meanwhile an older rq
that opened a newer rq's database queried it as its own and failed on SQL
(`no such column: fi.mtime`, 0.59 against v23).

*What.* `Store::open` sorts every way an open can fail into one of three:
- **Broken:** SQLite says the file is corrupt or not a database (at any statement of the
  open, including the schema read that ends it), an upgrade step fails for a reason other
  than the environment, the version is negative, or a table the schema creates is missing.
  The file and its WAL move to `<name>.broken-<unix time>`, the shared-memory file is
  deleted, and a fresh database is created. The previous set-aside copy is deleted first, so
  at most one is kept. One line on stderr says what happened and where the old file is;
  stdout and the exit code are the command's own, so `--json` sees `not_indexed` or
  `warming` like any first run, and the usual rebuild-on-need takes it from there.
- **Newer:** the version is above this rq's. The file is never written. This rq opens
  `<stem>.v<its version>.<ext>` beside it (`rq.v23.db`) instead, says so once when it
  creates it, and works normally from it.
- **Failed:** busy, locked, disk full, I/O, permissions, read-only, out of memory. A new
  file would meet the same failure, so the error is reported as before (74).

The upgrade runs in one transaction, as it did, so a step that fails midway rolls back and
the copy set aside is the database as the older rq left it: evidence for the bug report.

*Stamps.* `user_version` stays the schema version. `meta` gains `created_by` (the rq that
laid down a fresh schema) and `schema_by` (the rq that brought it to its current schema),
written inside the schema transaction, so they cost no extra write. `schema_by` is what the
side-store message quotes ("written by a newer rq (0.61.0)"). Rejected: a last-opener
stamp. It would take the write lock on the read path whenever the binary changed, and
nothing needs it: the schema version decides compatibility, and the rq that owns that
schema is the one worth naming.

*Concurrency.* An advisory lock on `<db>.lock` is held shared while opening and exclusive
while setting a file aside. A file not laid down yet (missing or empty) is opened under the
exclusive lock too: every opener of a burst sees it empty, and each would otherwise write
its own first page (D65's `auto_vacuum`), the commits queued behind one another against a
single busy timeout, so on a slow disk the last opener failed "database is locked". An opener that finds the file broken takes the exclusive lock,
then compares the file's (device, inode) with what it saw before opening: if it changed,
another process already set it aside, and this one opens the new file. So exactly one
process moves it and says so, and none can move a fresh database another has started
writing to (the eight-thread and six-process tests check both). The shared lock keeps an
opener off the old file while its WAL and main file move; the WAL moves first so a new file
never adopts the old WAL. A process that already had the old file open finds out on its
next write, which SQLite refuses as `SQLITE_READONLY_DBMOVED`.

*Side stores, not a refusal or a rebuild.* Two installed versions (a brew release and a dev
build, or an agent's pinned copy) are normal. An older rq that rebuilt a newer database
would ping-pong, each version wiping the other's index on every alternation; one that
refused would fail every command until upgraded. The side store costs a second index on
disk and a cold first search, and both versions keep working. When a newer rq lays down
its schema at the main path, it deletes its own version's side store (the main path is
its own again) and any older version's unused for 30 days; side stores are found by
probing their names, not by listing the directory, because `RQ_DB` can sit in a directory
of hundreds of thousands of files (listing a 445,000-entry `$TMPDIR` on each schema write
took the burst-of-openers test from 1 s to 50 s).
Rejected: a newer rq adopting an older rq's side store. It is a cache of the same repos at
an older schema, and adopting it would mean migrating a file some older rq may still be
writing.

*Not done.* No `PRAGMA quick_check`: it reads every page, 20–30 ms on a 12 MB rails index
against a 50 ms first-answer budget, and WAL gives no "unclean shutdown" signal to reserve
it for. It isn't needed for truncation either: SQLite compares the header's page count
with the file's size on the first read, which the open's schema read triggers (the
truncation tests cut a database in half). Damage deeper in a file than the open reads
still fails the command that reaches it. The open costs 0.5–0.6 ms against 0.5 ms before
(rails, `--profile` "store open").

*Reach.* Only rq from this release on recovers or keeps a side store. rq 0.60.0 and older
opening a later schema still fail on SQL; the first schema bump after this one is the first
an older rq steps around.

*Reverses if:* a real index turns out to be worth more than a rebuild (it's a cache today),
or side stores pile up in practice; then the older rq refusing with a clear message is the
simpler shape.

### D51 addendum — an older rq already mid-pass at the upgrade: accepted

An older rq that opened the database before a newer one migrated it keeps its connection
and finishes its pass with its own extractor, writing fresh hashes and `complete`. The
newer schema's requeue (v24, v30, v31) then misses those files until each is next edited
(measured: an 0.61.1 `--index` of discourse with 0.61.2 migrating 2 s in left 6,051 of
14,399 files at the old extraction). Their rows are what the older release gave, not wrong
ones. Rejected: "a `stale:` hash means warming" (misses those 6,051, and needs a
`content_hash` index), and a per-file extractor stamp (sound, but a column, an index and a
new requeue mechanism for an upgrade-time race). *Reverses if:* a requeue fixes rows that
are wrong rather than improved, so a stale extraction would mislead.

## D52 — An answer from a half-built index says so, and a guess waits

**Adopted**, 2026-09-30. `held_back_by` and the poll in `src/cli/wait.rs`, `disclose_warming` in
`src/cli/query.rs`;
`begin_pass`/`passes` in `src/store/marks.rs`; e2e tests `a_prefix_match_from_a_partial_index_*`,
`an_exact_match_from_a_partial_index_*`, `a_search_waits_on_another_process_*`.

*The problem.* A user on a ~93k-file Ruby monorepo, after an upgrade rebuild or `--drop`:
`rq User` answered `admin_approval_tool.rb` and `rq Order` a model named for something
else, both `source: index` at normal confidence, while `class User` wasn't indexed yet.
Reproduced on a 100k-file Ruby corpus with a fresh index: `User` →
`UserFieldsController` (prefix, 0.9), `Order` → a method `ordered_variable_defaults`
(prefix, 0.9), `Account` → a method `account` (0.84). Two causes:
- The warming poll accepted any **prefix** match as the answer. The demand tier (D11)
  parses files containing the name in path order, so on a large repo hundreds of
  `user_*` names commit before `user.rb` does.
- The poll stopped when **this process's** warm ended, while another process (the
  detached warm, an upgrade rebuild, an `rq --index` elsewhere) was still filling the
  index. And no hit said the index was partial.

*What.*
- **Settled.** On a checkout not yet `complete`, the top match answers only when no unread
  file can beat it on its name: an exact match carrying `case` (the capitals typed agree),
  or any exact, prefix or constructor match once this search's warm has
  read every file containing the name — the demand tier's walk completing, which the warm
  now reports. Anything else keeps the poll waiting.
- **The wait follows whoever is indexing.** A pass over an incomplete checkout marks it in
  `meta` (`pass:<root>:<pid>`, cleared at its end, a dead pid's mark cleared by the next
  pass) and records how many source files the tree spans (`span:<root>`, from the
  `git ls-files` the pass enumerates with). The poll waits while its own warm runs, or
  another live pid holds a mark or the warm lock (which a `--warm` child holds across
  its passes), within the wait budget as before.
- **Not settled when the wait ends** (`--no-wait`, `--wait`, the budget, Ctrl-C, or
  nobody left indexing): `{"status": "warming", "query", "warming", "provisional": [hits]}`,
  exit 2. Text prints the hits and one stderr line. `--show`/`--open`/`--web` don't act
  on it.
- **Every index hit from an incomplete checkout** carries `warming: {read, of,
  interrupted, hint}`: files held, files the tree spans (omitted before any pass counted
  them), whether nothing is indexing it (no live mark, and this rq leaves no warm
  behind), and what to run. `confidence` is scaled by `read / of`, floored to two
  places. Text adds one stderr line. No schema change: `meta` holds the marks.

*Shape.* trekr answered the same report first (its DEC-320) with `warming: {read, of,
interrupted, hint}` on every answer, confidence scaled by the share read, and exit 2 for
"no answer yet". rq already says `warming` for that state and exits 2 for it, so the
same object fits without new vocabulary. Exit 2 stays one shape — the status object a
miss already gets — with `provisional` added, rather than a result array that exits 2:
a caller that branches on the exit code reads the same object it always did.

*Measured.* The 100k corpus (97k Ruby files; full index 19.6 s, release, 8 cores, load
3–12 from other work), a fresh store per sample, a rebuild driven by another process
(`rq --warm`, as an upgrade or `--drop` leaves), the query issued 1 s (~6k files read)
or 4 s (~25k) in, `--json -l 2` with default settings. 26 capitalized class names; a hit
is correct when it is one of the complete index's top-scoring results (ties included).

| | base, 1 s | new, 1 s | base, 4 s | new, 4 s |
|---|---|---|---|---|
| correct top hit | 10/26 | 15/26 | 17/26 | 23/26 |
| wrong, undisclosed | 16 (conf up to 1.0) | 0 | 9 (up to 1.0) | 0 |
| wrong, disclosed `warming` | — | 11 (conf ≤ 0.11) | — | 3 (≤ 0.18) |
| top is a definition of the name | 19/26 | 25/26 | 22/26 | 26/26 |
| exit 2 | 0 | 0 | 0 | 0 |
| latency p50 / p90 | 286 / 524 ms | 309 / 1121 ms | 1412 / 1836 | 1427 / 2497 |

Every remaining wrong answer is a class of the right name in another place — another
`Logger`, another `Request` — the case the disclosure is for. A complete index answers
byte-for-byte as before (26 names plus 7 more, `-l 5`), warm latency within noise
(median 133 vs 134 ms over three rounds), and `make recall BASE=main` is unchanged:
0 up, 0 down, top 10 changed in 0 of 6,879 queries.

*The cost: queries without a capital.* `user`, `account`, `order`, `topic`,
`connection_pool`, `perform` and the prefix query `ConnectionPo`, 1 s into the same
rebuild: base 3 of 7 right in ~0.3 s; new 7 of 7 right in 4–25 s, since only the
demand walk's end settles them (it reads all 97k files and parses every one holding the
name while the rebuild competes for the CPU, and the cold pass's suspended name index
makes each poll's recall ~1 s). It is paid once per cold rebuild, within the wait
budget, under the block-until-answered rule that correctness beats a first query's
latency.

*Rejected.*
- **Any exact match waits for the demand walk too** (every answer settled the same way).
  Measured as a third arm: 19/26 and 17/26 correct against 15/26 and 23/26, at p50 10.4–
  10.7 s and p90 27–40 s. Reading every file holding the name settles the *name*, not
  the ranking among a hundred exact `Client`s, which still moves until the whole tree is
  in.
- **Any exact match answers early, capital or not.** `Order` answered the `ORDER`
  constant in the 1 s run, and `account` a method `account` where the class ranks
  first; `case` is what says the capital was meant.
- **The live scan for the exact name instead of waiting.** The demand walk already is
  that scan, persisted; a second, unpersisted one would race it for the same files.
- **Looping passes in the search's own warm** so a fuzzy query on a repo above the
  per-pass cap (50k files) waits for the whole index. A capped pass stopping is what
  `warm_progress` pins; such a query now reports `warming` with its provisional hits
  rather than answering, and the detached warm carries on.

*Reverses if:* lowercase or prefix queries during a rebuild draw complaints about the
wait (then accepting any exact match early, which would have got 4 of the 6 lowercase
queries above right, is the cheaper trade), or the poll's recall on a suspended name index is fixed and the
demand walk gets cheap enough that waiting for it costs nothing.

### D52 addendum — what a pre-release hunt changed

- **`--wait` is a deadline at a terminal too.** Following other processes' passes made an
  interactive wait end only when the last of them did: `--wait 3` under a pty waited 20 s
  behind an `rq --warm` rebuild of the 100k corpus. An explicit `--wait` now bounds every
  caller; without one, a terminal still waits until answered (the progress line shows,
  Ctrl-C escapes). A poll that, at the last poll's cost, would end past the deadline is not
  started — on a cold pass each costs about a second.
  The rest of the overshoot was after the answer: the search's own pass, cut short, rebuilt
  the suspended name index and read commit times (~1.2 s) that the still-running pass
  would redo at its end. A pass cut short while another live pass fills the checkout now
  leaves both to that one. Piped `--wait 3`, 1 s into the rebuild: 4.0–5.3 s → 2.8–3.2 s.
- **Settled means no file a retry would read can beat it.** Under `-a`, the demand walk
  read only this checkout, but its flag settled a prefix match from any checkout; and a
  prefix match from a checkout nothing was indexing stayed provisional forever, asking for
  a retry that reads no more of it. A literal match now settles once neither this checkout
  (demand walk done, or nothing left to warm) nor another checkout someone is indexing can
  hold the name unread; a fuzzy one once neither has anything unread. `continuing` (and so
  `interrupted: false`) belongs only to the checkout this search leaves a warm behind for,
  and another checkout's hint names its root (`rq --index <root>`). Outside `-a` nothing
  changes: this checkout is the only one read.
  A second hunt found the rule applied only to a top match from an incomplete checkout:
  from a complete one, `-a` answered `widget_maker` (prefix, 0.9, exit 0) while another
  checkout being indexed held `class Widget` unread, and never waited, since only its own
  warm made it poll. The rule now holds whatever checkout the match came from, the
  search waits on another checkout's indexer as on its own warm, and a provisional
  answer's `warming` and hint describe the checkout holding it back rather than the top
  match's.
- **`read` and `of` count one population.** `read` counts every file the index holds;
  `of` counted what `git ls-files` lists, so the untracked files an explicit index reads
  pushed `read` past `of`, and the clamp hid the unread tracked files ("6 of 6 files read",
  confidence 1.0, with two tracked files unread). `of` is now git's tracked files plus
  those the index holds that git doesn't, recounted at a pass's end, dropped once the
  checkout is complete, and counted on demand for a partial index an older rq left without
  one. Outside git nothing counts the tree short of walking it, so `of` is omitted (never
  `null`) and `confidence` is 0: the share read is what backs it, and an unknown share
  backs none. Scaling is in whole hundredths (29 of 100 at 1.0 is 0.29, not 0.28).
- **"Still indexing" is a promise a process keeps.** `interrupted: false` told a caller
  rq was still indexing, but the warm a search left behind bowed out to an `rq --warm`
  already holding the lock, and that child stopped at its 20 s budget: in a second hunt,
  10 of 16 searches 1 s into an `rq --warm` rebuild of the 100k corpus left coverage at
  38–85k of 97k with nothing indexing it until the next search. The budget now bounds a
  pass, not the sweep: a warm child keeps sweeping while its passes make progress, until
  the checkout completes, within half the warm lock's TTL (5 min), so its lock never
  reads as a crashed warmer's. Rejected: respawning a successor at the budget, which is
  the same sweep with a process boundary and a race for the lock in the middle; and
  claiming `continuing` only when some process will finish, which a search can't know
  of a child it didn't start. A repo that needs more than 5 minutes still stops part-way,
  as a crashed warm does. Measured on that harness, 8 runs per build alternating, load
  18–26 from other work: once every warm had exited, 1 of 8 base runs had a complete
  index (the rest 31–72k of 97k), against 8 of 8 (all done 49–64 s after the rebuild
  began); exit 2 went from 2 of 8 to 0 of 8.
- **`--status` reads a checkout a live pass holds as `warming`**, with the same `of`. A
  cold pass reads every file for a search's name before it writes any, so for seconds it
  showed `unindexed 0 files` mid-rebuild.
- **`--show` gates on the ranking, not the share read.** Its 0.85 bar asks whether the top
  match is the definition meant among the candidates, which is what `--open` acts on
  without a bar. Gated on the scaled `confidence`, `--show` refused a settled answer
  until ~85% of the tree was read and told a one-candidate list to "narrow the query".
  Now a settled hit shows when its unscaled confidence clears the bar, with the same
  stderr line a listed hit gets; the `confidence` field stays scaled. A provisional
  answer still isn't shown, and says only that.
- **Text says what JSON says.** With nothing continuing the index (`interrupted: true`),
  the stderr line reads "nothing is indexing this checkout" and names the `rq --index`
  that finishes it, rather than "still indexing".
- **Paper cuts.** A `warming` miss carries the same `warming` object a provisional answer
  does (and text its "N of M files read"); `provisional` lists its hits in a result's key
  order rather than sorted, inside the same alphabetical status object a miss is; "1 file
  read". A warm lock past its TTL no longer counts as a live indexer (`cmd_warm` already
  took it over at that age), so a reused pid can't hold a scripted search for its whole
  budget. A pass mark gets the same bound: an explicit `rq --index` may run for as long as the
  repo takes, so a pass renews its mark as it writes (each minute, well inside the
  10-minute TTL), and a mark unrenewed past the TTL is a crashed pass's whose pid may be
  reused — not counted, and cleared by the next pass. A pid that answers EPERM still
  counts as alive: an `rq` run under `sudo` writing the same database is one, and reading
  it dead would clear a live pass's mark and call its index `interrupted`; the TTL and
  the stall bound below cover what a reused one costs.
- **Second-hunt paper cuts.** A pass mark is written under the write lock taken up front:
  read then written in a deferred transaction, a busy writer failed the upgrade at once,
  busy timeout or not, so an `rq --index` during an `rq --warm` rebuild exited 74
  "database is locked" (4 of 12 runs) and a search's own warm died silently (now logged
  at `-v`). That left a second, older cause of the same exit: a cold pass's end rebuilds
  the name index in one transaction, which on the 100k corpus under load outlasted the 3 s
  busy timeout of an `rq --index` writing alongside. A pass nobody waits on — `rq --index`
  and a warm child — now waits out another writer for 30 s; a search keeps 3 s, since
  its in-process warm is joined before the process exits. `rq --index` 1–12 s into an
  `rq --warm` rebuild of the 100k corpus: 66c08a2 failed 1 of 12, the pass-mark fix
  alone 4 of 16 (the rebuild cause, now hit at delays of 5–8 s), both fixes 0 of 14. A miss's `warming` lists its keys in a result's order, as a provisional
  answer's does, so one `-J` stream never mixes two. `of` for a partial index an older rq
  left without one is counted once and kept — a best-effort write that never waits on a
  busy writer, whose pass records its own — rather than recounted by every query that
  shows the checkout (`rq Account -a` from a small repo beside a partial 97k-file one:
  first answer 144–321 ms on every query before; after, 828 ms once — 634 ms of it the
  count, under load — then 7–12 ms), and
  `--status` reports that same `of`. A sparse checkout's files outside its cone
  (skip-worktree and not on disk) are neither enumerated nor counted, so 2 files of a
  10-file tree read "2 of 2", not "2 of 10"; a skip-worktree file still on disk (hiding
  local edits) stays in. `--open` prints the stderr line `--show` does for a settled
  answer from a partial index.

- **Following another checkout's indexer, at a terminal, looks like waiting on one's own.**
  The second hunt's `-a` follow drew no progress line and installed no Ctrl-C handler from
  a complete checkout (both hung off the search's own block), so it sat silent for the
  programmatic 60 s budget: 7.4 s behind a live `rq --warm` of a 30k-file checkout, the
  full 60 s behind a stopped one or a stale mark, then exit 2. Now the progress line names
  the checkout being waited on, Ctrl-C prints the provisional answer, and a terminal waits
  until answered as it does on its own warm. **The stall bound:** a search stops following
  other processes once nobody has committed to the index for 5 s (`PRAGMA data_version`,
  which moves on any other connection's commit) and answers provisionally, naming the
  `rq --index` that finishes the checkout. A 97k-file `rq --warm` rebuild, sampled every
  50 ms, never went 1 s without a commit (longest gap 0.9 s, the closing name index
  rebuild, load 6); a stopped process or a crashed pass's mark never commits again.
  Rejected: counting the followed checkout's files instead, which stands still through a
  cold pass's name index rebuild and a demand scan that finds nothing to write; and
  treating an EPERM pid as dead (above).

- **`rq --index` behind another writer waits once, and says so.** With the 30 s wait, a
  write lock held 45 s failed `rq --index` at 44.6 s and one held 120 s at 64.5 s (0.60.1:
  6.8 s), all of it in `index: setup` on a complete checkout. Not a stale snapshot: the
  first write (the repository upsert) timed out after its 30 s, and the failure path then
  resolved the checkout's identity for output it never printed — a write that waited 30 s
  more. Now the identity is resolved only on success; the setup's upserts share one
  transaction that takes the write lock up front, so a busy writer costs one wait, not
  one per statement; and the pass's waits use rq's own busy handler (the bound per wait,
  20 ms polls) so that past a second an interactive `rq --index` prints once that it is
  waiting for another rq writing the index. Each wait is still bounded on its own, not
  summed over the pass: a long `rq --index` beside a warm interleaves many short waits,
  and a pass-wide total would fail it for making progress. The audit of the index path
  found no other read-then-write in a deferred transaction: the rest take the lock up
  front or write first (`forget_file`, `set_file_git_ts`).

- **Known gaps, left open at 0.60.2.** A sparse checkout's cone widening isn't noticed
  until `rq --index` (older than 0.60.1). `--drop` while an `rq --index` runs can fail
  that pass on a foreign key (older; closed by D64). The representative a duplicate collapse keeps
  depends on file insertion order, which the parallel parse makes vary run to run: two
  `rq --index` builds of the 100k corpus by one binary listed the same 5,116
  `initialize` results with one representative swapped, so the hunt's 5,116 vs 5,117
  across builds is that, not a change in order. `--wait 3` at a pty 1 s into a rebuild
  took 4.8 s in the hunt; not reproduced at load 6–8 (`user` 3.1–3.5 s, `User`
  0.4–0.7 s, base and new alike), so `poll_fits` is left as it is.

- **A live candidate is scaled as an indexed one (after 0.60.2).** A user's
  `--no-wait` queries during a rebuild got provisional lists mixing index hits
  scaled by `read / of` (a wrong one at 0.03) with `source: live` hits at their
  raw 0.9 and 0.47, and no `warming` on the live ones. The live scan runs when no
  pass has finished for the checkout (after `--drop`, or before a first index
  writes coverage) and the index holds no exact or prefix match. Reproduced on the
  100k corpus 0.6 s after `--drop`: `rq User --no-wait` answered exit 0, `live`,
  confidence 0.67, no `warming` — the complete index ties several `User`s at 0.50.
  What backs a live candidate is what this answer has read of the tree: the
  index's files and the scan's. The scan stops at its 250 ms budget having parsed
  57–1,448 of 97,146 files (`User`, `Order`, `Logger`, `usr`, on an empty index),
  so it adds at most 0.015 to the share the index already backs — nothing at
  whole hundredths once the index holds anything. So every hit from a checkout
  rq is indexing, live or not, carries that checkout's `warming` and is scaled by
  its `read / of`: one scale per answer, checkable against the `warming` it
  carries. Before a pass registers the checkout, `read` is 0 and `of` is git's
  tracked count (not kept: the pass records its own). Now: `User` 0.6 s after
  `--drop` answers `live`, `warming: {read: 0, of: 97146}`, confidence 0.00.
  A dir outside git that rq doesn't track is unchanged: nothing is indexing it,
  and the scan — unbounded by an index's share — is the answer.
  Rejected: **`max(index read, files the scan parsed) / of`**, the union's floor,
  which equals the index share at whole hundredths in every sample above and
  needs a second count in the output to stay checkable; and **a
  `confidence_basis: live|index` marker**, which would leave two scales in one
  answer and only label the mismatch — `source` already says which is which.
- **Warm latency: no regression to remove.** The same user's warm benchmark read
  23–91 ms on 0.60.1 and 25–106 ms on 0.60.2, the top end a bare class name with
  ~7.6k candidates. Measured on one complete index of the 100k corpus (948k
  symbols), 0.60.1, 0.60.2 and this change interleaved over 12 rounds after a
  warm-up, `--json -l 5`, load 3–5: `Test` (8,000 candidates recalled) p50 58.2 /
  59.2 / 59.1 ms, p90 60.0 / 60.0 / 61.1; `initialize` 53.1 / 53.4 / 54.1; `User`
  36.5 / 36.2 / 37.1; `Error`, `Logger`, `Mail::Message`, `ConnectionPool` within
  0.5 ms of each other. `--profile` attributes the same time to recall, score
  and sort in both releases (21–25, 21, 8 ms for `Test`), and no warming span
  runs: on a complete checkout the warming checks are a coverage read per root,
  under the profile's 0.1 ms resolution. Rejected: **skipping the warming
  machinery up front on a complete checkout**, which would save nothing
  measurable and add a second path to keep in step. The user's 91 → 106 ms
  didn't reproduce; it is a single number per release from a machine we can't
  sample, and this harness's own single runs of `Test` spanned 57–61 ms.
- **The demand walk reads every spelling ranking calls exact (after 0.61.1).** "Every
  file containing the name" meant the leaf as typed, case aside, while ranking scores a
  name equal once word joiners (`_ - .`) are dropped (D19). So `rq AssertResponse` on a
  cold rails never read the file defining `assert_response`, the walk reported the name
  read, and a prefix match settled: `AssertResponseWithUnexpectedErrorController`, exit
  0, in 2 of 5 cold runs (the rest won the race with the walk-order pass). The
  pre-filter (`may_hold_name`) now skips joiners on both sides; a needle of joiners
  alone is matched as typed. It stays a superset of the old test, so no file that
  matched stops matching. A non-ASCII needle is lowercased char by char as the store
  lowercases names, final sigma folded; an ASCII one compares bytes, which misses only a
  character lowercasing to ASCII (the Kelvin sign). Now 5 of 5 answer `assert_response`.
  Growth, files holding the needle: rails (3.6k files) +1.1% summed over 15 short
  needles (`id`, `to`, `run`… worst `run` +8%), discourse (17k) +0.6%; a needle spelled
  the other way grows by exactly the files it was missing (`AssertResponse` 1 → 80,
  `TopicView` 126 → 180). A demand scan that reads every file and matches none takes the
  same time (discourse 172–251 ms against 171–251 ms, 3 alternating rounds each for two
  needles, load 4–6), and first answers on rails moved within noise (8 queries).
  A constructor call reads its owner's files as well (`query_names`): `Widget.new`
  matches `initialize`, `__init__` or `constructor`, which 19% of rails' and 29% of
  discourse's constructor-defining files hold without the text `new`; until the walk
  order reached one, nothing settled, and a cap left it `warming`. First answers for
  three rails constructor calls, 3 alternating cold runs each, load 6–11: 0.9–2.6 s
  before and after.
- **A cold answer waits on the pass, not on a poll (after 0.61.1).** With F5, a fuzzy
  first answer is the pass's end; what came on top was polling. A poll on a cold
  pass's suspended name index reads every committed name from rows, and one begun
  just before the demand walk or the pass ended ran on past it: discourse
  `Guardian.new` searched for 2.7–6.4 s after the pass completed, where the finished
  index answers in 17–28 ms, so the same query landed at ~2 s or ~5–6.5 s depending
  on when its poll began. Now (a) either event interrupts the poll in flight and the
  loop searches again; (b) before the demand walk ends only an exact match in the
  capitals typed can answer, so a name without capitals doesn't poll until it does;
  (c) the flag a poll settles on is read before its search, not after — a walk
  finishing mid-search could settle a prefix match on files the search hadn't read;
  (d) commit times are read beside the walk, off the pass's tail (discourse
  `git metadata` 492 → 11 ms). Fresh DB per run, alternating, rails at load 13–20,
  medians of 4: `Mapper.new` 3625 → 985 ms, `assertresponse` 285 → 180,
  `connection_pool` 370 → 295, `conpool` 905 → 815, `usr` 885 → 785; discourse at
  load 18–35, `Guardian.new` 5720 → 3280, `TopicQuery::new` 4964 → 3625, `conpool`
  4580 → 3570, the rest within noise; answers identical across exact, fuzzy,
  joiner, constructor and owner-scoped queries.
  What's left is the pass (parse, ~0.6 s rails, ~1.9 s discourse) and the poll's
  own recall on the suspended path, which is the store's to make incremental.

## D53 — Untracked files are in a checkout's index, and a warm keeps them

**Adopted**, 2026-09-30. The candidate list in `run_index` (`src/index/mod.rs`); e2e test
`an_untracked_file_an_explicit_index_read_survives_a_warm_completing_the_checkout`.

*The problem.* The two passes disagreed about untracked files. An explicit `rq --index`
walks the disk (honouring `.gitignore`) and reads them; a warm enumerates `git ls-files
--cached`, which lists only tracked files, and a warm that completes the checkout
reconciles away every held file it didn't see. So a file `rq --index --path a` read was
forgotten when a search's warm later finished the checkout — `rq Untracked1` exited 1
while the file sat on disk — and a complete index lost them the next time an edit sent a
warm over it. Older than D52 (0.60.1 does it too); D52's `of` counted them meanwhile.

*What.* In. A new file not yet `git add`ed is exactly what someone navigating their own
work looks for, and an explicit index already reads them. A warm's candidates are git's
tracked files plus the files the index holds that git doesn't list, when they're still
on disk: re-read like any other (an mtime match skips them), and reconciled away once
deleted. `of` already counts that population (D52 addendum).

*Rejected.* **`git ls-files --others --exclude-standard`** in the warm, so it discovers
untracked files too: on the 97k-file corpus it takes 2.0–2.6 s against 0.04–0.06 s for
`--cached`, a tree walk on every pass. A warm doesn't find an untracked file no pass has
read; an explicit index does. **Out** — the explicit index skipping them in a git repo —
would make a brand-new file unfindable until it's added.

*Known gaps.* Renaming an untracked file drops it until `rq --index` (the warm forgets
the old path and never discovers the new one), and a file ignored after it was indexed
stays until `rq --index` (closed by D62: a completed warm drops it too).

*Reverses if:* git's untracked cache (or fsmonitor) makes `--others` cheap enough to run
per pass.

## D54 — A pass says what it is doing: `warming.phase`

**Adopted**, 2026-10-01. `set_pass_phase`/`pass_phase` in `src/store/marks.rs`, the
two phase writes in `fill_checkout` (`src/index/mod.rs`), `warming_state` and
`finishing_note` in `src/cli/query.rs`; e2e test `a_pass_past_its_reads_says_it_is_finishing`.

*The problem.* A user polling `--no-wait` once a second through a rebuild of a
~109k-file monorepo saw `warming.read` sit at 50,000 for about 10 s, then jump. A
caller deciding from `read`/`of` whether to keep waiting reads that as a hang.

*What happens there.* 50,000 is a pass's file cap. When a pass's reads end it
rebuilds the name index (one transaction), reads commit times (`git log`, then an
update per path), records coverage and recounts the span; a warm child then starts
its next pass, which sets up, enumerates, and stats the files it already holds
before it reads a new one. None of that adds a file, so `read` stands still.
Measured on the 100k corpus (97k Ruby files, 948k symbols; release, 8 cores), a
cold rebuild by `rq --warm` sampled every 50 ms from another connection: `read`
stood at 49,994 for 1.3 s (load 4–8), 1.4 s with 1/s `--no-wait` queries running,
and 1.41 s under eight CPU hogs. `--profile`: name index 0.48–0.56 s, commit times
0.41–0.52 s, the next pass's setup and enumerate 0.09–0.19 s, then its first batch.
The ~10 s the user saw didn't reproduce here. What scales with their repo and not
this corpus: commit times (this corpus has one commit; `git log -n1000
--name-only` takes 0.08–0.44 s on rails, ruby and discourse) and a warm child's
`nice 10` and throttled I/O under foreground load.

*What.* `warming` carries `phase` — `reading`, or `finishing` once a pass's reads
end — and `phase_secs`, whole seconds in it, wherever `warming` appears (results,
a `provisional` answer, a `warming` miss) and on `--status` rows for a checkout
not complete. Both are omitted, never `null`, when no live pass records a phase:
nothing is indexing (`interrupted: true`), or the pass is an older rq's. Several
passes: `reading` wins, since `read` then moves. Text adds ", finishing a pass
(N s)" to its "N of M files read". Storage is `phase:<root>:<pid>` in `meta` —
`<phase>:<unix seconds>` — written at the pass's start (before it enumerates, so a
warm child's next pass reads `reading` from its setup), moved to `finishing` when
the reads end, and deleted with the pass mark; it counts only beside a live mark
or warm lock, and the next pass clears a dead pid's. A separate key, not a suffix
on the pass mark, which an older rq would parse as a crashed pass's and clear. No
schema change; two small writes a pass. Observed in the same rebuild, `--status`
every 0.25 s: `reading 8` (s) to `finishing 0` at 49,994, to `reading 0` within a
second.

*The stall bound, checked.* D52's 5 s bound on following another process's
indexing counts commits, and the steps above commit only at their ends. The
longest stretch without one, in the runs above: 0.74 s (load 4–8) and 1.32 s
(eight hogs), both the closing name index rebuild of 948k symbols; the cap
boundary's own was 0.46–0.55 s. The bound holds here with room. Left unchanged:
exempting a `finishing` pass from it would make it a rule with an exception, and
nothing measured needs one. `finishing` is now itself a commit, so the clock
restarts where the long steps begin.

*Rejected.*
- **Counting `read` more finely.** `read` is the files the index holds; nothing
  in that window adds one, so a finer count stands just as still.
- **A last-progress timestamp.** The name index rebuild is one transaction with
  no commit to stamp, so the timestamp would stall exactly where `read` does.
- **`committing` as the name.** The commits are the cheap part; the window is the
  name index and commit times.

*Reverses if:* a profile (`RQ_PROFILE=1 rq --warm`, or `phase_secs` on a
`finishing` pass) shows a step without a commit past 5 s on a real repo — then the
stall bound needs the phase, and that exception gets weighed on its numbers.

## D55 — A type's own member says so: `singleton`

**Adopted**, 2026-10-03. `Symbol::singleton` in `src/core/symbol.rs`, set by the
Ruby, Python, TypeScript/JavaScript and Rust plugins; `symbols.singleton` (v24);
`kind_label` in `src/cli/render.rs`; the fold key in `collapse_declarations`
(`src/search/mod.rs`). Tests `ruby_class_methods_are_singletons` and the other
plugins' fixture tests, e2e
`a_class_method_says_it_is_one_everywhere_a_result_is_printed`.

*The problem* (#29). `--symbols` showed a method inside `class << self` exactly
like an instance method: same `parent`, a `def register(name)` signature, and
`visibility: private`. A caller deciding what a private method is — reaper, which
treats a private class method as a subclass DSL and a private instance method as
a helper — couldn't tell. `def self.x` was recoverable from `signature`; nothing
else was. trekr's `--symbols` carries `"singleton": true` for the same reason.

*What.* A language-neutral flag on the shared model: the member belongs to the
type itself, not its instances. Only members that could be either carry it, so a
constant never does (a `static readonly`, a Rust associated const and a Ruby
constant are the type's by being constants) and neither does a nested type.
Per language:

- **Ruby**: `def self.x` and `def Const.x`; everything inside `class << self`,
  its access sections, `alias`/`alias_method` and `attr_*` included; a module
  function, after a bare `module_function` (until an access marker ends it, as
  in Ruby), wrapping a def (`module_function def x`) or named after one
  (`module_function :x`). A module function is emitted once, as the module's
  public method: its private instance copy is a mixin detail no one navigates
  to. `class << self` now also starts a fresh, public access section, as Ruby
  does; it used to inherit the class body's.
- **Python**: a method decorated `@classmethod` or `@staticmethod` (any dotted
  spelling, among other decorators).
- **TypeScript/JavaScript**: a `static` method, accessor or field.
- **Rust**: an associated fn without `self`, in an impl or a trait — already
  kind `function` with the type as parent; the flag is what says `Widget::new`
  is called on `Widget`.
- **Go**: no such member; never set.

JSON emits `"singleton": true` and omits it when false, like `declarations` and
`also_in` at their defaults: most rows aren't, Go's never are, and an absent
field is what every existing consumer already sees. Text prints the kind as
`singleton method`. Storage is a column (v24, `INTEGER NOT NULL DEFAULT 0`)
rather than something derived at read time, since only the parse knows; v24
requeues every language but Go the way v21 and v22 did, per version, so a row
reads `false` only until its file is re-read.

A class method and an instance method of one name in one class are two
definitions, so the fold key that merges repeat declarations (a reopened
module, `impl` blocks) now includes the flag: `def self.call` and `def call`
used to fold into one result with `declarations: 2`.

*Not done.*
- **`.` preferring a singleton and `#` an instance in a query.** `.` is every
  language's scope separator (`django.db.models.QuerySet`, `hugolib.HugoSites`,
  `Account.deposit` for a Python instance method), so it can't mean "class
  method" without breaking those, and `rq Widget.clock` already finds both. `#`
  alone could demote a singleton, but a class with both a `self.x` and an `x`
  is rare enough that nothing measured asks for a scoring feature. Queries are
  unchanged.
- **`extend self`.** Its methods are instance methods that a module also
  answers; they stay unmarked, since marking them would hide that they mix in.
- **`define_singleton_method(:x)`.** It isn't extracted at all, and adding it
  widens extraction. (`private_class_method :x`, once listed here, is the
  addendum below.)
- **A Rust associated fn inside a macro body in an impl** (`impl X { cfg_rt! {
  fn new() … } }`): the body re-parses as a standalone fragment, which can't see
  the impl around it, so the fn stays unmarked.

*Recall* (`make recall BASE=main`): 6,879 queries, #1 75.6% → 75.6%, top 10
90.1% → 90.1%, unchanged per language and per repo; regress 54 of 57 both. 14
sources moved down within the top 10 and none lost #1 or the top 10 — what
rows the fold no longer merges, and `class << self` methods no longer private,
would do (not traced one by one).

*Reverses if:* a caller needs the instance copy of a module function as its own
row, or a measured query set shows `#`/`.` intent worth a scoring feature.

### D55 addendum — access calls after the fact, and an alias's own visibility

`access_call` and `alias_visibility` in `src/lang/ruby/mod.rs`. Tests
`retroactive_access_calls_change_methods_already_defined`,
`a_retroactive_call_reaches_only_its_own_side_of_the_class`,
`an_alias_takes_its_originals_visibility_not_the_sections`, the fixture test
`ruby_class_methods_are_singletons`, e2e
`a_class_method_says_it_is_one_everywhere_a_result_is_printed`.

*The problem.* A trekr hunt over 126 rails files with `class << self` or
`private_class_method` found rq wrong on 47 methods, all one shape: a private
class method that read public because it was made private by a call after its
def (`private_class_method :valid_options, …` in the association builders).
rq didn't model `private :x` either, on either side of a class, and gave an
alias the section's visibility.

*What.* Each rule checked against Ruby 3.4:

- **An access call with arguments sets the visibility of what it names**:
  `private`/`protected`/`public` aim at the side of the class the body is on
  (instance methods in the class body, class methods inside `class << self`);
  `private_class_method`/`public_class_method` at the class's own methods from
  the class body. Arguments are symbols, strings, array literals (`[:a, :b]`,
  `%i[a b]`, `%w[a b]`) and splats of them, plus what the call wraps
  (`private_class_method def self.x`, `private attr_reader :y`). It reaches
  methods defined above it, in this body or an earlier opening of the class in
  the same file; the section after it is unchanged.
- **A retroactive call stays on its side.** `private :x` in a class body leaves
  `def self.x` public (Ruby raises; it can't hide it); after `module_function`
  it hides the mixin copy, which rq doesn't emit, so the module's stays public.
  `private_class_method` inside `class << self` addresses the singleton class's
  own singleton and changes nothing here.
- **An alias takes its original's visibility at alias time**, never the
  section's: `alias a b` under `private` is public when `b` is, and private
  under `public` when `b` is private; a later `private :b` doesn't reach `a`.
  An original rq can't see above it (inherited — `alias send_action send`,
  rails' `build_middleware_stack` aliasing an `Engine` method — or in another
  file) is taken as public, as most are.

*Not done.* A reopening in another file: extraction reads one file at a time,
so `private :x` there leaves `x` as its own file defined it. Joining across
files at index time would make one file's rows depend on another's parse.

*Rails re-run* (rails `fadc0c7155`, `--symbols` over the 88 activerecord and
activesupport files with either construct plus the two alias files, against
trekr main `b9759b4`): 2,567 methods, 60 disagreements before, 16 after. 47
were fixed: the 45 `private_class_method` rows and the two aliases. 3 are new,
all `private :x` after a def, which trekr doesn't model. Of the 16, rq follows
Ruby on 6: those 3 (one, inside `singleton_class.class_eval do`, is a class
method both tools call an instance one) and 3 aliases of a private-section
original (`aead_mode?`, `release`, `column_definitions`). The other 10 are
`module_function` methods in `RactorConnectionHandler::Proxy`, where rq emits
the module's public copy and trekr the private mixin one, by design (above).

*Recall* (`make recall BASE=main`): 6,879 queries, #1 75.6% → 75.6%, top 10
90.1% → 90.1%, unchanged per language and per repo; regress 54 of 57 both. 4
sources moved up and 3 down, none lost #1 or the top 10.

*Storage.* Visibility is already a column; this changes what extraction writes,
not the schema. v24 is unreleased and requeues every Ruby file on upgrade, so
no further version bump: the first run re-reads them anyway.

## D56 — `export let` is a constant, like `export const`

**Adopted**, 2026-10-05. `declarations` in `src/lang/typescript/mod.rs`; schema v25
requeues TS/JS. Tests `module_level_consts_are_constants`, the fixture test
`typescript_definitions_rank_and_classify`, `v25_queues_only_typescript_and_javascript`.

*The weakness* (#31). The plugin indexed a module-level `const` and left `let`/`var`
out as mutable state. An exported binding is API whatever its keyword: react exports
its profiler clocks as `export let renderStartTime: number = -0`, beside `export
const`s that were found, and 8 of 12 `no_match`es in a 300-query react sample were
these. `rq renderStartTime` found nothing.

*The rule.* An `export let`/`export var` at module or namespace level is a
`constant`, public, as `export const` is and as a declared (`declare let`) binding
already was (D38). Kind follows what the binding is to a reader, a named value of
the module, not whether it can be reassigned; a function-valued one was already a
`function`. A module's own unexported `let`/`var` stays out: that is the mutable
state the old rule was about, and nothing outside the file reads it by name.

| corpus | symbols before | after | new |
|---|---|---|---|
| express, lodash | 55, 70 | 55, 70 | 0 |
| jest | 7,653 | 7,654 | 1 (a test fixture's `export let counter`) |
| next.js | 78,833 | 78,983 | 150, 140 of them under `tests/` (transform fixtures) |
| react | 36,493 | 36,566 | 73 |
| zod | 6,356 | 6,358 | 2 (bench sinks) |

All 226 new rows are an `export let` or `export var` line in the source (checked by
script against each row's line).
`rq renderStartTime` in react answers `ReactProfilerTimer.js:57` first.

*Rejected:* **a `variable` kind.** It would split one jump target, a module's named
value, by a keyword the searcher doesn't type, and `-k const` would stop finding
them; kind carries no ranking weight between the two.

*Left open:* react's `export let currentResumableState` (`ReactFizzHooks.js:942`),
also named in #31, still answers `no_match`: a Flow construct earlier in that file
parses as an error, which swallows everything after line 860, `export const
HooksDispatcher` included. That is the grammar, not this rule.

## D57 — CommonJS defines by assignment, and a top-level one is indexed

**Adopted**, 2026-10-05. `assignment`, `member_path` and `exported_object` in
`src/lang/typescript/mod.rs`; schema v25 (with D56). Tests
`commonjs_assignments_define_by_member_name`,
`module_exports_object_defines_each_function_key`, the fixture test
`commonjs_assignments_rank_above_test_doubles`.

*The weakness* (#30). CommonJS defines most of its API by assigning a function to a
member, and the plugin indexed none of it. express's `lib/` holds about 77 such
definitions and `rq --symbols lib/response.js` listed one: `rq json` and `rq
compileETag` answered `no_match`, `rq listen` an example app's `list`, `rq send`
the fuzzy `sendfile`.

*The rules.* An expression statement of the module itself (a direct child of the
program) that assigns a function literal (or a call wrapping one, as D37 reads a
binding) or a class expression to a member of a plain name chain is a definition
named by the member:
- `exports.x =` and `module.exports.x =` → `function x`, no parent, as an ESM
  export would be.
- `X.prototype.y =` → `method y`, parent `X`: the prototype is how a constructor
  declares instance methods, so `rq View#render` scopes as it does for a class.
- `obj.y =` → `method y`, parent `obj` (`a.b.y =` → parent `a.b`).
- `… = class …` → a `class` of that name and parent, its body's members under it.
- `module.exports = { a() {}, b: function () {} }` → each function-valued key a
  `function`, no parent; other entries are walked as any object literal (an
  accessor or a nested object's methods, which were already methods).

They read public: assigned to an object others reach, they are its API. A value
that is no function or class (`exports.Foo = Foo`, `obj.n = 1`, `module.exports =
class …`) defines nothing new by the member name, and the statement is walked as
before, so a class expression's methods and an object's accessors are still found.
A computed member (`a[k]`), a `this` or call target, and a bare `x = …` define
nothing.

*Top level only.* An assignment in a function body runs per call and patches an
object rather than defining it (a test's `res.inner = () => …`); bodies were never
walked and still aren't. A statement inside a top-level `if` or block is left out
too: the rule is "the module's own statements", and a conditional definition
(`if (typeof window !== 'undefined') window.x = …`) is usually environment glue.

| corpus | symbols before (D56) | after | new | relabelled |
|---|---|---|---|---|
| express | 55 | 132 | 77 | 0 |
| jest | 7,654 | 7,742 | 88 | 22 |
| lodash | 70 | 70 | 0 | 0 |
| next.js | 78,983 | 79,226 | 243 | 124 |
| react | 36,566 | 36,626 | 60 | 23 |
| zod | 6,358 | 6,359 | 1 | 0 |

No row was lost: each of the 169 relabelled rows is re-emitted at the same line
and name, a `module.exports = { … }` method now a `function`, or a class member
assigned as `X.Y = class` now under `X.Y`. Of the 469 new rows, 229 sit under a
test, e2e or example directory. A hand-check of 31 against the source found every
one a definition as written; the noise is in kind, not shape: test setup patching
a builtin (`Date.now = () => 0` in jest's `e2e/`, `globalThis.fetch = …` in
next.js `evals/`), which ranks second for `rq now` and `rq fetch`, below the real
definitions. express: `rq json` → `lib/response.js:236` (parent `res`), `rq
View#render` → `lib/view.js:133`, `rq compileETag`, `rq redirect`, `rq send` and
`rq listen` → their `lib/` definitions first.

*Rejected:*
- **A list of globals to skip** (`window`, `global`, `globalThis`, `self`). A
  per-environment list to maintain, for rows that already rank below real
  definitions; `window.app = …` is also how a browser script defines its API.
- **`singleton` on `obj.y`.** D55's flag says "the type's own, not its
  instances'"; syntax can't tell a constructor (`View.compile`) from a plain
  object (`res.json`, express's prototype for every response), and printing
  `singleton method · res` would claim the wrong thing for the common case.
- **Kind `function` for `obj.y`.** A member called through its object is what
  `method` means everywhere else, and `-k method` should find `res.json`.

*Chains, sequences, prototype objects, and what isn't a definition* (2026-10-07, before
release, schema still v25). Each target of a chain (`req.get = req.header = function`,
`exports.a = exports.b = fn`) and each assignment of a sequence (`exports.x = f,
exports.y = g`, parenthesized or not) is read as above; `X.prototype = { m() {}, n:
function () {} }` makes each function-valued key a method of `X`. Left out: an anonymous
`exports.default = …` (no name to find it by; a named function or class goes by its own,
as `export default function f` does), and an assignment to a host global (`global.`,
`globalThis.`, `window.`, `console.`, `process.`), which patches the environment, mostly in
test setup. A `prototype` segment deeper in a chain is dropped from the parent:
`X.prototype.a.y` is `y` of `X.a`.

| corpus | added | removed (`default` / host global) |
|---|---|---|
| express | 6 (`res.type`, `res.set`, `req.get` …) | 0 |
| jest | 3 | 4 (2 / 2) |
| react | 7 (`ReactDOMRoot#render`, `#unmount` …) | 25 (0 / 25) |
| next.js | 7 | 17 (2 / 15) |

lodash and zod are unchanged.

*Literal values only* (same day). The ESM rule that reads `memo(() => …)` as a function
reached the CommonJS path, so `exports.methods = METHODS.map((m) => …)` (express
`lib/utils.js`) was a function, and so were jest's `__mocks__` patches (`fs.readFileSync =
jest.fn(…)`, `os.cpus = jest.fn(…)`). An assignment, or a key of `module.exports = { … }`
or `X.prototype = { … }`, now defines only when its value is a function or class
literal. Among the recall corpora's top-level assignments that drops 3 jest mocks and one
next.js example (`exports.nextjsFunc = https.onRequest(…)`, a Firebase handler: the one
wrapper that is an API, accepted). `self.` (a worker's global) joins the host globals.

*Exports of a local* (2026-10-08, schema v26). D57 left a CommonJS module's own
declarations private: `function View() {}` … `module.exports = View` names it by a statement
the walk didn't connect to it, the mislabel the plugin's module docs accepted and D61's
file-scoped privacy couldn't afford. The pass that reads D60's export lists now reads the
module's own CommonJS exports the same way: the identifier assigned to `exports.x`,
`module.exports.x` or `module.exports` (anywhere in a chain or a sequence, so `exports =
module.exports = create` counts), and each shorthand or identifier-valued key of
`module.exports = { a, b: c }`, make that top-level declaration public. Visibility only;
no row is added or removed, and an export made in a function body or an `if` doesn't
count. A rename (`exports.a = b`) makes `b` public; nothing is defined as `a`.

| corpus (~/code/lib/js) | JS/TS rows | private → public | added / removed |
|---|---|---|---|
| express | 137 | 9 (`createApplication`, `View` …) | 0 / 0 |
| jest | 7,738 | 88 | 0 / 0 |
| lodash | 70 | 9 | 0 / 0 |
| next.js | 55,271 | 758 (666 under a test, example or fixture tree) | 0 / 0 |
| react | 32,332 | 363 | 0 / 0 |
| zod | 6,359 | 0 | 0 / 0 |

Most of next.js's are `const nextConfig = { … }; module.exports = nextConfig`, one per
test app. Against v0.60.6, anchored #1 / top 10:

| set | v0.60.6 | exports of a local |
|---|---|---|
| calls (446) | 349 / 441 | 349 / 441 |
| imports (908) | 807 / 905 | 807 / 905 |
| packages (231) | 147 / 228 | 146 / 228 |

0 up, 3 down, none out of the top 10. Each loses to a correct label: react `resolve`
asked from `fixtures/flight-esm/loader/` (#1 → #2) now ties on everything but extent with
`scripts/sizebot/pull-request-comment.js`'s `resolve`, exported by `module.exports =
resolve`, which no longer takes the private penalty; the same name moves jest's `resolve`
from `jest-config/src/normalize.ts` #2 → #3, and react `transformSource`, asked from the
same fixture, #2 → #3.
Unanchored: 1 of 6,879 top 10s changes (discourse `tesbr` → `test_br` #1 → #2, behind a
CommonJS-exported `patchTestemBrowserWatchdog`), none leaves the top 10; regress 54 of 57
both. Accepted as D60's export-list fix accepted `SyntheticEvent`: a label that is
right costs a near-tie the wrong one happened to win.

## D58 — A wrapper function's body as the top level: measured, not adopted

**Rejected**, 2026-10-05. The second half of #30: lodash's `lodash.js` puts every
definition inside `;(function () { … }.call(this))` and yields no symbols, so `rq
debounce` answers `no_match`.

*What was tried.* A top-level statement that calls a function literal at once (an
IIFE in any spelling: `(function(){…})()`, `(function(){…}())`, `.call(this)`, `!`,
an arrow), and a function literal handed to it (UMD's factory), had its body walked
as the module's own statements: declarations, CommonJS assignments (D57) and
`const`s. A call of anything else (`describe(…, function () {…})`) wrapped nothing.
A minified body (lines averaging over 200 bytes; formatted code averages 25–45,
lodash's `dist/*.min.js` and underscore's 447–2,741) was skipped, which cut 188 rows
of `function a`, `function c` from lodash's builds. A total-size cap, as #30
suggested, would not have: `lodash.js` (540 KB) is larger than every minified file
in the six corpora.

*Why not.* It misses its own acceptance and moves other answers the wrong way.
- **`lodash.js:10403` is two levels down.** `debounce` sits in `var runInContext =
  (function runInContext(context) { … })`, a factory bound inside the IIFE and
  called later, not a wrapper. The IIFE's own body holds 53 private helpers
  (`arrayPush`, `baseIsNaN`). Reaching `debounce` needs a rule that walks a
  function bound to a name, which is every function in every file.
- **Copies answer first.** With `lodash.js` still unreachable, `rq debounce` and
  `rq isObject` answered vendored underscore (`vendor/underscore/underscore.js`),
  and `rq arrayPush` the `dist/` build before the source.
- **Generated scripts flood common names.** react's
  `scripts/bench/benchmarks/pe-*/benchmark.js` are IIFE scripts of generated
  components: `rq render` went from a real class to three benchmark classes
  (`ReactImage0`, `AbstractLink1`, `AbstractButton3`).

| corpus | new rows | where |
|---|---|---|
| lodash | 393 | 53 `lodash.js`; 168 `dist/`, 128 `vendor/`, 37 `test/`, 7 `perf/` |
| next.js | 950 | 905 under `tests/` (885 turbopack snapshot bundles); 45 scripts and runtimes |
| react | 831 | 744 benchmarks, 57 UMD `npm/` builds, 12 `fixtures/`, 18 scripts |
| jest | 1 | a test |

Of 2,175 rows, 116 sit outside test, benchmark, vendored and build directories,
`lodash.js`'s 53 among them.

*Reverses if:* the bench and build copies are dealt with on their own terms (a path
penalty for `bench/`, `dist/`, `vendor/`, measured like D29), and a corpus whose
wrapped source is the one people navigate to turns up (a UMD library maintained
as one file, with no factory inside). The patch is a function or two in
`src/lang/typescript/mod.rs`: `wrapped`, `is_wrapper_body`, `is_minified`, and
`is_top_level` accepting a wrapper body.

## D59 — `--anchor` prefers definitions the anchor's language can reach

**Adopted**, 2026-10-05. Anchored recall (D18) plus a new set of JS/TS import sites;
full recall against v0.60.4. Issue #32.

*The weakness.* The anchor's language counted for nothing. In next.js (TS beside
turbopack's Rust), `rq range --anchor examples/with-vercel-blob/app/page.tsx:1` gave
seven Rust definitions before any TypeScript one, though a `.tsx` file can only refer to
JS or TS.

*The rule.* A third anchor boost, `reachable`, 400 for a candidate whose language the
anchor file's can refer to. Each `LanguagePlugin` names its `family`, by default its own
tag; TypeScript and JavaScript share one (`.ts`/`.tsx`/`.d.ts`/`.mts`/`.cts` and
`.js`/`.jsx`/`.mjs`/`.cjs`, Flow included, since it parses as JS). The anchor's family
comes from its file's extension, so search reads a list of language tags and holds no
language knowledge. Any checkout. An anchor file no plugin reads gets no boost, and
without `--anchor` nothing changes.

*The set.* `script/recall/anchored_imports.tsv`: 908 named imports in four pinned JS/TS
repos (`import { a } from './x'`), the truth being the top-level definition in the file
the relative specifier resolves to, for names defined at least twice (RECALL.md). Ranked
by location, from the import site.

| anchored #1 / top 10 | v0.60.4 | `reachable` 400 |
|---|---|---|
| next.js (300) | 190 (63.3%) / 257 | 206 (68.7%) / 267 |
| react (300) | 261 (87.0%) / 297 | 269 (89.7%) / 297 |
| jest (222) | 187 (84.2%) / 218 | 187 / 218 |
| zod (86) | 72 (83.7%) / 86 | 72 / 86 |
| rails + discourse (446) | 351 / 439 | 351 / 439 |

90 rows moved up, none down, none lost #1 or the top 10. jest and zod hold only JS and TS,
so there is nothing to reorder; react holds Rust beside its JS. One discourse call
site rose (#108 → #64) past discourse's JS. Re-run on main after D56–D58 (`a11fad4`), the
baseline is unchanged and next.js reaches 205 (68.3%), one row fewer. Unanchored recall is untouched: 0 of 6,879
top 10s changed (75.6% / 90.1% / 96.5%), regress 54 of 57 both.

*Weight.*

| `reachable` | 100 | 200 | 300 | 400 | 600 | 1000 |
|---|---|---|---|---|---|---|
| next.js #1 / top 10 | 201 / 263 | 201 / 264 | 201 / 267 | 206 / 267 | 206 / 267 | 206 / 267 |
| react #1 | 269 | 269 | 269 | 269 | 269 | 269 |

No weight lost a row; the gain stops at 400. That is the secondary-path penalty
(`test_path`, `example_path`), so an unreachable library definition can no longer outrank
a reachable one in a test or example tree on that penalty alone. It sits above the
exact-to-prefix gap (300), which is deliberate: a TS prefix match is a better answer from
a TS file than a Rust exact one it cannot call.

*What it doesn't fix.* The `range` case from the issue goes from outside the top 10 to
#4, not the top 3. Every result above it is now TS too (`IssueSource.range`, a field;
`RANGES`, a prefix), and the true definition is held back by D29's `example_path` (−400)
though the anchor sits in the same example app: D31 waives the penalty in the anchor's own
file only. D60 widens that waiver, and `range` is #1. Most of next.js's remaining misses are JS against JS (turbopack's test
fixtures define `A`, `value`, `dep` hundreds of times), which only resolving the import
would settle.

*Rejected: a filter.* Navigation, not search: FFI, napi and wasm bindings do reach across
languages (next.js calls turbopack's Rust through napi), so the other definitions stay
listed, below.

*Only where it separates.* Added to every candidate, as in a repo of one language, the
boost changes no order but dilutes confidence, which reads the leader's margin against its
score (zod's `parse` went 0.54 to 0.53). So it applies only to a candidate set holding a
definition out of the anchor's reach; elsewhere `--anchor` scores as without it.
An untracked directory's live scan is ranked apart from the index's results and merged
after, so the merge settles reach over both: when either set held an unreachable
definition, the other set's reachable ones take the boost too. Decided per set, a TS
definition in another indexed repo outranked the one beside the anchor. "Held" means
its candidates, on both paths: each set's ranking reports whether reach split them, and
the merge only applies the union's answer. It once re-derived that from the merged hits,
which a truncation or a set with no hits left could answer differently.

*Reverses if:* a language family turns out to need more than one tag (a plugin that reaches
two families), or anchored use from binding code shows the cross-language definition
wanted and held back.

## D60 — The anchor's own test or example tree isn't secondary to it

**Adopted**, 2026-10-06. Anchored recall (D18, D59's import sites) and the recall harness,
against D59. Issue #32.

*The weakness.* After D59, `rq range --anchor examples/with-vercel-blob/app/page.tsx:1`
ranked `examples/with-vercel-blob/utils/range.ts:1` #4: it took `example_path` (−400)
though the question came from the same example app. D31 waives the secondary penalty in
the anchor's own file only, and next.js's test apps and turbopack fixtures import their
neighbours the same way.

*The rule.* The anchor's tree is its path up to and including the innermost directory
that makes it a test or example path (`examples/with-vercel-blob/app/page.tsx` →
`examples/`; `pkg/tests/e2e/fixtures/a/b.js` → `pkg/tests/e2e/fixtures/`). A candidate
in the anchor's checkout under that tree takes no secondary penalty, as D31's own file
already doesn't. An anchor that is a test by its filename only (`foo.test.ts`) has no
tree, and D31 alone applies. One rule for tests and examples: the same directory names
that charge the penalty decide where it's lifted.

| anchored #1 / top 10 | D59 | D60 |
|---|---|---|
| next.js (300) | 205 (68.3%) / 267 | 269 (89.7%) / 300 |
| react (300) | 269 (89.7%) / 297 | 272 (90.7%) / 300 |
| jest (222) | 187 (84.2%) / 218 | 194 (87.4%) / 219 |
| zod (86) | 72 / 86 | 72 / 86 |
| discourse (256) | 215 / 250 | 215 / 252 |
| rails (190) | 136 / 189 | 134 / 189 |
| all (1,354) | 1,084 (80.1%) / 1,307 | 1,156 (85.4%) / 1,346 |

86 up, 12 down; no row left the top 10. `range` is #1. Measured on main with D56–D59
(`94d5518` against this change). Unanchored recall is untouched: 0
of 6,879 top 10s changed, regress 54 of 57 both.

*The two losses* are rails `sharded?`, asked from `activerecord/test/cases/shard_keys_test.rb`
(lines 77 and 78) about `ActiveRecord::ConnectionHandling#sharded?`. A test fake,
`DatabaseConfigurationsTest::CustomHashConfig#sharded?` in a sibling test file, now
outranks it (1671 against 1611, the gap being `proximity`). This is D31's known limit,
a fake that shares the library's name, widened from the anchor's file to its test tree.
Accepted: across the six repos it costs 2 #1s for 74 gained.

*Rejected: examples only.* Waiving under example directories alone lost nothing (11 up,
next.js 213 / 272) and still put `range` at #1, but it treats a test tree and an example
app differently where D29 and D31 treat them alike, and gives up most of the gain (measured before D56–D58: 11 up against 85).

*Reverses if:* anchored use from tests shows library calls losing to sibling fakes more
often than sibling helpers winning (then fall back to example directories only), or a
repo keeps unrelated suites under one shallow `test/` tree where the waiver is too wide.

*Narrowed* (2026-10-07, before release). That second condition held: next.js keeps ~400
unrelated apps under `examples/` and thousands under `test/`, so every app's definitions
lost their penalty from inside any one of them. `rq Main --anchor
examples/with-mongodb/pages/_document.tsx:1` (`import { Main } from "next/document"`)
ranked another example's `Main` component first. The relative-import set couldn't see
it: its truths sit beside the anchor. A third set does, `anchored_packages.tsv` (231
imports of the repo's own packages from its test and example trees, the truth being
library code; RECALL.md).

The tree is now the innermost test or example directory *and one level below it*
(`examples/with-mongodb/`, `test/e2e/`, `activerecord/test/cases/`), and a private
definition in another file isn't waived: the anchor can't call it.

| anchored #1 (vs main 19b96da) | calls (446) | imports (908) | packages (231) | package losses vs 0.60.5 |
|---|---|---|---|---|
| v0.60.5 | 351 | 710 | 135 | — |
| main: innermost dir | 349 | 807 | 145 | 8 |
| no wider than the anchor's grandparent | 349 | 802 | 147 | 6 |
| grandparent, at least one level below the dir | 349 | 802 | 147 | 6 |
| the dir + one level | 349 | 810 | 147 | 6 |
| **the dir + one level, private elsewhere not waived** | **349** | **807** | **148** | **5** |
| grandparent, private elsewhere not waived | 349 | 799 | 148 | 5 |
| no D60 at all | 351 | 733 | 152 | 1 |

Top 10 is 441 / 905 / 228 for main and the first three rules, 441 / 903 / 228 for both
private-rule rows, and 439 / 868 / 228 without D60. The adopted row moves 17 up and 4 down
against main, and loses no row's #1 or top 10 on the package set. The private rule costs 3
relative imports that "dir + one level" alone kept at #1: two `Main`s in
`examples/with-styled-components/` declared `const` and exported by a later `export { … }`
list, and a CommonJS `const … , keep = …`, which the plugin reads as private (the
visibility mislabel its module docs accept). The two `Main`s fall out of the top 10
(#3 and #2 on main, #45 and #42 now): the cost of that mislabel, accepted for
`detectContentType` and three react `useState` rows gained. `range` stays #1.

*Export lists* (same day). The mislabel was an extraction bug, so it was fixed rather than
accepted: a module's own `export { a, b as c }` (no `from`) and `export default a` now make
those top-level declarations public, as `export` where they stand would. Visibility only;
no row is added or removed. Relabelled private → public: zod 82, jest 86, react 408,
next.js 1,859; express and lodash none.

| anchored #1 / top 10 | before | after |
|---|---|---|
| calls (446) | 349 / 441 | 349 / 441 |
| imports (908) | 807 / 903 | 806 / 905 |
| packages (231) | 148 / 228 | 148 / 228 |

Both styled-components `Main`s return to #1 (from #45 and #42). Three react rows lose #1
to a correct label: `SyntheticEvent` asked from react-dom's event plugins, whose truth is
react-dom's `export const SyntheticEvent`, now ties within 10 of react-native's legacy
`function SyntheticEvent` (`export default SyntheticEvent`), which no longer takes the
private penalty and wins on extent. Unanchored: 5 of 6,879 top 10s change and one source
leaves the top 10 (rails `cnct` → `Concat`, #10 → #11), pushed by actioncable's JS
`Connection` classes, exported by `export default`. Dropping D60
is the only zero-loss rule and gives back 74 import #1s.

The five package rows still below 0.60.5 are inherent to waiving the anchor's tree:
- `Main` from `examples/with-chakra-ui/src/pages/_document.tsx`: the app's own
  `src/components/Main.tsx` (a different, same-named component) wins.
- `Main` from `test/e2e/next-script/index.test.ts`: the innermost test directory is
  `test/`, so the tree is `test/e2e/`, every e2e app, and another one's `Main` wins.
- `equals` ×2 from jest's `packages/expect/src/__tests__/`: a sibling test file's
  `Volume#equals`, the sibling-fake limit `sharded?` already shows.
- `Inter` from a next-custom-transforms fixture: D56's same-file `export var inter`, not
  this decision.

*Private beside the anchor* (same day). "A private definition in another file isn't waived"
assumed privacy is file-scoped. It is in ESM and Rust, but a Go unexported name is
package-wide, and a package is a directory: `rq parseArgs --anchor
examples/cli/main.go:4` ranked another package's `parseArgs` over the one in
`examples/cli/args.go` beside it, the only one the anchor can call. Ruby's private
methods (callable by an includer) and Python's `_x` (a convention) aren't file-scoped
either. The core can't know which a language means without a plugin saying so, so the
rule now waives a private definition in the anchor's own directory too, and keeps the
penalty only for one farther off, where no language's privacy reaches.

| anchored #1 / top 10 | v0.60.5 | main (af77594) | private beside the anchor |
|---|---|---|---|
| calls (446) | 351 / 439 | 349 / 441 | 349 / 441 |
| imports (908) | 710 / 858 | 806 / 905 | 807 / 905 |
| packages (231) | 135 / 226 | 148 / 228 | 147 / 228 |

Against main: 1 up, 4 down, no row leaves the top 10. The one lost #1 is next.js
`detectContentType` from `test/unit/image-optimizer/fetch-external-image.test.ts`, whose
sibling `detect-content-type.test.ts` wraps the library function in a module-private
`const detectContentType`: in ESM the anchor can't call it, but by directory it is a
sibling, the fake-beside-the-test limit of `sharded?` and `equals`. Unanchored recall is
unchanged against main (0 of 6,879 top 10s). A plugin-declared privacy scope (file or
directory) would keep that row; D61 measured one, and it trades a row for it.

## D61 — A plugin-declared private scope: rejected, then adopted

**Rejected**, then **adopted** (see *Reversed*), 2026-10-08. Anchored recall (all three
sets) and the recall harness, against v0.60.6.

*The question.* D60's waiver lets a private definition in the anchor's test or example
tree count as callable when it sits in the anchor's directory, the widest place any
language's privacy reaches (a Go package). That is wrong for languages whose privacy
stops at the file: next.js `detectContentType` lost #1 to a module-private ESM `const` in
a sibling test file. Would each plugin declaring its scope settle it?

*What was tried.* A neutral `core::PrivateScope { File, Directory }`, a defaulted
`LanguagePlugin::private_scope()` (Directory, the current rule), overridden to `File` for
TypeScript, JavaScript and Rust, and consumed only by `Anchor::in_tree`: a private
candidate is callable from beside the anchor only when its language's scope is the
directory. Ruby (private is per class, across any file reopening it), Python (`_x` is a
convention) and Go keep the default. The core stays language-blind; the hook is
`family`'s shape, a dozen lines.

| anchored #1 / top 10 | v0.60.6 | plugin scope |
|---|---|---|
| calls (446) | 349 / 441 | 349 / 441 |
| imports (908) | 807 / 905 | 806 / 905 |
| packages (231) | 147 / 228 | 148 / 228 |

3 up, 1 down; no row leaves the top 10. Unanchored: 0 of 6,879 top 10s change. The
Go repro (`rq parseArgs --anchor examples/cli/main.go:4`) keeps `examples/cli/args.go`
#1, Go being on the default.

- **Gained:** `detectContentType` back to #1 (#2 → #1), and two react `useState` rows from
  compiler fixtures #4 → #3.
- **Lost:** next.js `keep` (#1 → #3), from a turbopack fixture's `index.js`. Its truth,
  `lib.js`, declares `const dead = require(…), keep = 'kept'` and exports it with
  `exports.keep = keep`, which the plugin can't connect to the declaration and reads as
  private (the CommonJS mislabel the plugin's module docs accept). A file scope turns that
  mislabel from a −15 nudge into a lost waiver.

*Why not.* Net #1s are even (one gained, one lost), and the loss is the hook trusting a
label the JS plugin knows is wrong for CommonJS. Rust's `File` is unmeasured: no anchored
set holds Rust, and Rust's true scope is the module and its descendants, which `File`
only approximates.

*Reverses if:* the JavaScript plugin reads `exports.x = x` / `module.exports = { x }` as
making `x` public (as the export-list fix did for ESM in D60), at which point this
measured set has no loss left; or an anchored Rust set shows sibling private items
outranking the library. The patch is `core::PrivateScope`, the trait default plus three
overrides, `lang::private_scope(language)`, and `in_tree` taking the candidate row.

*Reversed* (2026-10-08, the same day). The first condition held: D57's *exports of a
local* addendum reads `exports.keep = keep` as making `keep` public, so the hook no longer
trusts a wrong label. The patch above is adopted unchanged, re-measured on top of that fix
(and D62):

| anchored #1 / top 10 | exports of a local | + plugin scope |
|---|---|---|
| calls (446) | 349 / 441 | 349 / 441 |
| imports (908) | 807 / 905 | 807 / 905 |
| packages (231) | 146 / 228 | 147 / 228 |

3 up, 0 down: `detectContentType` #2 → #1 and the two react `useState` rows #4 → #3, as
before; `keep` stays #1. Unanchored: 0 of 6,879 top 10s change, regress 54 of 57 both. The
Go repro keeps `examples/cli/args.go` #1. Rust's `File` stays unmeasured, an
approximation of "the module and its descendants" that only matters inside a test or
example tree; the second condition still reverses that part.

*Rust back on the directory* (2026-10-08, before release). `File` was wrong where it
matters most for Rust: a private item is visible to its module's descendants, and the
children of a `mod.rs`, `main.rs` or `lib.rs` sit in its directory. In an
`examples/app/` crate whose `util.rs` calls `super::render_frame()`, the private
`render_frame` in `main.rs` lost its waiver and a library `pub fn render_frame` took #1
at confidence 1.00. Rust takes the default (`Directory`), the pre-D61 rule, until an
anchored Rust set measures a finer one. No recall set holds anchored Rust, so the
measured numbers above are unchanged.

## D62 — The index's walk decides what every pass reads

**Adopted**, 2026-10-08. `walk`, `walk_reaches`, `git_listed` and the candidate list in
`run_index` (`src/index/mod.rs`); `a_warm_and_an_index_hold_the_same_files` and the
hostile-tree rows in `tests/hostile_trees.rs`.

*The problem.* The two passes enumerate differently: `rq --index` walks the disk with the
`ignore` crate, a warm lists `git ls-files --cached`. Git lists a tracked file whatever
an ignore rule says, and knows nothing of rq's `.ignore`, so a warm read files an index
skipped, and each pass reconciled the other's away. In next.js a cold warm held 26,627
files and 90,010 symbols against 25,906 and 79,210 for `rq --index`; 706 of the 721
extra files are `packages/next/src/compiled/**`, vendored and minified bundles. A `.ignore`d tracked file flipped in
and out with whichever pass ran last.

*Every divergence found* (each a hostile-tree row unless noted):
- **Ignore rules on tracked files** — `.gitignore`, `.ignore` (file or directory),
  `.git/info/exclude`, the global excludes file, a `.ignore` above the root. Warm in,
  index out.
- **Branch files** — a warm admitted the branch's changed files directly, past any
  enumeration, so an edited ignored file was read even where nothing else was.
- **The dirty-file check** — once a warm stops reading an ignored file, editing it read
  as an unindexed edit forever: every search exited 2, "still indexing". The row
  "tracked, then .gitignore'd and edited" fails exactly this way without the fix.
- **The live scan** a warming search folds into the index, and the span (`of`), both
  from git's list: the scan wrote ignored files, and `of` counted files no pass reads,
  so `read` could never reach it.
- **Submodules** — the walk descends into one; `ls-files` without `--recurse-submodules`
  lists only the gitlink, so a cold warm never read a submodule's files.
- **The search-time refresh** of a top hit (`refresh_file`, also `--symbols` on a
  complete index) re-read a changed file the walk no longer reaches, writing an
  ignored file's edits back into the index. It now asks the walk first, after the
  mtime check so an unchanged hit costs nothing more.
- **An unreadable directory** — the walk notes it and keeps what lies under it; the
  warm read past it by path. It now notes it the same way.
- Already one rule, left as is: hidden paths (`is_source`), symlinks, FIFOs and devices
  (`on_disk`), a sparse checkout's absent files, non-UTF-8 names, the size cap, binary
  and generated files (all in the read every pass shares).

*The rule.* Ignore rules win: a file is in a checkout's index only if the index's walk
reaches it. A warm still lists with git (O(index read)), now with
`--recurse-submodules`, then keeps what `walk_reaches` reaches of git's list, the
untracked files the checkout holds (D53) and the branch's files. That walk is the same
`WalkBuilder` the index walks with, descending only into directories holding a named
file and reporting the directories it couldn't read, so the two agree by construction
rather than by a second matcher kept in step. Rejected: `git ls-files -i
--exclude-standard`, which is cheap but knows neither `.ignore` nor the `ignore`
crate's precedence, so it agrees with the walk only usually; and in, tracked files
counting whatever the ignore rules say, which in next.js adds 706 compiled files nobody
navigates to and leaves `.ignore` meaning nothing to a warm.

| files / symbols | `--index` | cold warm (before) | cold warm (after) | warm then `--index` |
|---|---|---|---|---|
| next.js | 25,906 / 79,210 | 26,627 / 90,010 | 25,906 / 79,210 | 25,906 / 79,210 |
| react | 4,579 / 36,608 | 4,579 / 36,608 | 4,579 / 36,608 | 4,579 / 36,608 |
| rails | 3,534 / 56,553 | 3,534 / 56,553 | 3,534 / 56,553 | 3,534 / 56,553 |
| discourse | 14,399 / 79,140 | 14,399 / 79,140 | 14,399 / 79,140 | 14,399 / 79,140 |

*The cost* is the walk before a warm pass reads anything: `index: enumerate` on a cold
warm, release, 4 jobs, load 8–10, interleaved — next.js 27–48 ms before against
204–286 ms after (4 runs each), discourse 18–31 ms against 59–63 ms (3 each). A pass
on a complete checkout runs only once something moved, and a search on a complete one
runs no walk unless a dirty file reads as unindexed. Recall indexes with `--index` and is
unchanged: 0 of 6,879 top 10s changed, #1 5,160 both, regress 54 of 57 both.

*Migration.* A store a warm filled keeps the ignored files it read until the next
completed sweep (a commit, checkout or pull starts one) or `rq --index`. D53's gap — a
file ignored after it was indexed stays until `rq --index` — closes the same way.

*Names the filesystem folds* (closed before release). Git and the disk can spell one
file two ways where the filesystem folds case or Unicode normalization: a directory
renamed `Src` → `src` outside git (under `core.ignorecase` git sees no change), or an
NFD name on disk that git, with `core.precomposeunicode` (macOS's default), lists as NFC.
Matching git's names to the walk's byte for byte, a warm read neither, and a directory
rename lost its whole subtree; a tree whose only source was such a file stayed
"warming 0 of 0" forever. `walk_reaches` now matches a key the walk didn't spell by the
file it names: an `lstat` gives its device and inode, a second walk descends only into
the directories above such files (by inode, so the directory prefilter folds too) and
keeps the regular file that is the same one, under the walk's spelling, which every pass
holds and an explicit index already did. The filesystem's own rule decides what is one
name, so there is no case-folding or normalization table to keep in step with APFS, and
nothing changes where the filesystem is exact. Only keys the walk missed pay: an `lstat`
each (in next.js, the ignored tracked files), and the second walk only when one of them
is on disk. A dirty file git reports by its spelling is checked against the index under
the walk's (`has_unindexed_edits`), or its edit would read as unindexed forever. Rows
"NFD-named dir", "case-renamed dir" and "case-renamed dir, edited" (the last two where
the scratch filesystem folds case).

*Reverses if:* the walk's cost before a pass shows in a monorepo's first answer (the
97k-file corpus wasn't measured here), in which case a cheaper exact test — the ignore
files git tracks, matched without a walk — is the thing to build, not giving up the rule.

## D63 — `--anchor` follows the anchor file's import of the name

**Adopted**, 2026-10-08. Anchored recall (all three sets) and the recall harness,
against main (`a55bf1f`).

*The weakness.* D59–D61 rank by where the anchor is, never by what it says. A file that
writes `import { Widget } from '@acme/ui'` has named the definition it means, and rq
still weighed it against every other `Widget` by path and proximity. Most of the
remaining JS/TS misses were exactly that: turbopack fixtures defining `A`, `value` and
`dep` hundreds of times, and an example app's own `Main` beside the library's.

*The rule.* A fifth anchor feature, `imported` (450): the anchor file imports the query's
name, and a top-level definition of that name sits in a file the import resolves to, in
the anchor's checkout. A boost, never a filter: a wrong resolution costs a reordering.

The seam is `LanguagePlugin::resolve_import(root, file, line, name) -> Vec<ImportTarget>`,
defaulted empty; `ImportTarget` is `core`'s neutral (file, name) pair. The plugin parses
its own import syntax and does its own module resolution from disk, so the core holds no
language knowledge, and an unindexed or partial checkout resolves the same. Resolved
once per query, so only when `--anchor` is given.

The TypeScript/JavaScript plugin resolves, from the module's top-level statements:
- `import { a, b as c }`, `import a`, `import * as ns` (only where the anchor's line
  spells `ns.name`; so too `import { ns }` of an `export * as ns from`), `import a = require(…)`, `export { a } from`, and CommonJS's
  `const { a, b: c } = require(…)`, `const ns = require(…)`, `const a = require(…).b`;
- relative specifiers by TypeScript's probing (`./x.js` naming `./x.ts`, the extensions,
  `/index`), never leaving the checkout;
- bare specifiers naming one of the checkout's own workspace packages (`package.json`
  `workspaces`, `pnpm-workspace.yaml`; `packages/*` when neither declares any), by
  `exports` (subpaths and `*` patterns, preferring `types`/`source`/`import`/`default`),
  then `types`/`module`/`main`. A built path the checkout doesn't hold (`dist/x.js`,
  `build/index.d.ts`) is read as its source (`src/x.ts`): next.js's `next/document`
  stub and jest's `build/` entries resolve this way. Discovery is cached per process.
- then re-exports, up to three hops past the imported file, 32 targets and 64 files read:
  `export { a } from`, `export * from` (only when no explicit re-export names it),
  `module.exports = require(…)`, and an import the file passes on. A default import
  follows the export named `default` (`export { default } from`, `export { a as default }`,
  `export default a`; never an `export *`), looking up its local name, the best guess
  at the definition's, until a rename names it.

Not resolved: third-party packages (no `node_modules` walk), `tsconfig` `paths`
aliases, dynamic `import()`, and `ns.name` asked as a qualified query (the qualifier
filters on `parent`, which a module namespace isn't).

| anchored #1 / top 10 | main | `imported` 450 |
|---|---|---|
| calls (446) | 349 / 441 | 349 / 441 |
| imports (908) | 807 (88.9%) / 905 | 898 (98.9%) / 908 |
| packages (231) | 147 (63.6%) / 228 | 218 (94.4%) / 231 |
| next.js (422) | 368 / 422 | 417 / 422 |
| react (351) | 295 / 351 | 349 / 351 |
| jest (280) | 219 / 274 | 271 / 280 |
| zod (86) | 72 / 86 | 79 / 86 |
| rails + discourse (446) | 349 / 441 | 349 / 441 |

168 up, 0 down; no row lost #1 or the top 10.

*Weight.*

| `imported` | 150 | 300 | 450 | 600 | 1000 |
|---|---|---|---|---|---|
| imports #1 | 894 | 895 | 898 | 898 | 898 |
| packages #1 / top 10 | 201 / 228 | 218 / 231 | 218 / 231 | 218 / 231 | 218 / 231 |

None lost a row against main. The gain stops at 450, which clears the secondary-path
penalty (400): jest's `runTest`, imported by three `__tests__/` files from
`../__mocks__/testUtils`, lies outside the anchor's tree (D60) and takes `test_path`;
at 300 it sat #3 behind library `runTest`s it isn't. A resolved import is evidence the
anchor calls that definition, test helper or not.

*What it doesn't fix* (the 10 + 13 rows still below #1, unchanged from 450 to 1000):
- **A name declared twice in the resolved file** — TypeScript's declaration merging,
  `interface $ZodType` beside `const $ZodType`, `declare const jest` beside `declare
  namespace jest`, `type INVALID` beside `const INVALID`. Both take the boost; the set's
  truth is the first line. A type-only import could pick the type; not attempted.
- **An "import" the set read from a string**: jest's `Config` rows sit in a template
  literal (`import type {Config} from 'jest'` written to a fixture file). Not an import;
  correctly unresolved.
- `Main` from `test/e2e/next-script/index.test.ts` (#4) and a few same-tie rows.

*Unanchored ranking is unchanged:* resolution runs only under `--anchor`. 0 of 6,879
top 10s changed (#1 5,159, 75.6%, both), regress 54 of 57 both.

*Latency.* Wall time of `rq <name> --anchor … --json -l 10` over 40 sampled import and
package rows per repo, median of 5 runs each, interleaved with main, release, load ~10:

| p50 / p90 | main | parse whole files | module statements only |
|---|---|---|---|
| next.js | 10.2 / 15.7 ms | +2.0 / +7.6 ms (separate run) | 12.2 / 17.9 ms |
| react | 11.2 / 15.9 ms | +6.6 / +20.1 ms (separate run) | 13.2 / 17.1 ms |

Parsing a whole anchor or hop file is the cost: react's `ReactFiberConfigDOM.js` (240 KB)
took ~90 ms to resolve one import. A source over 16 KB is now parsed for its module
statements only: the header up to the first line of code at column 0 (a function, class,
type or exported declaration; a `const` may be a `require` and doesn't end it), plus any
later top-level `import`, `export … from` or `module.exports = require(…)`. The anchored
sets measure the same with and without it. The median resolution is ~3 ms
(`setup: imports` under `--profile`).

*Rejected:*
- **A filter to the resolved file.** Navigation, not search; a resolver this partial
  (no `node_modules`, no path aliases) must degrade to the old order, not to nothing.
- **Resolving in the core.** Specifier probing and `package.json` are a language's
  module system; the core sees (file, name) pairs.
- **Waiving the secondary penalty for an imported definition** instead of out-weighing
  it. Same rows; a second rule touching `anchor_tree` where one weight suffices.

*Reverses if:* anchored use shows a resolution confidently wrong (a workspace package
shadowing the third-party one a file actually loads), in which case drop bare specifiers
first; or a second language's plugin needs more than (file, name), such as a member path.

*Corrected* (2026-10-08, before release). A re-verify hunt found the resolver confidently
wrong in shapes neither anchored set holds, because `derive_imports.py` picks its truth by
the resolver's own probing rules. `an_anchor_resolves_imports_by_the_languages_rules`
(`tests/cli_e2e.rs`) now holds 11 hand-verified cases, each with the wrong answer beside
the anchor; all 11 failed on `f6e1898`. Fixed:
- **A rename binds its local name.** `export { Button as LegacyButton } from` exported
  `Button` too, took the boost and shadowed the `export *` that does export it;
  a same-name wrapper's `import { Button as Base }` followed into what it wraps. A module
  binds, and re-exports, the local name; the original counts only on the anchor's own
  import statement (`import { a as b }` asked as `a` there), as a namespace counts only
  where the anchor's line spells it.
- **A declaration brings its implementation.** `.d.ts` is probed before `.js`, and
  `types` before `main`, so `index.d.ts` took the boost and `index.js` fell to confidence 0.
  A declaration found also names the sibling implementation, or the manifest's first
  non-declaration entry; `stub` ranks it first. `derive_imports.py` now prefers the
  implementation where both define the name: 2 relative and 3 package truths moved
  (`dset`, convex's `query`, next's `unstable_cacheLife` ×2 and `unstable_cacheTag`),
  updated in place, since regenerating against today's index resamples the set.
- **A namespace is spelled as a whole member access**: `myns.load` no longer reads as
  `ns.load`.
- **`exports`**: the exact key, else the pattern with the longest prefix before its `*`,
  then the longest key (Node's order); a null target excludes the subpath, with no fallback.
- **A bundle is never parsed whole.** The header is capped at 16 KB; past it only lines
  starting a module statement are kept (a one-line `require` declaration too), each at most
  16 KB. A multi-line destructured `require` past the cap is missed.
- Workspace `!negations` remove what they name; pnpm's one-line `packages: […]`, `#`
  comments and blank lines read right. A file reached is a target unless its text can't
  hold the name, so a barrel's unrelated `export *` lines spend the 64-file budget, not
  the 32 targets.

| anchored #1 (updated truths) | main `f6e1898` | corrected |
|---|---|---|
| calls (446) | 349 | 349 |
| imports (908) | 896 | 900 |
| packages (231) | 215 | 221 |

10 up, 0 down; no row lost the top 10. Five are the moved declaration truths, which main
ranks second behind the `.d.ts`; four are renames main followed (`turbopackBuild`, and
jest's `afterEach`, `beforeEach` and `test` beside `import { afterEach as circusAfterEach }`);
one is turbopack's `Bar`. On the original truths main measured 898 / 218. Unanchored: 0 of
6,879 top 10s changed, #1 5,159 both, regress 54 of 57 both.

Latency, medians, interleaved with main, load 3–5: 40 sampled import and package rows,
5 runs each, wall p50/p90 next.js 9.5/14.7 → 9.7/14.8 ms, react 7.2/9.1 → 7.1/8.9 ms
(`--profile`), `setup: imports` unchanged (p50 0.6 and 1.0 ms). Anchored in next.js's
compiled `fetch.js` (800 KB, esbuild output with no cut), `setup: imports` 49.7 → 2.5 ms;
through a barrel of twelve 900 KB one-line modules, 1,795 → 3.3 ms. A barrel of 40 such
modules now costs 11 ms where main took 0.5 ms, because main stopped at 32 named files
without reading them, and never reached the definition.

Still not resolved: an alias asked by its own name (`rq OldWidget` for
`import { Widget as OldWidget }`) finds nothing, as before D63; the original name is what
the index holds.

*Followed up* (2026-10-09, 0.60.8). Shapes a final re-verify hunt left open, each with a
hand-verified case in `an_anchor_resolves_imports_by_the_languages_rules` that failed
before its fix:
- **A default is the export named `default`.** A default import used to look for its
  local name downstream, so `export { default } from './Panel'`, the
  `components/X/index.ts` barrel (134 files across the pinned corpora), was never
  followed, and `export { Gizmo as default } from` only by the accident of matching
  names. The hop now carries what the module exports (`default`) apart from what the
  definition is called (the local name, until a rename names it); a module's own
  `export default a` and `export { a as default }` lead to its binding `a`, and an
  `export *`, which never passes on a default, isn't followed for one. (The guard
  first tested the name looked up, which `export default a` had rewritten to `a`, so
  a module's own default still let its `export *` through; it tests the export now.) Anchored
  calls/imports/packages #1 349/900/221 before and after; unanchored 5,159 #1 and
  6,147 top 10 both, 0 of 6,821 changed, regress 54 of 57 both: no set holds the shape.
- **`export * as ns from` is followed to its member.** `import { tools } from './bar'`
  used as `tools.frob()`, where a barrel writes `export * as tools from './frob'`, found
  nothing: the import binds `tools`, not `frob`. Where the anchor's line spells
  `local.name` for a named import, the hop carries the member until a module binds
  that name as a namespace, and only the namespace's module is a target, not the files
  on the way. Same recall as main, every set (see below).
- **A late statement ends at its specifier.** Past a large source's cut, a multi-line
  import ended at the first line holding the substring `from`, so a name like
  `fromThing` cut it short and the rest was blanked. It now ends at `from '…'`. Over
  the 1,029 sources above 16 KB in next.js, react, jest, zod and excalidraw, against a
  whole parse: no binding lost, 2 gained, both `require`s in next's
  `build/utils.ts` that sit in a template literal (see below).
- **A statement runs to its end, however many lines.** A statement the 16 KB header
  cap cut in two lost its tail (the tail's lines don't start with `import`), and a
  later one ended within 64 lines or was kept as its first line alone: a 200-name
  import past the cap went missing, and an unterminated `export type X = {` line
  parsed as a fragment that swallowed the `export { … } from` after it. Every
  statement now runs to its specifier, a `;`, or a list's closing `}` at column 0,
  bounded by size (16 KB), not lines; one with no end in that span is dropped, as is
  the header's share of one. The ends are found in one pass, so the walk stays linear.
  A single statement over 16 KB is still skipped: that bound is what keeps a minified
  bundle from being parsed whole. Large-source scan: 8 bindings regained that a whole
  parse holds (next's `config-shared.ts` and `stream-ops.node.ts` re-exports, react's
  `DOCTYPE` import, a renaming list), 2 more template-literal ones, 0 lost.
  One package truth was wrong and is corrected: next.js `workUnitAsyncStorage` from
  `test/e2e/app-dir/app-external/app/async-storage/page.js`, which writes
  `import { workUnitAsyncStorage } from
  'next/dist/server/app-render/work-unit-async-storage.external'`. That module's
  `export { workUnitAsyncStorageInstance as workUnitAsyncStorage }` sits past its
  16 KB cut, so the truth was taken to be the browser stub
  `client/components/server-async-storage.browser.ts:7` (`= undefined`); the
  definition is `server/app-render/work-unit-async-storage-instance.ts:4`. On the
  old truth this change measured packages #1 221 → 220; on the corrected one,
  main 220, this 221 (1 up, 0 down), calls and imports 349 / 900 both, unanchored
  5,159 / 6,147 both, 0 of 6,821 changed, regress 54 of 57 both.
- **A template literal's text isn't a statement.** Past a large source's cut, an
  `import` at column 0 inside a backtick string (codegen writing a module) was read as
  a real one; beside a real import of the same name it took the boost, and proximity
  put the wrong file first. The walk skips a line that starts inside a template, by
  backtick parity counted from the top of the file, header included. Outside a
  template, a backtick in a `'…'` or `"…"` string or after `//` is text, and a comment
  line's (`/*`, `*`) is markdown. One rule bounds the rest: parity is used only when
  the file's count balances. An unbalanced count misplaced a backtick somewhere (a
  regex, JSX text), so it marks no line and the walk reads the file as 0.60.7 did.
  The first cut counted from the cut with no such check: one stray backtick, or a
  header cut inside a large `gql` template, hid every later import in the file (a
  re-verify hunt's five repros, now unit cases, two of them in the e2e too). Of 1,053
  unique sources above 16 KB, 7 end unbalanced (4 are bundles), where the first cut's
  count left 21. Large-source scan against a whole parse, checkouts deduplicated, vs
  0.60.7's walk: 0 real bindings lost, 6 gained, 12 false dropped, 3 false added. The 3 are `build/utils.ts` `require`s in a template nested
  inside another's `${…}` across lines, which parity can't see; the statement fixes
  above reached them. Recall against 0.60.7, one run: unanchored 5,159 #1 and 6,147
  top 10 both, 0 of 6,821 changed, regress 54 of 57 both; anchored 1 up, 0 down,
  calls/imports 349/900 both, packages 220 → 221.
  Still open, as in 0.60.7: a header cut inside a template whose text holds `//`
  lines leaves the header's template unclosed, and the parse swallows a later import.
  Still open, new with parity: two misread backticks (regex literals such as
  `/[`]/g`, JSX text, a mid-line `/* ` */`) can balance each other and hide a real
  import between them, which 0.60.7 found. A re-verify scan of 1,054 + 1,141 large
  sources found 8 files with such a stretch and no real import lost in it; skipping
  regex literals in the count would retire the commonest case.

*Declined:* **an import statement over 16 KB.** One `import { … }` of ~1,200 names in a
24 KB file ties at 0.50, where a whole parse resolved it. The per-statement bound is the
same one that keeps a minified bundle's single line from being parsed whole; lifting it
for imports would let a bundle that starts `import{…}` through.

*Followed up* (2026-10-09, sustainability pass 5). **The walk is one lexical scanner.**
Four of the five walk fixes above, and every limit they left open, were one question
misanswered: is this text top-level code? Seven pieces each answered part of it (the
header cut, a 26-prefix code list, column-0 openers, statement ends by substring,
`from` as a keyword, backtick parity, the balance check), and each fix taught one piece
what another knew. A pass-5 review found two more silent losses of the same kind: a
`// legacy;` or `// moved from 'old'` comment inside a late multi-line import ended it
early, and the whole import was dropped.

One linear pass now tracks strings, templates (a stack for `${…}`), `//` and `/* */`
comments, regexes (a `/` where an expression starts: after punctuation, `return`,
`typeof` and the like, or an `if (…)`, `while (…)`, `for (…)` or `with (…)`'s `)`;
not after a name, literal, other `)` or `]`), JSX text and tags (where
an expression starts, in any file but a `.ts`, `.mts` or `.cts`; never TSX's `<T,>`)
and bracket depth. It keeps each top-level module statement exactly: `import …` to its
specifier (or the `)` of `= require(…)`), `export { … }` to its `}` or on to `from '…'`,
`export * …` and `export type { … }` likewise, `export default name` alone, and a
`const`/`let`/`var` or `module.exports =` declaration whose own value calls `require(`,
to its `;` or the newline that ends it. Everything else is blanked to its newlines, so
rows hold. There is no header and no cut. Each statement is still bounded by 16 KB,
and all of them together by 1 MB, filled in order. The corpora's most is 15.8 KB
(excalidraw's `fonts/Xiaolai/index.ts`), but a first bound of 64 KB, set from that,
blanked a generated barrel's late re-exports (an icon set's thousands of `export { X }
from` lines) and put a decoy first; the bound now only stops 200k one-word `import`
lines handing tree-sitter 1.6 MB. And
a pass that ends out of balance (a division read as a regex, as after `i++`) reads
the source again trusting every column-0 line that opens a statement, which is how the
line walk read everything. That fallback is the scanner's known misread: in such a
file, a template's or comment's column-0 import counts. (A second, a regex right after
a condition's `)` read as division, was fixed after release; see below.)

Measured against a whole tree-sitter parse of the same source, the truth the walk
didn't produce (`src/lang/typescript/imports/parity.rs`, `make imports-scan`,
[RECALL.md](RECALL.md#the-large-source-import-walk)):
- the table of 14 statements × 26 hazards × 3 positions: 128 statement/hazard pairs
  read wrong by the line walk, 14 by the scanner, all the fallback's row;
- each statement first in the file after a hashbang, a UTF-8 BOM or both, read
  strictly and by the fallback: none wrong (a BOM's bytes once joined the first
  word, hiding the first import);
- both tables are read as a `.tsx` and as a `.ts`, each by its own grammar, the
  `.ts` without the JSX hazards and with three of its own (a `<T>` assertion or
  arrow, one a JSX reading would take for an element around the statement): 14
  wrong in each, the same fallback row. Before, every row and the corpus scan
  read every file as `big.tsx`, so `.ts`'s path was never the one measured;
- random large sources from the same pieces: equal to the whole parse, the two
  fallback-forcing pieces aside;
- 1,025 sources over 16 KB in next.js, react, jest, zod and excalidraw (17,746
  bindings whole): the line walk missed 53 and added 35, the scanner misses 0 and adds
  3 (Flow files the whole parse drops statements of). Against 0.60.8: 0 real bindings
  lost, 53 gained, 32 false dropped, 0 false added.

Recall against 0.60.8, one run: unanchored 5,159 #1 and 6,147 top 10 both, 0 of 6,821
changed, regress 54 of 57 both; anchored 0 up, 0 down, calls/imports/packages
349/900/221 both. `setup: imports` under `--anchor` in next.js, p50 of 15
interleaved runs at load ~20: the compiled `fetch.js` (800 KB) 5.2 → 2.7 ms,
`base-server.ts` (120 KB) 1.6 → 1.3 ms, `next-server.ts` (70 KB) 1.1 → 0.9 ms. The
scan itself is ~2.5 ms over the 800 KB bundle; the line walk kept more lines to parse.

**The rule:** the walk is the scanner's. A misread is a row in the parity table and a
change to the scanner's arms in `imports/walk.rs`; no line heuristic is added beside it.

*Followed up* (2026-10-10). **The fallback ends a declaration a column-0 line
follows.** The fallback reset its state at every column-0 statement line, in step or
not, so a `const a = require(…)` still open, waiting for the next token to end it, was
dropped: of a run of `require` lines only the last bound. It now resets only when the
pass is out of step (in a string, template, comment or bracket); in step, the line's
word ends the declaration as the strict pass does. Parity row: the file-start table's
fallback reading now follows each statement with a column-0 `let`
(`division-after-increment`, which also forces the fallback).

*Followed up* (2026-10-10). **A condition's `)` is followed by a statement.** The
scanner read a `/` after any `)` as division, so `if (a) /\`/.test(b)` twice, with an
import between, paired the regexes' backticks into a template that hid the import, and
the pass stayed balanced, so no fallback ran (0.60.8's backtick parity missed it too).
A `(` right after `if`, `while`, `for` or `with`, not as a member (`q.if(a) / 2` stays
division), now opens a bracket kind of its own whose `)` lets a regex follow. It's a
lexical rule with no exception: no expression can end in a condition's `)`. Parity:
`regex-after-condition` (28 rows) and the strict reading of `regex-after-paren` are
right, so the only rows left wrong are the fallback's; the fallback is forced by
`division-after-increment` now that `regex-after-paren` no longer unbalances, and the
member case is a row of its own (`division-after-member`). No corpus file holds the
shape: the large-source scan's bindings are identical to 0.60.9's (real lost 0), and
recall against 0.60.9 changed nothing (0 of 6,821 sources; anchored 0 up, 0 down,
calls/imports/packages 349/900/221 both).

## D64 — `--drop` refuses while a live pass holds the checkout

**Adopted**, 2026-10-10.

*The problem.* `--drop` deleted a checkout while an `rq --index` was filling it; the pass's
next write named a checkout that no longer existed and failed it with exit 74 "FOREIGN KEY
constraint failed" (a known gap D52 left open at 0.60.2). The store stayed
consistent; the user got a database error for what was a race between two commands.

*The rule.* A drop asks who holds the checkout through the marks that already say who is
indexing it — a pass mark, or a warm child's lock — with the same liveness test (`pid`
alive, stamp inside the TTL) a search uses. Any live holder but itself, on the checkout
or, for a drop by identity, on any checkout of the repo: refuse, exit 75 `busy`
(`EX_TEMPFAIL`: retry later), naming the root and the pid. A dead pid's mark doesn't
count. An explicit `rq --index` now marks its pass over a complete checkout too, so a
refresh is visible; it still counts the tree only for an incomplete one, and `--status`
and search read marks only for incomplete checkouts, so nothing else sees the change.

*The other side.* The check and the delete aren't one transaction, and a drop from an
older rq has no check, so a pass can still lose its checkout part-way. Its fill then fails
on a foreign key, or finds the checkout at its root gone or replaced: `--index` reports
that as `busy` too — the checkout was dropped, run it again — rather than a database
error. A foreign-key failure alone counts, since a checkout registered again since (a
search's warm) can reuse the id.

*Considered.* A new code rather than 74: nothing is wrong with the index, and a script
should retry rather than repair. No `--force`: the remedy for a busy checkout is to stop
the holder, whose pid the message names; a crashed one's mark already doesn't block, and
a `--force` that dropped under a live pass would only bring back the race.

### D64 addendum — a dropped checkout's id is never given out again

SQLite gives a new row the highest id plus one, so dropping the newest checkout freed its id
for the next one registered. A pass that had lost its checkout then failed on no foreign
key: it wrote its files into the other checkout, marked it complete, and exited 0. Deleting a
checkout or a repository now records its id in `meta` (`retired_id:*`), in the delete's own
transaction, and a new row's id is above both that and every id in the table. The pass's
next insert fails on its foreign key, which is already read as the drop.

*Not `AUTOINCREMENT`*, which promises the same: it needs both tables rebuilt under a new
schema version, setting every older rq on a side store (D51). *Not a check in each write*: a
pass writes by checkout id from half a dozen places, and the next one added would have to
remember. An older rq sharing the store still picks its own ids, so it can reuse one.

## D65 — The store hands its free pages back after indexing, in the background

**Adopted**, 2026-10-17. `src/store/cleanup.rs` (policy), `src/store/storage.rs` (the
file), `after_pass` and `cmd_cleanup` in `src/cli/warm.rs`, `--storage` in
`src/cli/admin.rs`; tests there and in `tests/cleanup.rs`. trekr's DEC-650, adapted.

*The problem.* Deletes leave their pages free inside the file, and SQLite reuses them but
never returns them. The real store this was written against: 82 MB, 9.2 MB free (11 %),
in the pre-incremental mode, so only a full rewrite could give any back, and nothing
said so. Nobody should have to know that, or that `VACUUM` exists.

*What.* When `rq --index`, or a warm child that ran a pass, is done, it looks — at most
every two hours (`INTERVAL`, `cleanup:checked` in `meta`) — at the free pages. When they
are at least **16 MB and a quarter of the file**, it claims the store's cleanup and starts
a detached `rq --cleanup STORE` (hidden; its own process group, niced) and exits. That
process hands the free pages back: a chunk of 1,024 pages per write transaction with a
150 ms pause between (longer than SQLite's longest busy backoff, 100 ms, so a queued
writer goes first) on a store in incremental auto-vacuum mode, which every new store is;
by one full `VACUUM` on an older store, which switches it, so that rewrite is its last.
`rq --storage` reports the file (`--json`: `file`, `bytes`, `free_bytes`, `cleanup`), and
`--status` adds the same as a line.

*Never on a query's path.* The query's in-process warm never looks (D52: its first answer
comes first), and a warm child that found nothing moved wrote nothing to look for. A
pass's look is a `meta` read and, when an interval has passed, two header reads; its
writes never wait for another writer longer than a usage count's 100 ms, and it never
waits for the cleanup. A new store is stamped at creation, so its first look is an
interval away (and no test store grows a detached process unless it asks to).

*Claimed before it is started, and named its store.* The claim is one immediate
transaction that never waits, so of ten passes finishing at once one starts a cleanup
(a unit test races ten connections); a cleanup that then fails holds the claim, and costs
one process an interval, not one per pass. It records `skipped: failed` and the error,
so `--storage` says why the free pages are still there. The child is passed the file the pass wrote
— beside a newer rq's store that is this rq's side store (D51), which a fresh process
resolving `RQ_DB` would not open — and opens exactly it: no new file, no set-aside, no
upgrade (`Store::open_existing`).

*Skipped, not waited for.* A live pass mark or warm lock anywhere in the store, judged
as D64 judges them, keeps a pass from claiming and a cleanup from starting: that
indexer's writes reuse the very pages. A writer holding the lock past the cleanup's wait
(a search's, 3 s) ends it where it is. Either way it records `skipped: busy` and a
`retry_at` ten minutes on (`RETRY`), which the next look goes by instead of the
interval; `checked_at` stays when it last measured. The cleanup holds no mark,
so `--drop` is never refused for it (D64), a search never waits on it (D52), and a drop
mid-cleanup lands between chunks (`a_drop_and_a_status_mid_cleanup_answer_as_usual`,
held deterministically by `RQ_TEST_CLEANUP_HOLD`). Behind an older store's one full
rewrite, which on a large store outlasts a search's 3 s wait, a drop now waits as
`--index` does (`RQ_WRITER_WAIT_MS`, 30 s, saying so at a terminal) rather than failing
74 "database is locked" (`a_drop_waits_out_a_long_writer`).

*The full rewrite* copies the live pages to a temporary file (`temp_store = FILE` for
that statement; in memory, as rq's connections keep temporary tables, it is the whole
database) and into the log beside the store, so it runs only when both disks hold the
live size with a quarter to spare — the temp directory found as SQLite's `os_unix.c`
looks for it — else it records `skipped: no_room`. A pass records its run last, after the
pages are gone, and `--storage` reads size, free pages and record in one transaction, so
it never shows a run beside the pages it had yet to hand back (a unit test lands a whole
pass between its reads).

*Why 16 MB and a quarter.* Measured on a scratch store of nine large corpora (rails,
discourse, ruby, graphql, dd-trace-rb, rubocop, next.js, react, jest; 91.5 MB):

| what deletes | free afterwards | a pass? |
| --- | ---: | --- |
| the real store's ordinary churn | 9.2 of 82 MB (11 %) | no |
| a requeue migration (every file re-extracted, as v24 did) | 0.3 of 93.5 MB | no |
| `--drop` of discourse, the largest | 20.8 of 91.5 MB (23 %) | no |
| a migration that rebuilds `symbols` (as v23 rebuilt tables) | 53.8 of 125.6 MB (43 %) | yes |

A requeue frees each file's rows as it rewrites them, and the next file reuses them; a
drop's pages are what the next index fills. The quarter sits above the churn by twice,
and the floor keeps a small store from being compacted for what no disk notices. trekr's
32 MB floor is for stores five times larger (455 MB); its quarter carries over.

*Measured* (Apple M2, release, the 125.6 MB store above; queries `--no-wait Base` in
rails every 200 ms, and an `rq --index` of rack, 23 ms alone, started 0.3 s in):

| pass | time | file | queries during, p50 / max | the index waited |
| --- | ---: | --- | ---: | ---: |
| none (baseline) | — | — | 16–17 / 20–40 ms | 23–25 ms |
| full rewrite, older store (3 runs) | 0.8–1.8 s | 125.6 → 71.8 MB | 305–365 / 393–681 ms | 0.45–1.5 s |
| chunks, switched store (3 runs, 32 MB free) | 1.7–1.9 s | 104.0 → 71.8 MB | 9–37 / 55–161 ms | 21–125 ms |

The full rewrite is once per store; during it a query's first answer took 160 ms (recall
reading against the rewrite's I/O), and its usage write waited out its 100 ms and was
skipped. Chunks leave the file the size a rewrite does (71.8 MB both).

*One wait per process, not per write.* A query had up to three bookkeeping writes —
the branch-files cache, the usage count, the close-time `PRAGMA optimize` (gone, D81) — and behind
the rewrite each waited its own 100 ms, so the process exited ~240 ms after its answer
(the 0.60.12 hunt: answer at 8–25 ms, exit at 234–388 ms). Now the first that finds the
store busy marks it so for the process (`BOOKKEEPING_BUSY`, `Store::bookkeeping`), and
the rest try without waiting until one lands. A writer that outlasted one wait outlasts
the next; one that has gone lets the next write land and the waits come back, so a
long batch session isn't left without them. Every one of them is a write a later call
redoes or does without. Held lock, release builds, 10 runs: exit 370 → 127 ms p50, the
answer at 126–127 ms both, as the one wait
left is the branch-files write ahead of it, uncached on that repo (`a_query_behind_a_long_writer_exits_with_its_answer`).

*Niced, not throttled.* The warm child also throttles its disk I/O (macOS
`IOPOL_THROTTLE`); the cleanup does not. Throttled, the full rewrite above took 36.7 s
holding the write lock, the rack index waited 30 s, and queries ran at 361 ms p50 for all
of it. A compaction holds the lock while it writes, so slowing its writes slows every
writer queued behind it.

*Differences from trekr.*
- No snapshot sweep and no blob collection: rq keeps no tree snapshots, and a file
  version no checkout maps is deleted in the transaction that let go of it (D50), so the
  free pages are the only waste. Hence no `reclaimable_bytes` either: it would equal
  `free_bytes`.
- No `--gc`, no `--vacuum`. trekr's `--gc` decides which gem checkouts are unreachable;
  rq has no such decision (a checkout whose path is gone is pruned already), and the
  pass covers compaction. Nothing is left that a flag would do.
- Storage is its own mode, `--storage`, not a field of `--status --json`, which is an
  array of checkout rows; an object there would break every caller. `--status` shows it
  as a text line, beside the side-store lines it already prints.
- A foreign-key guard, not a cascade guard: rq declares no `ON DELETE CASCADE`, but with
  `foreign_keys` on every parent delete looks its children up all the same, by index or
  by a scan per row (trekr's `body_call(blob_id)` made its collection 36× slower). A test
  holds every child column to a plan that uses an index. It found `checkouts
  (repository_id)` scanned — a table of one row per worktree, harmless at any real size —
  and `idx_checkouts_repo` closes it so the guard needs no exception. It is one of
  `ADDED_INDEXES`: on new stores, and added to older ones by the cleanup, which counts
  as due for it alone. A version bump would have set every older rq on a side store
  (D51) for an index.
- Busy handlers: an rq connection runs one of three (a search's timeout, a pass's long
  wait, a search warm's stoppable one), and a bounded write used to restore a search's
  timeout whatever it found; it now restores the connection's own — trekr's
  `truncate_wal` restored a fixed one. A test holds the lock past a search's wait and
  watches a pass's write outlast it after a claim.
- `RQ_WARM_DETACH` governs the cleanup child as it does the warm one (`0`: never
  spawned, as recall runs want; `wait`: spawned and waited for, as tests want) rather
  than a second knob.

*Reverses if* a compaction is measured stalling an index or a query beyond a search's
wait on a real store, or the threshold fires on ordinary churn — the share goes up
before anything else changes; or `--status --json` becomes an object for another
reason, when `storage` moves into it.

## D66 — A search's PATH picks the checkout it lies in

*The problem.* PATHs were filters on the cwd's checkout, so `rq X /other/repo` (how an
agent searches another checkout, a worktree under `/tmp`, or a registry's sources) reached
a checkout nothing searched and answered "no matches". From a non-git dir it searched every
indexed repo instead, where another checkout's exact match also suppressed the live scan
of the dir named.

*The rule.* The PATHs' shared directory is where the search is asked from — unless it lies
inside the cwd's checkout (a git work tree or a tracked dir), which it then narrows as
before. `rq X /other/repo/src` is `rq X src` asked from `/other/repo`: the same scope,
warm and verdicts, the checkout indexed on first use like any first search there. An
untracked non-git dir a PATH names is the whole search (`Scope::Nothing` plus its live
scan), never every repo: a PATH says where to look. A PATH that doesn't exist names no tree,
so it's `not_found` (66) — it used to filter everything out and read as a definitive miss.

*Considered.*
- Indexing an untracked non-git dir a PATH names. Rejected: tracking stays opt-in
  (`--index`), and the bounded live scan answers a registry crate or a vendored tree.
- PATHs in two checkouts as a usage error. Not added: their shared directory is searched
  like any untracked one, which is what a non-git cwd with several PATHs already did.
- Printing a foreign checkout's files absolutely in text output. Not done: text is
  root-relative everywhere, `-a` included; `--json` carries `root`.

*Reverses if* PATHs spanning checkouts turn out common enough to want each searched.

### D66 addendum — another checkout's match doesn't hide the cwd's own

*The problem.* From an untracked non-git cwd (no PATH), rq searches every indexed repo
and live-scans the dir, but an exact or prefix match in any repo skipped the scan:
`rq Widget` beside a `class Widget` answered another checkout's, and the cwd's own was
missing.

*The rule.* Only the cwd's own tree's exact or prefix hit makes its live scan unneeded;
another checkout's can't stand in for it. Live hits carry `current_repo`, so the cwd's
definition ranks first and other repos' follow. A scan stopped at its budget read part
of the dir, so a miss it leaves is `warming` (exit 2) with a `hint` to `rq --index` the
dir, never `no_match`. The scope is unchanged: every indexed repo, as before (a deleted
cwd included). `merge` keys a hit by its absolute file (root joined to `file`), so a
checkout inside the cwd that the scan reaches too is one row, and the same relative path
in two checkouts is two.

*Considered.*
- The cwd's live scan alone (`Scope::Nothing`), then the indexed checkouts inside it plus
  a scan pruned of them (`Scope::Under`). Rejected after three rounds of re-hunts, each
  finding new faults in it: a scan cut at its budget missed rails from its parent dir;
  several PATHs from that parent dropped every indexed hit (PATHs were normalized against
  the untracked root while those hits are relative to their own checkouts); a
  half-indexed checkout pruned from the scan read `no_match` while its first index ran;
  `Topic.new` searched per checkout and merged flipped its top hit with `-l`. Too much
  rule for the bug it fixed.

*Not settled here.* The live scan is bounded by time (`RQ_FALLBACK_BUDGET_MS`, 250 ms),
not by place: asked from `/` or `$HOME`, it reads whatever it reaches first.

## D67 — A minified source is held without definitions

*The problem.* A minified bundle's names are one-letter locals, and its parse is the
costliest in a repo. discourse's `plugins/discourse-graphviz/public/javascripts/viz-3.0.1.js`
(2.1 MB on 17 lines) cost about a second of tree-sitter and set the index's peak memory,
for 0 symbols. The only size gate was the 64 MB `MAX_SOURCE`.

*The rule.* A source of at least 16 KB whose lines average over 200 bytes is held — its
path, hash and `generated` flag recorded like any file's — with no definitions, unparsed.
D58's measurement sets the line: formatted code averages 25–45 bytes a line, minified
bundles 447–2,741. It is bytes and lines, so it sits in the index walker's `parse_file`,
ahead of every plugin. Under 16 KB a long line is someone's code and cheap to parse; a big
file with a few long lines (a Ruby class holding long strings) averages well under 200.
Schema v27 requeues TS/JS files, where every surveyed hit is.

*Measured.* discourse full `--index`, n=4 interleaved, load 15–18: peak footprint
267 → 68 MB, user+sys 15.5 → 14.9 s, wall flat (4.82 / 4.78 s; the file wasn't on the
tail). Rows lost across rails, discourse, django, lodash, jest, react and next.js: next.js's
366 single-letter names from a minified react-dom test input under
`turbopack/…/tests/analyzer/`, and discourse's `staticFixtures`, a 59 KB one-line data
export in `tests/fixtures/`. `make recall BASE=main`: 0 sources lost #1 or the top 10
of 6,879 queries; regress 54 of 57 on both.

*Considered.*
- A total-size cap. Rejected, as in D58: `lodash.js` (540 KB, formatted) is bigger than
  most minified files.
- A filename rule (`*.min.js`). Misses `viz-3.0.1.js` and every `dist/index.js` bundle.
- Requeueing every language. Not done: no Ruby, Rust, Python or Go source in the surveyed
  corpora meets the rule, and a full requeue costs a reparse of every checkout.

*Reverses if* a corpus's navigable definitions live in single-line data or generated
files over 16 KB: the one-line `export const` data file is the case it costs.

*Amended 2026-11-22, before release.* The premise that a file with a few long lines
averages well under 200 holds for big files, not short ones: one B-byte line among n
lines of ~35 bytes trips the mean while n < (B − 200)/165, so an 85-line `logo.ts`
whose first line is a 20 KB data URI lost `LogoWidget` and its 27 functions, as did a
Ruby module with one 20 KB `DATA` line and a Python file of 20 long string constants.
And a file with bare-`\r` line endings counted as one line, so a formatted 27 KB file
lost its 600 functions.

*The corrected rule.* Held when the source is at least 16 KB, its lines average over
200 bytes, **and** over 10 of `;,(){}` each — long lines of code, not of a string. A
bare `\r` ends a line. Surveyed over the recall corpora, lodash, rails and two Python
site-packages (3,249 sources ≥ 16 KB), syntax marks per line split the two groups the
mean lumped together: every D67 target is far above 10 (react-dom test input 54,
`lodash.min.js` 91, `jquery.min.js` 4,335, `viz-3.0.1.js` 19,642, `staticFixtures` 34),
every string-blob file far below (the hunt's fixtures 0.1–2.5, excalidraw's
`harfbuzz-wasm.ts`/`woff2-wasm.ts`, 0.8–1 MB of base64, 1.6–1.8, `ExcalidrawLogo.tsx`
0.7, pygments `unistring.py` 1.0). The released files are cheap: both wasm files index
in 0.06 s at a 5 MB peak, one string token each. Generated files of real code stay
held, as before: setuptools' `fastjsonschema_validations.py` (11.3; its names are
schema-URL validators nobody navigates to) and pygments' `_cocoa_builtins.py` (55).
The mean gate stays because marks alone aren't enough: formatted numeric tables
(chardet's frequency tables, 13–30 marks a line at 70–115 bytes) would trip them.
discourse full `--index`, n=3 interleaved against 43c9b54, load 21–23: peak footprint
60–67 → 50–74 MB, instructions 96.0–96.3 G on both.

*Considered for the fix.*
- Median line length. Rejected: a bundle under a license header has short lines in the
  majority — `viz-3.0.1.js`'s median line is 24 bytes, `jquery.min.js`'s 88, most of
  next.js's `compiled/` bundles under 80 — so it releases the files D67 was for, and it
  still holds the 20-constant Python file.
- Share of bytes in long lines. Rejected: `logo.ts` has 91% of its bytes in its one long
  line, `ExcalidrawLogo.tsx` 93%, the same as a bundle. Line shape alone can't tell a
  data line from a code line; what's on it can.

*Requeue.* Schema v28 re-reads every file with no definitions (all v27 held) and every
Ruby, Rust, Python and Go file, since v27 queued only TS/JS and the rule runs for every
language. TS/JS files with definitions are skipped: v27 re-read them under a rule that
holds a superset of this one's. Priced as the first `--index` after upgrading a v27
index, against a fresh full index: rails re-reads 3,293 of 3,321 files, 28.5 G
instructions (1.2 s) vs 28.3 G fresh; discourse 11,960 of 14,399, 85.8 G (2.1 s) vs
95.8 G fresh; next.js 6,913 of 25,906, 40.8 G (1.6 s) vs 76.5 G fresh. Requeueing only the files with no definitions is narrower in Ruby but
leaves an upgraded Ruby or Python index holding definitions a fresh one doesn't.

*Amended again 2026-11-22, before release: names, not marks.* Syntax marks still held
long lines of *data* whose definitions 0.60.15 found: a one-line JSON `export const`
ahead of the function that reads it, a Go `[]byte{0x1f, …}` asset, a Rust `[u8; 9000]`
table, a Python dict of tuples, a CSS string, a file of inline SVG paths. Data is dense
in commas and brackets too; what it lacks is names.

*The final rule.* Held when the source is at least 16 KB, its lines average over 200
bytes, and over 10 **names** each — identifier or keyword tokens outside string
literals, a number (`0x1f`, `1e5`) not counting. Strings are found by a quote scan
(`'`, `"`, `` ` ``; a backslash escapes; `'` and `"` end at a newline, a backtick
doesn't), not a lexer.

*Measured against a tokenizer.* acorn's tokens over all 95 JS/TS sources that pass the
size and mean gates in the survey (3,265 sources ≥ 16 KB: the recall corpora, lodash,
rails, two Python site-packages, the fixtures) split them with a 15× gap: data files
have at most 3.3 names a line, bundles at least 51.8. The quote scan's error is a
regex or comment holding a quote, which reads code as string: it only undercounts, at
worst 108 → 13.9 names a line (hugo's `renderkatex.bundle.js`, still held). Must-hold
files under the old rule's marks and this rule's names a line: react-dom test input
54 / 74, `lodash.min.js` 91 / 115, `jquery.min.js` 4,335 / 5,281, `viz-3.0.1.js`
19,642 / 24,279, next.js's `compiled/` bundles ≥ 49. Must-index: the fixtures 1.2–3.3,
excalidraw's wasm files 5.3–5.6, `ExcalidrawLogo.tsx` 1.3, `unistring.py` 1.9.

*What moves, corpus-wide.* Four real files go from held to indexed, none the other way:
discourse's `static-fixtures.js` (0.3 names a line: the one-line data export D67 first
reported as a cost, now indexed again), next.js's `url.js.text.js` (a bundle inside one
string literal — `module.exports = "…"`, no definitions either way), pygments'
`_cocoa_builtins.py` (2.6) and setuptools' `fastjsonschema_validations.py` (5.0), both
real source with definitions. A one-line generated `.d.ts` of real declarations stays
held: on bytes alone it reads as a bundle.

Indexing next.js, hugo, django, discourse, excalidraw, jest, react, zod and rails with
both rules, `static-fixtures.js` is the only file whose definitions appear or vanish
(55,723 files). `make recall BASE=main`: 0 sources lost #1 or the top 10 of 6,879
queries. discourse full `--index`, n=3 interleaved against c99a009, load 8–19: peak
footprint 54–71 → 56–65 MB, instructions 94.5–95.3 G on both.

*Considered for this fix.*
- `;(){}` outside strings (marks without commas). Rejected: a Python dict of tuples
  has two parens an entry, outside any string — 375 a line.
- Marks **and** names. Rejected: the quote scan's undercount drops
  `renderkatex.bundle.js` to 1.7 marks a line, releasing a 300 KB bundle, for no data
  file the names gate alone gets wrong.
- A regex- and comment-aware scan. It tracks acorn's counts closely, but `/` and `//`
  mean JS here and floor division or a comment elsewhere, and the plain scan already
  lands every surveyed file on the right side of 10.
- A cap on the share of bytes in literals. Rejected: the ranges overlap — the data
  fixtures measure 60–100%, and 15 of next.js's `compiled/` bundles over 80% (the
  scan's undercount inflates it).

*Reverses if* a corpus's navigable definitions sit beside long lines of unquoted-key
data (`{a:1,b:2}` or Ruby `%w[…]` on one line): those keys are names, and such a file
is held.

v28's requeue already covers the change: its held set is a subset of v27's (both gate
on the mean), so the TS/JS files with definitions v28 skips are ones neither rule holds.

## D68 — Recall fetches in batches of names; a top-K cut by name evidence is unsound

**Adopted / rejected**, 2026-11-23. Release builds on a copy of a real 59-repo index
(388,701 symbols), `rq -a usr` from outside any repo, 15 interleaved reps, load ~7.
Instructions retired are the headline because wall time on that box swung with load.

*Adopted, three changes inside recall, none moving a seam:*
- A capped walk (the names hold more definitions than the 8,000 cap) walked the names
  a second time, best first, and re-ran every row query the first walk had made. It
  reuses them.
- The per-candidate maps (the cap's definition count, the recall dedup, the checkout
  fold, the declaration collapse) hash with foldhash instead of SipHash, and the
  collapse borrows its key instead of cloning five strings per hit.
- Rows are fetched 256 names (or files) a statement, the keys a JSON array joined
  through `json_each`, rather than a statement per key. Each key's rows arrive in the
  same index order, so the cap and the scoped truncate keep exactly what they did.

| `-a usr` | instructions | first answer best / median |
|---|---|---|
| before | 1,425M | 129.7 / 131.5 ms |
| reuse the first walk | 1,312M | |
| foldhash, borrowed keys | 1,232M | 112.5 / 114.3 |
| batched fetch | 1,136M | 105.9 / 107.6 |

Scoped `usr` in discourse (5,550 candidates, under the cap): 512M → 443M, 42.5 → 37.8
ms best. Output was identical on 287 harness queries × 3 scopes (unscoped, rails,
discourse), and sorted-identical at `--limit 0` (deep near-ties reorder run to run as
`recency` moves with the clock, base against itself too). `make recall BASE=main
--anchored`: 0 sources moved, top 10 changed in 0 of 6,879, anchored unchanged.

Still over the 50 ms budget on this index: what remains is per row. Of the search's
samples, fetching rows is ~37% (names 25%, files 12%), the signature scan 12%, scoring
17%, and ranking the names for a capped walk 10% (`fuzzy_value` per accepted name,
computed again by `score` for each row).

*Accepted as is:* the 50 ms budget is for a search in one repo. Across every repo
(`-a`), ~100 ms on a 59-repo, 389k-symbol index is the expected cost of the wider
question; no smaller unscoped cap or estimated `total` to buy it back.

*Rejected: fetch full rows only for the top-K names by name evidence.* Non-name features
are not bounded by the name's own evidence. `recency` (up to 120), `current_repo` (200),
`branch` (up to 180) and the anchor boosts are added unscaled. For `-a usr`,
`upsert_checkout` ranks #9 at fuzzy 47 + recency 120, and its name ranks 1,004th of the
6,140 matched; any K below that drops it. A sound cut would fetch every name within the
largest possible lift of the 10th score, ≥ 120 + ~40 of scaled features here with no repo
context, against a 10th score of 175 and a best name evidence of 76: it prunes nothing.
And `total` in the output counts every hit after collapse, so a cut changes the JSON
even when the window doesn't.

*Reverses if:* the non-name features become bounded by name evidence (scaled by match
quality like `extent` and `kind`), and `total` is allowed to become an estimate.

### D68 addendum — hits move their rows, the sort moves hits once; two levers measured and left

Same index and query, interleaved against the commit before, load 7–19.

*Adopted.* Scoring went by index instead of building a `Hit` per candidate with seven
cloned strings: each pick takes its row (a row picked twice, a path match that is also a
near miss, is cloned for all but its last pick, as before). `score` 20.1 → 17.1 ms median.
`sort_and_truncate` sorts indices and moves each hit once, where sorting the hits in
place spent its time in memmove: `sort` 6.1 → 4.8 ms. Together `-a usr` 1,137M → 1,089M
instructions, scoped discourse `usr` 445M → 417M. Output identical (the D68 harness),
`make recall` against the commit before: 0 moved, anchored unchanged.

*Measured, left:*
- **Skipping `read_from`'s preferred-checkout lookup when there is none** (`CASE WHEN ?
  IS NULL`): −0.8% of instructions. Dropping both per-row checkout subqueries outright,
  which is wrong with several checkouts, saves 5.6%: the ceiling for any rewrite of them.
- **Not re-fetching a file match's rows that the name fetch already holds.** For `-a usr`,
  1,519 of the 3,612 rows the file fetch reads are already in hand. Skipping them needs
  the file walk to know which names the (possibly capped) name walk took, and changes
  what the file walk's own cap counts.

What remains for `-a usr` is per row and per name: SQLite row fetches ~38% of samples,
the signature scan 11%, ranking every name for the capped walk 10%, scoring 16%
(`fuzzy_value` is computed twice per name, once to rank and once in `score`; sharing it
reaches into `score`'s signature, which D1 and D7 keep).

## D69 — mimalloc declined; tree-sitter 0.26 adopted, 0.27 declined

**Declined**, 2026-11-23. Release builds, fresh DB per run, interleaved A/B, median of
5–9, `/usr/bin/time -l`. The box ran other work at load 13–36, so instructions retired
are the headline and wall is noise.

*mimalloc* (0.1.52, mimalloc v3), as tree-sitter's allocator (`tree_sitter::set_allocator`
at the top of `main`), as Rust's `#[global_allocator]`, and both:

| full `--index` | system malloc | tree-sitter only | global only | both |
|---|---|---|---|---|
| rails instructions | 32.1 G | 29.5 | 31.6 | 28.8 |
| rails user+sys | 3.9 s | 3.7 | 4.3 | 3.7 |
| rails peak footprint | 36 MB | 53 | 45 | 60 |
| discourse instructions | 92.8 G | 84.9 | 91.5 | 83.4 |
| discourse user+sys | 11.8 s | 10.8 | 12.6 | 10.8 |
| discourse peak footprint | 59 MB | 98 | 81 | 85 |

A rerun of both against none (rails n=9, discourse n=7) agreed: instructions −10%,
user+sys −6%, peak footprint +18–25 MB. `MIMALLOC_PURGE_DELAY=0` cut discourse's
footprint only to 81 MB; mimalloc v2 gave the same instructions at 82 MB. Warm search
(rails, n=40 interleaved, min/median ms): `--version` 3.8/4.5 → 4.0/4.6, `Middleware`
flat at 7.3–7.5/8.3, `usr` 26.2/28.4 → 23.9/25.5 with the global allocator, flat with
tree-sitter's only. Binary +129 KB; the C source builds in ~3 s beside the other crates.

That is the malloc share D9 measured, taken: but on a background pass nobody waits on,
for 40% more peak memory, the kind D67 removed. `usr` sits inside the 50 ms budget
either way.

*tree-sitter runtime.* 0.26.13 and 0.27.2 build unchanged against every grammar.
Instructions for a full index, 0.25.10 → 0.26.13 → 0.27.2: rails 32.4 → 32.4 → 31.2 G,
discourse 94.4 → 93.8 → 91.0, react 30.2 → 30.0 → 27.4, next.js 73.4 → 73.5 → 71.9,
tokio 6.2 → 6.2 → 5.9, django 31.3 → 31.3 → 30.0. Symbol rows are identical on rails,
discourse, mastodon, tokio, ripgrep, trekr, django, hugo, gin, excalidraw, next.js,
jest, zod and lodash. react's error-recovered Flow files move: 0.26 adds three real
definitions (`update` in `ReactFiberConfigDOM.js`, two fixture components) and drops
five keyword-named rows (`if`, `return`); 0.27 does the same but also loses five real
object-literal methods in `ReactFlightReplyServer.js` (`start`, `enqueueModel`, `close`,
`error`, `fulfill`) for `for`/`if` rows.

So 0.26 costs the same and 0.27 is 2–10% cheaper but regresses a file. Either reaches
existing indexes only through a JS/TS requeue. Not taken now: the parse work that matters
is on tree-sitter's master after 0.27.2 (about a quarter fewer instructions reported),
and one requeue should carry that.

*Reverses if:* a released runtime carries master's parse work with extraction no worse
than 0.26's (re-run the corpus diff above, then requeue JS/TS as v24 did); for mimalloc,
peak memory stops mattering, or a profile shows a foreground path spending its time in
malloc.

### D69 addendum — 0.26 adopted for what it reads

**Adopted**, 2026-11-23: tree-sitter 0.26.13, schema v31 requeuing TS/JS. The react
diff has a cause worth paying a requeue for: 0.25 fails on a decimal character reference
above U+FFFF in JSX or TSX text (`<span>&#128269;</span>`) and loses every definition
in the file, which is why react's two fixture components were missing. 0.26 reads it;
`fixtures/{javascript,typescript}/search-icon.*` hold the case for the extraction guard.
Re-run on main with Ruby on prism: the 14 corpora identical, react the same 8-row diff as
above. Cost unchanged (the table above). `make recall BASE=main`: 0 of 6,879 queries
lost #1 or the top 10. 0.27 stays declined for
`ReactFlightReplyServer.js`. The release carrying master's parse work is still awaited.

## D70 — Ruby is extracted by prism

**Adopted**, 2026-11-23. `src/lang/ruby/prism.rs` on `ruby-prism` 2.1; the Tree-sitter
walk stays as a test-only oracle (`src/lang/ruby/tree_sitter.rs`, `tree-sitter-ruby` a
dev-dependency). Schema v30 requeues Ruby files.

D9 found the parser is the cost of indexing; for Ruby that was Tree-sitter's parse of
every method body only to skip it. Prism, Ruby's own parser, builds a tree a walk can
skip through for a fraction of the instructions.

*Measured.* Release builds, fresh DB per run, interleaved A/B, 3 rounds, `/usr/bin/time
-l`, load 6–9.5 on 8 cores (wall is noisy; instructions and user time are the headline):

| full `--index` | Tree-sitter | prism |
|---|---|---|
| rails instructions | 32.4–32.7 G | 7.7 G |
| rails user | 3.2–3.5 s | 0.60 s |
| rails wall (median) | 0.72 s | 0.38 s |
| rails peak RSS | 60 MB | 54 MB |
| discourse instructions | 94.0–95.2 G | 30.0 G |
| discourse user | 9.4–9.8 s | 2.5–2.7 s |
| discourse wall (median) | 1.79 s | 0.92 s |
| discourse peak RSS | 94–111 MB | 90–91 MB |

What discourse still spends is mostly not parsing (walk, hashing, SQLite). The binary is
1.6 MB smaller (14.1 → 12.5 MB release). A cold first answer is unchanged — the
profile's `first answer` phase, rails `Middleware`, ~121 ms → 126–144 ms; discourse
`Guardian` 0.25–0.28 s → 0.27–0.39 s to exit — but on rails the process now exits later
(0.15 s → 0.22–0.44 s): the search's usage write after the answer waits on its own warm,
which with the faster parse gets through most of the repo before it lets go. That is the
cold path's to fix, not the parser's. `make recall BASE=main`: 0 sources up or down
over 6,879 queries, top 10 unchanged in all of them; the corpora indexed in 8 s, from 16.

*Parity.* The walk keeps the Tree-sitter walk's shape — one frame per node carrying the
access section, the class side and `module_function`, a bare marker flipping the frame
it sits in. On every file prism parses cleanly the two must agree, row for row: the
fixture test enforces it, and `make ruby-parity DIR=<checkout>` checks a corpus. 0
differences on rails (3,479 files, 56,954 symbols) and discourse (11,206 files, 60,248
symbols), nor on rubocop, prism, mastodon, graphql, hexapdf, faker, dd-trace-rb, spoom,
rspec-core, webmock and rack. The differences that remain are Tree-sitter misreading
valid Ruby: 6 of ruby's 7,834 files (`def self` read as `def self.` across a newline, an
uppercase setter `def XMLDocument=`, a TRICK entry, and three files whose parse fell
into an error and dropped every later method's parent) and one of sidekiq's
(`alias_method :☠`); and Tree-sitter reads `ÜBER = 1` as a local, where Ruby reads a
constant.

*Error tolerance.* A file mid-edit is normal for a tool that reindexes on save. Cutting
real files short, Tree-sitter kept 5–14% of the definitions above the cut (an unclosed
class became one flat error and its methods lost their parent); prism kept 99.7–100%.
`fixtures/ruby/truncated.rb` pins the gain. Other edits trade: see the second addendum.

*Build.* `ruby-prism-sys` compiles its vendored C with `cc`, as `rusqlite` and the
grammars already do; `bindgen` is optional and off, so `cargo install` needs neither
Ruby nor libclang. CI builds it on Linux.

*Rejected.*

- **An in-house extractor** (a hand-written scanner for `class`/`module`/`def` and the
  macros): its ceiling over prism is at most 1.3×, since prism's parse is already a small
  share of the pass, and it would carry the upkeep the TypeScript import scanner shows —
  every syntax corner (heredocs, `%`-literals, endless defs, `=begin`) found one bug at a
  time, against a parser Ruby itself ships and keeps current.
- **Tree-sitter without method bodies**: even with a perfect oracle blanking every def
  body before the parse, Tree-sitter saved only 26% — it still lexes the blanked bytes
  and builds the rest of the tree.
- **lib-ruby-parser**: Ruby 3.1 syntax only, 4–7× slower than prism, and it errors on 8
  rails files.

*Reverses if:* prism's Rust bindings stop tracking Ruby releases, or its build grows a
requirement (`bindgen`, a Ruby install) that `cargo install` can't meet.

### D70 addendum — literal names read as Ruby reads them

The port first copied the Tree-sitter walk's reading of a macro's literal argument, so the
two extracted alike. That reading was the grammar's, not Ruby's, and is gone:

- **A string names its content.** `attr_reader %q(x)` defined `%q(x)` and `"a\tb"` kept
  its backslash: the walk trimmed quotes off the source. It now takes the decoded value.
- **An interpolated name is skipped.** `define_method("get_#{k}")` defined `get_#{k}`, a
  name no call can spell. It now defines nothing, as `define_method(name)` already did —
  a computed name isn't guessed. rails loses 64 of these, discourse 34.
- **Every static symbol is a name.** `attr_reader :"ready?"`, `%s(x)` and `:☠` defined
  nothing (the grammar's `simple_symbol` is plain ASCII), and `alias :"a b" c` kept its
  quotes. rails gains 2.

These rode the unreleased v30 requeue. The parity test now names its intended differences
(`Intended` in `src/lang/ruby/parity.rs`): a non-ASCII constant, string content,
interpolated names, symbol names, and what follows the oracle's own parse error. Each rule
is narrow, a difference no rule explains fails, and a rule no fixture exercises fails too.
`make ruby-parity`: rails and discourse differ only by those rules; ruby's one remaining
file is `def XMLDocument=` (an uppercase setter the grammar reads as a getter, with no
error node to excuse what follows).

`make recall BASE=main`: 36 sources up, 4 down. The only losses (one #1, three top 10)
are queries whose recorded source is `skip_#{callback}_action`, one of the interpolated
names now gone; the query set inherited it from the old extraction.

Kept, as not clearly wrong or never seen: a bare marker inside `if`/`begin` applies to
that branch only (Ruby's applies after it, when the branch runs); `module_function` then
`private def x` gives `x` a private singleton (Ruby: a public module copy, a private
instance one); `private()` with empty parens doesn't flip the section (Ruby's does; no
corpus spells it).

### D70 addendum — what a file mid-edit costs, and names Ruby's way

A pre-release hunt mutated 721 discourse files (a token cut, a line deleted, a keyword or
opener inserted) and compared extraction by kind and name against the Tree-sitter oracle
(`make ruby-parity` tallies this for every file with a syntax error). Prism's recovery
traded: it lost 283 definitions in 42 files and gained 337 in 180, and in 12 files it
emitted names that were spans of source. The walk now reads recovery for what it is:

- **A half-typed name names nothing.** A bare `class` took the next line's whole `def`
  as its name, hiding the def: a class or module is named only when its leaf is a
  constant (a scope computed at runtime, `self.class::Foo`, files it under the enclosing
  name), else its path is walked in place. No symbol of any kind is emitted with an empty
  name or one holding whitespace or `:` (`target:` from recovery; also `alias :"a b" c`
  and route-shaped `scope "/:id"`, 5 each in rails and discourse) — none a query spells.
- **A file is broken when recovery left a construct open**: a class, module, def or
  block without its closer, or a stand-in for a missing piece. Any prism error is not
  enough: an escape the declared encoding rejects, or a keyword argument in an index
  assignment, leaves the structure whole (ruby's test_call.rb had gained 108 nested
  defs when every error counted).
- **In a broken file, a `def` whose name is on a later line than `def` is no
  definition.** Its "name" is the next word (`end`, `require`) and its body swallowed
  the rest of the file: upload.rb with `private def` typed at the top kept 1 definition
  of 89. Its parts are walked in place. In a file that parses whole, `def\n  foo` is
  valid Ruby and read so.
- **In a broken file, def bodies are walked.** An opener left unclosed shifts every
  `end` after it, landing the defs below in a def's body. Walking every body of clean
  discourse would add 67 symbols in 11,206 files, so the noise is small. A marker in a
  walked body sets the section within that body, since a missing `end` can push a
  class's own `private` there; inside a block or lambda in a body, an access call is
  runtime metaprogramming (`base.class_eval { private :x }`) and sets none. A class,
  module or `class << self` nested in a body starts sections of its own.

Together: 95 lost in 30 files, 828 gained in 177, no file losing more than before. An
unterminated string still swallows the rest of its file; nothing sound recovers that.

Two names follow Ruby rather than the source: `def ~@` and `def !@` are `~` and `!`
(prism's name; `-@` and `+@` keep theirs). And prism parses with its encoding locked to
UTF-8, the text rq read, whatever a magic comment declares — a `# encoding: shift_jis`
comment had split identifiers mid-character. A constant path's name is its parts:
Ruby allows whitespace around `::` (`class Foo::\n  Bar`), which had reached parent
names. And `def obj.x`, `def @ivar.x` or `def (expr).x` defines `x` on that object
alone: it is a singleton method with no parent, not one of the enclosing class (rails 38
rows, discourse 3), so `rq database_configuration` finds discourse's
`def config.database_configuration`. Only `self` (parenthesized or not) and a constant
receiver make a class method.

The parity test's rules gained the runtime scope, unspellable names, unary operator
names, foreign receivers and spaced paths. `make ruby-parity`: rails differs only by
intended rules (64 interpolated, 38 foreign receiver, 5 unspellable, 2 symbol, 1 runtime
scope, 1 operator), discourse likewise (34, 3, 5).
`make recall BASE=main`: top 10 unchanged in all 6,873 queries; one source moves within it.

### D70 addendum — prism 2.3, without a requeue

2026-12-29. 2.1 and 2.3 store the same 207,714 Ruby rows for rails, discourse, mastodon,
ruby, rubocop and graphql. Of 2,100 files from the first three broken at random (a line cut,
deleted, or a stray opener added), one differs: 2.3 finds 13 fewer definitions in it. An
invalid receiver (`def(target:primary).hello`) now names its method. Cold `--index` costs the
same: medians of 7 on discourse 1.27 to 1.20 s and 44 to 41 MB at peak, on macOS; Linux not
measured. trekr's peak had grown with the same move.

The golden moved for that one line, and the schema did not: only files that don't parse can
differ, and the next edit reads them again. A requeue would re-read every Ruby file to change
almost none.

## D71 — `Foo.new` is Foo's: its own constructor, or the class it names in full

**Adopted**, 2026-11-23. Testers and hunters on complete indexes: discourse `TopicQuery.new`
→ `new_results` though `TopicQuery#initialize` exists; rails `ConnectionPool.new` →
`new_connection`; discourse `Topic.new` → `DiscourseDev::Topic#initialize`, never the
model, which inherits its constructor; mastodon `Account.new` → `Account::Field#initialize`.
Four causes, each fixed where it lives, none of them a ranking weight:

- *The relevance gate dropped the constructor.* The scorer gives Foo's constructor the
  literal `constructor` feature (1000), but the CLI's gate counted only `exact` and
  `prefix` as strong, so beside any `new_*` method of Foo's (a `prefix`) it was cut. The
  gate now counts `constructor` too. This was the whole of `TopicQuery.new`,
  `PostCreator.new` and `ConnectionPool.new`.
- *A path stood in for the owner.* `path_scope` reads scopes a language records no parent
  for (a Go package, a Python module), and a constructor took that route: a sibling class's
  `initialize` in `widget_fetcher.rb` answered `WidgetFetcher.new`, `Account::Field`'s in
  `app/models/account/field.rb` answered `Account.new`. A constructor's owner is always its
  recorded parent, so the path may hold the outer scopes but the innermost must be the
  parent. Literal `new` (Rust's, a Ruby `def self.new`) keeps `path_scope`: a free `fn new`
  in a module file is called as `module::new`.
- *A class ending in Foo outranked Foo.* A qualifier matches a parent by its innermost
  segments, so `Dev::Topic#initialize` answers `Topic.new` and the inherited-constructor
  fallback (`constructor_owner`) never ran. Now, when no hit is the constructor (or a `new`)
  of the class the query names in full, that class answers in place of other classes'
  constructors. Names compare as written: `WebhookEvent` does not name `WebHookEvent`. A
  test, generated or example class never displaces a constructor outside them, as the test
  penalty says everywhere: without that, 18 more rails rows changed, test models
  (`activerecord/test/models`' `Column`, `Engine`, `Entry`, `Event`, …) taking the call
  from the real constructor. With
  no constructor anywhere, any class named Foo answers, ranked by the owner search, as
  before.
- *The fallback cut its candidates at `--limit`.* The owner search ranked a module or a
  prefix above the class and the window lost it; both searches behind a constructor call
  now read every hit and cut after choosing.

*Why not a ranking feature.* An "owner named in full" bonus would compare a class row
against a constructor row, whose `extent` and `kind` describe different things (a class
body is longer than any `initialize`), so its size would be set by that noise, and it would
reach every qualified query, which the recall set barely asks in Ruby. D43 and D49 sized
the unqualified version of this; a constructor call is the one place the question is
"which class", and the answer is a precedence the scope gate already uses (a parent over a
path, a scope's own directory over its subdirectories).

*Screen.* `Name.new` for every class name in rails (5,266), discourse (7,823) and mastodon
(1,744), top 1, against 0.61.2: 533 of 14,833 change. 66 were misses
(`scope_not_found`) that now answer a class; 396 go from a method (another class's
constructor, a `new_*`) to a class, and the rest are mostly a `NEW_*` constant or a
`new*` field giving way to the class or its constructor (`Draft::NEW_TOPIC` → `class
Draft`, `new_topic?` → `PostCreator#initialize`, `Address#initialize` → `class
Customer`). Read every row:

- The rest that move between two wrong answers are names that aren't a class's leaf alone:
  modules and directories (`Discourse.new`, `Cache.new`, `MySQL.new`, `Support.new`,
  `Testing.new`). Base answered some nested class's constructor through the path; now
  that's gone, the typo retry answers, at typo confidence.
- Six classes define both `def self.new` and `initialize` (`Relation`, `CollectionProxy`,
  `TimeZone`, `Scope`, `RedisCacheStore`, `DeprecatedConstantProxy`). Both score 1000 and
  `extent` picks one; base always showed `self.new` because the gate hid `initialize`.
- Reopened builtins now answer their own `.new`: `Time.new`, `DateTime.new`, `Float.new`,
  `File.new`, `Object.new` → the top-level core extension over `ActiveModel::Type::Time`
  and the like. That is the reading D43 stops short of for a bare `Time`, but `Time.new`
  asks for Ruby's `Time`.
- Cross-language: a JS class with no `constructor` named in full (`Chat`, `Script`) takes
  the call from a nested Ruby constructor. Neither is more canonical; D43 accepted the same.

*Recall.* `make recall BASE=main`: sources unchanged (0 up, 0 down, 6,815 same), lost #1
0, lost top 10 0. The top 10 changed in two hand-picked queries, both the fix:
`Topic.new` (above) and rails `Base.new` (`new_tagged_logger` → the `Base#initialize`s of
`ActionView`, `ActionMailer`, `ActionCable::Channel`). Six regress cases added
(`TopicQuery.new`, `PostCreator.new`, `Topic.new`, `User.new`, `ConnectionPool.new`, and
`Column.new` for the test-path rule): main 55 of 63, new 60 of 63, the three misses the
existing ones.

*Addendum, 2026-11-23: re-hunt.* Three faults, each a fix to the rule above, not a new
one:

- *A leftover counted as a constructor.* "Did the constructor search answer" was any hit
  above zero, so a fuzzy match inside Foo's path or a nested owner's `new_*` kept the class
  out: `Finder.new` answered a test method at 0.30, `Sidebar.new` a `NEW_*` constant. Only
  a hit carrying `constructor` or `exact` (a literal `new`) counts now.
- *The filters dropped the answer the swap left.* `--kind`, `--lang` and PATH apply after
  the search, so `rq Topic.new lib/` and `rq -k method Topic.new` swapped
  `DiscourseDev::Topic#initialize` for the class and then filtered the class out (exit 1).
  The search reads the same filter (`Context::filter`) and a class it drops doesn't stand
  in.
- *`Foo::new` and `Foo#new` skipped the swap.* The scorer and the live scan already read
  them as constructor calls; the indexed search returned before the swap unless the query
  held a `.`. Every scope separator reaches it now; only `.` goes on to the wildcard retry.

Lowercase `topic.new` still doesn't name `Topic` in full, since names compare as written;
it answers the constructors, as before D71.

Discourse screen against main (848afee): 21 of 7,823 `Name.new` change, all from the
first fault: a nested owner's `new_*` method, field or constant gives way to the class
(`ChangeDisplayName.new` → `Jobs::ChangeDisplayName`, `SpamScanner.new` →
`DiscourseAi::AiModeration::SpamScanner`, plus `Finder`, `Sidebar`, `Support`). Five keep the
same class at 0.75 (flagged `constructor_owner`) where it was a 0.9 prefix match, and
same-named classes now read 0.38–0.42, the tie they are. `make recall BASE=main`: unchanged
(0 up, 0 down, top 10 changed in 0 of 6,873, Rust `Owner::new` queries included); regress
60 of 63 both.

*Known gap.* The class-in-full choice is made within one result set. An untracked dir's
live scan is ranked apart from the index and merged after (D59), so a `class Topic`
beside you, standing in for `Topic.new` (`constructor_owner`), still loses to an indexed
`DiscourseDev::Topic#initialize`: the scope gate keeps the hit whose parent matched. The
same holds under `-a`. Fixing it means making the constructor choice over the merged set.

*Reverses if:* rq tracks inheritance, so an inherited constructor can be answered as the
superclass's `initialize` rather than the class standing in for it.

## D72 — Globs are unanchored substring matches; an edge `*` only steers ranking

**Adopted**, 2026-11-23. `rq '*Error'` ranked `ErrorLog` above `FooError`: a literal at a
name's very start earns +20 in `wildcard_score` (`src/search/score.rs`), and a leading `*`
didn't suppress it.

*Matching stays unanchored.* One matcher, `glob_positions`, serves the index probe
(`Probe::accepts`) and the scorer, and treats a pattern as starred at both ends, so `Act*`
and `Act` match the same names. Shell anchoring (`Act*` must start with `Act`, `*Error` end
with `Error`) was declined: the recall set's 830 `glob` queries are `first3*last3`
(`tes*lim` for `test_float_limits`), the way people abbreviate, and only 133 of their
sources match anchored at both ends; the other 697 would find nothing.

*The rule.* The edge bonus goes to the start, or, when the pattern opens with `*`, to the
end (the pattern can match ending on the name's last character, even when its leftmost
match lands earlier: `*Error` in `ErrorOnError`); `*foo*` earns neither. `*Error` asks
for something before `Error`, so `FooError` gains 20 and `ErrorLog` loses it. The bonus
stays inside the `wildcard` feature, as the start bonus always was.

*Why not symmetric.* Rewarding an unstarred end too (`tes*lim` preferring a name ending in
`lim`) moved recall: #1 flat (25 up, 40 down), glob top 10 82.7 → 82.8%, but four glob #1s
lost to a name that happened to end in the tail (`cha*ser` → `ChatChannelComposer` over
`ChannelSerializer`, `set*ter` → `set_after` over `set_line_term`). A pattern's tail is
usually a word's prefix, not the name's end; its head is the name's start.

*Recall.* `make recall BASE=main`: 0 up, 0 down, 6,815 unchanged; lost #1 0, lost top 10 0;
the glob row 56.4% / 82.7% both sides. The set has no leading-`*` query, so the change is
invisible to it by construction; the fixture tests in `src/tests/fuzzy_ranking.rs` hold the
order. On ripgrep, `*Error` went from `ErrorKind` ×2 first to `Error` ×3, `SinkError`,
`ConfigError`, then `ErrorKind`.

*Reverses if:* glob queries in real use turn out to mean shell anchoring (a tail meant as
the name's end), at which point the end bonus extends to unstarred ends.

## D73 — `--show a,b` reads several definitions; the names are comma-separated

*What.* `--show` splits its query on commas and answers each name in turn, as a batch over
one session: the index is brought up to date once, each NDJSON row carries its `query`, and
the exit code is a batch's (0 if any matched).

*Why.* Reading a few function bodies from a known file is a common thing an agent does, and
one name per call sent it to `rg -n "fn a|fn b" -A20` instead, which guesses where each body
ends.

*Why commas.* A word after the query is always a PATH, and one that doesn't exist is an
error, not a filter. Taking `--show a b FILE` would mean deciding by what's on disk whether
`b` is a name, so a mistyped path would become a lookup. No language rq reads has a comma in
a name.

*Why `--json` is refused.* It is one document, and `--show`'s is one object. NDJSON is how
rq already frames several answers.

*Reverses if:* callers keep typing names separated by spaces, seen as exit 66 on `--show`.

## D74 — A performance pass: jemalloc, a smaller page cache, a parallel walk

**Adopted**, 2026-12-28. Release builds, a fresh store per index, interleaved with the
build before, medians of 3–5, `/usr/bin/time -l`, load 10–14.

| | instructions | peak footprint | wall |
| --- | ---: | ---: | ---: |
| full index, rails | −7% | 44 → 31 MB | 0.38 → 0.34 s |
| full index, discourse | −6% | 63 → 40 | 1.01 → 0.94 |
| full index, django | −7% | 32 → 41 | 0.80 → 0.76 |
| full index, next.js | −7% | 86 → 69 | 2.55 → 2.16 |
| unchanged index, discourse | −7% | 13 → 17 | 0.23 → 0.12 |
| unchanged index, next.js | −28% | 18 → 21 | 0.75 → 0.24 |
| `usr`, discourse | −9% | 21 → 13 | flat |
| `--version` | +10% (2M) | 1.3 → 2.0 | flat |

django's peak before ranged 32–38 MB between runs, after 37–41. Every file and symbol row
is identical on discourse and django, and 450 queries over django's index (names, their
prefixes and vowel-dropped forms) answered byte for byte alike.

*jemalloc* is the global allocator and tree-sitter's, set to return freed pages at once
(`dirty_decay_ms:0`), as trekr's DEC-924. D69 declined mimalloc for 40% more peak memory;
this takes part of the same instructions and lowers most peaks. One arena, not trekr's
four: the same speed, and django's peak 9 MB lower. Turning thread caches off cost
2–10% more instructions than the system allocator. SQLite stays on the system allocator:
moving it saved 1–3 MB of peak for sixty lines of unsafe code. macOS only; Linux is
unmeasured.

*The page cache* is 4 MB, not 16. Reads go through the mapping (D8), so it holds mostly a
pass's dirty pages. Indexing next.js into a 100 MB store: peak 77 → 61 MB, instructions
flat; 2 MB cost 2% more for 1 MB less. Searches did not move.

*An explicit index walks in parallel.* The serial walk was four fifths of an unchanged
index (`rg --files -j1` on discourse: 0.41 s; `-j8`: 0.10). A walk that panics closes its
channel as a finished one does, so the reader joins it: the pass would otherwise forget
every file it never saw.

*The writer.* With Ruby on prism, discourse's single writer is busy for nearly all of the
walk+parse+write phase, so its cost is the pass's. `INSERT … RETURNING` made SQLite keep a
statement journal for each file (7% of the writer's samples); the row id comes from the
connection instead. The name index's rebuild reads names file by file and dedupes in
memory, half the cost of `DISTINCT` over an index in another order than the rows.

*Measured, left:* a checkpoint every 16 or 64 MB instead of 4 — instructions 0 to +2%, no
wall gain that showed.

*Reverses if* Linux measures the other way on footprint or instructions, or a platform rq
ships to can't build jemalloc.

## D75 — Every word for a callable is one filter

**Adopted**, 2026-12-29. `method`, `function`, `fn`, `func` and `def`, and `-k m` and
`-k f`, each select both kinds. Languages draw the line in different places and declare
both sides with one keyword: a Rust method starts with `fn`, and Ruby has no functions, so
`rq fn` could never answer there. The miss read as "not defined".

The filter lost little. Names that are both a method and a function: none of mastodon's
5,045, 1 of rails' 12,513, 0.8% of django's, 2.4% of rq's, 5.4% of trekr's (names with a
vowel, 0.62.2). The `kind` field in the output still tells them apart.

*Rejected:* saying in the miss that a method exists — a second command for an answer
already in hand.

*Reverses if:* a caller needs only one of the two and can't filter the output.

## D76 — An owner typed in full beats one that only ends in it

**Adopted**, 2026-12-29. `Account#local?` in mastodon tied at 1391 between `Account`'s
method and three stub classes' inside migrations (`FixAccountsUniqueIndex::Account`), since
`parent` rewards any owner that ends in the scope typed. Path order put the right one first.

*The rule* is D43's for a named scope. A member whose owner is the whole scope typed earns
`top_level` when a same-named member's owner only ends in that scope. It is relative to
the results, so a language that records no module as a parent is unaffected.

*Sizing.* Every owner and name in mastodon, discourse, rails, django and rq that is
both whole and a tail, outside tests: 138 queries, nearly all Ruby. Which one is #1:

| bonus | whole owner first |
|---|---|
| 0 (main) | 97 |
| 10 | 119 |
| 20 | 123 |
| **40** | **134** |
| 120 | 134 |
| 200 | 138 |

The four that 40 leaves are discourse's JavaScript model fields, which `field` holds below
a Ruby method of a nested class. Lifting them would let a field outrank a method.

*Recall* (`make recall BASE=main --anchored`): 0 sources up or down, no lost #1 or top 10,
anchored unchanged, regress 60 of 63 both sides. The set's qualified queries are Rust, so
it shows no harm and cannot show the gain.

*Amended the same day (after 0.63.0):* a hunt found the bonus lost to an edit and beat an
anchor. Recency adds up to 120 and a branch edit 180, so with only `admin/account.rb`
edited, `Account#open?` and `--show Account` gave `Admin`'s. And asked from inside
`module Admin`, where Ruby reads `Account` as `Admin::Account`, the top-level one came
first. Now:

- The definition named in full also makes up the difference in recency and branch between
  it and the most recently edited of the others. A bigger constant would have moved the
  answers with nothing edited, which the table above settled. Only where the language
  records whole namespaces (Ruby): elsewhere "in full" is often a module nobody recorded.
- The bonus goes to the innermost definition whose scope is open around the anchor, the
  top-level one when none is. `class Admin::Report` opens no `Admin`, as in Ruby.
- A live scan settles this too, and a scan merged with the index settles it over both.

On the hunt's anchored pairs, scored by Ruby's lexical lookup (the nested set is redrawn
each run, so its counts move by a few):

| meant | 0.62.2 | 0.63.0 | now |
|---|---|---|---|
| the nested owner (94) | 39 | 16 | 94 |
| the top-level owner (96) | 44 | 90 | 90 |

*Reverses if:* callers are seen typing the tail of an owner to mean the nested one while a
whole one exists.

## D77 — `--show` prints a few good matches, not only one clear one

**Adopted**, 2026-12-29. `--show` printed a body only at confidence 0.85, so two good
matches meant a list and a second call. On names defined more than once it listed 87% of
the time.

*The rule* (`to_show`). Confidence 0.85 still prints the top match alone. Short of
that, take every match the top one doesn't clearly beat. If all are exact, they print
together when there are at most 10 and they fit in 100 lines. "Clearly beat" is the same 0.85, read
pairwise, or the query naming the top one in full and the other only by its tail (D43,
D76). Anything else is the list, so one of several is never printed as if it were alone.

*Measured* on names drawn from mastodon, discourse, rails, django and rq, the rule set
on half and reported on the other half:

| held-out names | | one | several | list |
|---|---|---|---|---|
| any name (1,000) | before | 808 | | 192 |
| | after | 810 | 156 | 34 |
| defined more than once (906) | before | 116 | | 790 |
| | after | 130 | 648 | 128 |
| `Owner#name` (1,000) | before | 972 | | 28 |
| | after | 972 | 28 | 0 |

No name that printed alone before stopped doing so. For the ambiguous names that now
print, output goes from a median 421 characters to 629, and at p99 from 1,556 to 3,880.
`--show` takes the same time (median 9.6 → 9.4 ms over 12 queries).

*Newly printed winners, read by hand.* All 203 from a sample of names defined more than
once in 12 Rails apps the rule was not set on: 6 wrong (3%), five of them a migration's
top-level class over the product's nested one (`CreateTicket`; D79), one a cucumber helper
module. 9 more are arguable, mostly a generator's template app. An earlier 48 had 3
wrong, from sample and benchmark code (D78). Each says on stderr how many it left out.

*The cap is lines, not a count.* Of 997 names that list today in the design half, a cap
of 3 definitions leaves 341 listed, 5 leaves 206 and `--limit`'s 10 leaves 152, all at 100
lines. The mean printed grows from 21 lines to 24. A count adds a constant and saves
almost nothing.

*"Named in full" is a language's to say.* A plugin says whether its parents are whole
namespaces (`records_namespaces`); only Ruby's are. Without it, every one of the ten
non-Ruby winners read was wrong or a coin flip: tokio's `SendError` took mpsc's over
broadcast's because one `mod error` is a file and the other inline, and a JavaScript
`Parser` beat a Ruby one for having no namespace to record.

*A limit the caller types* (`first_exact`) asks for a number, so neither test applies:
`-l 2` prints the first two exact matches, `-l 0` all, however long. "Exact" is the name
as typed: `Account` skips `account` methods, `account` takes both. With no exact match the
rule above decides. 0.45.0 fixed `rq initialize --show -l 1` printing one body of 1,138
with nothing said; it prints one again, now with the other 1,137 disclosed on stderr and
as `not_shown`.

*Rejected:*
- **Migrations as secondary code, as tests are.** Superseded by D79. The evidence here was
  six of 2,906 queries whose outcome changed between one, several and a list, and
  mastodon's stubs, which owners named in full settle. It counted outcomes and not
  winners, and missed what the reading above shows: five of the six wrong winners.
- **An exact match that is weak, over close prefixes.** Django's `year` printed a one-line
  field. The list stays.
- **`--open` and `--web`** still act on the top match, prompting at a terminal.

*Reverses if:* agents are seen reading past the bodies to search again (then the budget is
too big), or a wrong winner is taken for the answer despite the note.

## D78 — Benchmark, sample and integration trees take the test penalty

**Adopted**, 2026-12-29. Reading `--show`'s winners (D77): a benchmark's top-level `Vec`
beat irb's nested one, and a sample app's `Health` the library's.

*The rule.* `bench`, `benches`, `benchmark`, `benchmarks`, `sample` and `samples` are
`example_path` directories, as D29's are, and `integration` a `test_path` one. Libraries
give their own code these names too (`lib/benchmark/`), so they count only beside the
source: not under `lib`, `src` or `app`, nor under a directory that is a test or example
tree already, whose own name then still decides what the anchor's tree is (D60).

*Measured* (`make recall BASE=main --anchored`): 9 sources up, 0 down, no lost #1 or top
10; anchored, 0 lost. Asked without an anchor, 12 fewer of the 908 import sites come
first (493 → 481): the sites in these trees are next.js's and zod's benches importing
their own files, which is what `--anchor` is for.

*Left out:* `tool/` and `script/`. Discourse's AI tools and automation scripts are product
code, and Ruby's `tool/` is not; the name doesn't say.

*Amended the same day (after 0.63.0).* The rule above shipped in 0.63.0 and was too strong
and too broad. A flat 400 crosses the gap to a prefix match, so an exact name that lives
only in these trees lost to a longer one: `load_cert` to `load_cert_chain`, `Router` to
`RouterTracing`, `ADD_WARDEN` to `ADD_WARDEN_WARNING`. And Go's `internal/integration/` and
`pkg/sample/`, Python's `shop/integration/` and a `packages/integration/` are product code:
there `--show Gateway` printed a `gateway` function alone. The recall set could see neither,
since it leaves out names defined only in benches.

Now these trees are `support_path` code. A definition there gives up 200, plus what recency
and branch gave it, only when the results hold a definition of the same name outside
secondary code; otherwise nothing. Settling exact against exact is all the evidence ever
asked for. `sample`, `samples` and `integration` count only at the root of the repo; the
bench names as before. An anchor in one counts the whole tree, not one level of it.

0.63.0's own wins hold (`Vec`, `Health`). Of the hunt's 11,243 queries over 18 repos, 0.63.0
and this put a different definition first in 75, nearly all an exact name in a bench back
over a longer, differently spelled or test one.

*Rejected:* giving way to any match that answers the words as well, whatever its name. It
put 129 recall sources up and 14 down, but lost a #1 (`cre*upl`: a glob fits `create_upload`
as well as `CreateUserUploads`), and dropped a migration's `decrypt` below a `Decrypt` type.

*Reverses if:* a project keeps its product under one of these names at the top level.

## D79 — A migration gives way to the product's definition of the same name

**Adopted**, 2026-12-29. Supersedes D77's rejection. A migration is named for what it does,
at the top level, so `class CreateTicket < ActiveRecord::Migration` beat
`Service::AI::Tool::CreateTicket`, and a migration's stub `Account` followed the model.
Read by hand, migrations were five of `--show`'s six wrong single winners (D77).

*The rule.* A numbered file directly in a directory whose name contains `migrat` is
`support_path` code (D78). The number is what makes it one: Rails, Django, Knex and Hanami
all load migrations by it, and code *about* migrations never has it
(`active_record/migration/`, `django/db/migrations/`, discourse's `migrations/` tooling).
So the directory needs no exceptions, and `src/app/shop/migrations/` counts too.

*Giving way only to the same name* is what keeps a migration findable by its own. The test
penalty (400) on 4,460 names defined only in migrations lost 90 of their #1s, `CreateUsers`
to `CreateUsersControllerPatch` among them; a flat 200 lost 24. This loses none.

*Measured.* Every name defined both in a migration and in product code, and up to 1,500 a
repo defined only in migrations. The rule was set on zammad, openproject, redmine, mastodon,
discourse and saleor; held out were 13 Rails apps and netbox, zulip, wagtail and
readthedocs:

| | names | migration #1 before | after |
|---|---|---|---|
| both, design | 256 | 76 | 0 |
| both, held out | 325 | 109 | 0 |
| only in migrations, design | 4,460 | 4,457 | 4,457 |
| only in migrations, held out | 5,919 | 5,919 | 5,919 |

`--show` on the 325: one body for 43 → 178, several 200 → 86, the list 82 → 61. The 110
held-out winners that changed, read by hand: 94 are the product's definition, 16 no better
or worse than before (`up`, `down` and `change`; another copy in a data script or a
generator's template), none worse.

Held out means unread results: directory listings that included nine of these apps suggested
the `migrat` test, and one result, spree's `decrypt`, helped show it should be the same name.

*Recall* (`make recall BASE=main --anchored` against 0.63.0, with D76's and D78's amendments):
1 source up, 8 down, no lost #1 or top 10; 5,158 first on both sides; regress 60 of 63 both.
Anchored: 1 up, 0 down of 1,585.

*Its own copy doesn't fold.* Repeat declarations of one nested name are one result, kept
where it ranks best. A migration reopening `Billing::Account` would fold into the product's,
and a search narrowed to `db/migrate` would then find nothing. Support code folds only with
its own.

*Left out:* helpers in a migration directory, which have no number. OpenProject's
`db/migrate/tables/announcements.rb` still wins `Announcements`; 45 of its 101 such names
do, and one name in the other three repos checked. Counting all of `db/migrate/` would fix
them at the cost of a second rule for one repo. Also Alembic's `versions/` (hashes), and
data scripts outside a migration directory (forem's `lib/data_update_scripts/`).

*Reverses if:* a project numbers product files in such a directory.

## D80 — `--show` prints only from the content it ranked, then leaves by the list's exit

**Adopted**, 2026-12-29. A search revalidates its top hits and ranks again once, which was
enough while `--show` printed only the first. Printing several from a full ranking (D77),
it printed what had moved up unchecked: wrong lines after an edit, a bare heading after a
delete.

*The rule.* Check the files of what would print, pick again, and stop when every pick is
from a checked file. Each change found has the next round look further down the
ranking (64, 256, …), and a round that finds none is the last. A round's files are refreshed
with one walk and one write. With 3,000 of 4,000 matches renamed, `-l 1` takes about a
second; one file at a time took 29.

*The list, `--open` and `--web`* go by the same rounds, with the first `--limit` rows
where `--show` has its picks. Those searches rank everything, not the window: a round can
only look ahead in what was ranked, and the index still ranks what a deleted file held, so
`-l 1` with its top two deleted found nothing. The runner-up is checked whatever the limit,
since confidence is measured against it. When another writer holds the index, a row
that moves up is only looked for on disk. On an unchanged tree there is one search and no
further `stat`: every row in the window was checked by the first look, bar those a filter
let up into it. A filtered search's first look takes in 200 of the ranking, since what it
keeps may be anywhere there: an edited file below the window is read in, not missed.

*What may print.* A row carries the hash of the content its lines count in, from the
`files` row the search joins anyway, and its signature and body are filled only from bytes
with that hash. "Checked" isn't enough: another rq, or the warm child, can index a new
branch between this process's search and its check, and the file then reads as unchanged
against rows that are already old. That printed wrong lines in 18 of 60 switches. On a
mismatch the index forgets the file's mtime, since an edit can keep it (`tar x`,
`rsync -t`), so the file is read again and the search reruns; the third time it is left out,
and at once when another writer holds the index. `store.data_version()` would have said
that something was written, but not a file the index no longer follows (ignored since, or
now a symlink), nor an edit between the check and the read.

*An mtime taken mid-write.* A file rewritten in place is empty for a moment, and on APFS
can keep that moment's mtime once whole, so the empty read passed for current until the
next edit. The stat comes before the read, and a file empty and written in the last 100 ms
isn't taken in: what the index holds stands, so the next search finds it and looks again. A
file written in several chunks can be caught partway the same way; that isn't covered,
since distrusting every fresh mtime made each edit read as not indexed yet. The price: a
file emptied on purpose still answers in the list for those 100 ms.

*What is no answer.* A row whose file an index pass wouldn't hold as it is now: deleted, no
longer a regular file (a directory, a symlink), or ignored and edited. It's left out in
every mode, at the first look too, so the next match answers, or a miss does. A file that
is ignored but unchanged still answers: what it says is on disk. One that can't be read,
or sits in a directory that can't be listed, stays in the list, since nothing is known of it.

*What `not_shown` promises.* Files that no longer exist aren't counted, which costs a
`stat` for each file left out, up to 300: on discourse's `initialize` all of them took
`-l 1` from 17 to 23 ms. Past that the count is the index's. A definition renamed or added in a file that wasn't
printed is counted as the index has it: reading every one would make `-l 1` cost what
`-l 0` does. The next search is right, since `--show` now hands a moved worktree to the
warm child as the list does.

*What `total` counts.* What the index holds, less the files the search found gone. A deleted
file past those it checked still counts.

*Not covered:* while another writer holds the index, an edited file's row keeps its old
line in a list, `--open` or `--web`; in a list, the missing `signature` tells. Leaving the
row out would turn a definition that only moved into a miss. And a list, `--open` or `--web` gives the old line for an edit that kept the
file's mtime, since only reading the file tells: the list omits `signature` for that row,
and the next one has it, since the mtime is forgotten there too. And a deleted file drops the whole match when
it held the best of several folded declarations, until the index catches up.

*Reverses if:* the rounds show up in `--profile` on an unchanged tree, where there should
be one.

## D81 — The query planner gets no statistics

**Adopted**, 2026-12-30. Every connection ran `PRAGMA optimize` as it closed. After a
first search in a one-file repo that recorded a `symbols` table of 2 rows, both of them
in one file, and the next first search, in rails, planned with it. A scan of `symbols` then
costs what a seek does, so the planner scans it once per file: in the name index's rebuild,
then again fetching candidates. Each is one statement, and the wait budget and Ctrl-C are
only looked at between statements. Killed, it left the statistics for the next search.

*The rule.* Nothing gathers statistics, and opening a database drops what an older rq
left (`drop_stats`). Without them the planner uses fixed guesses, so a plan is a function
of the SQL and the schema: the same on every machine and at every size, and the one the
tests see, as their databases never had any.

*`-a` needs its order written.* No index leads with `name_lower`, and without statistics
an unscoped name lookup read all of `symbols`. The repositories now come first by
`CROSS JOIN`, a seek each, which is the plan statistics gave.

*Measured* (release builds on a busy machine, the commit before against this one):

| | before | after |
|---|---|---|
| one-file repo, then the first search of rails | 35–79 s | 0.56–0.86 s |
| `rq --index`, best of 3: rails, discourse | 0.65, 1.90 s | 0.59, 1.89 s |
| `rq X` in rails, p50 | 42.1 M instructions, 14 ms | 41.4 M, 14 ms |
| a miss in discourse, p50 | 51.1 M, 66 ms | 50.7 M, 63 ms |
| four-letter prefix with `-a`, from django, p50 | 922 M, 132 ms | 942 M, 129 ms |

1,728 queries over rails, discourse and django in a database of five repos (exact, prefix,
fuzzy, one letter, a miss, each also with `-a`, and `--show`) give the same answers on
copies of one database, apart from two whose lists run to thousands, where either build
alone swaps a few tied rows from one run to the next. Before, that database had statistics
taken from real repos, which is the best they do.

*Rejected:*
- **Pinning every join with `CROSS JOIN`.** It fixes the order, not how each table is
  read. Under the one-file statistics `named_sql`, pinned already, still scans `symbols`
  and `files` for each name, and so do the name index's rebuild and the check whether a
  name is known (`names::known`), which has no join to pin. `INDEXED BY` can't name a
  rowid lookup, which is what `files` needs.
- **Better statistics**: `ANALYZE` at the end of a pass, or a fixed set written with the
  schema. The next small repo in a shared database, or an older rq, writes over them.
- **An authorizer that hides `sqlite_stat1` from the planner**, which would need no
  write. SQLite loads the statistics with the authorizer off.

*Left open.* Dropping the tables is a write, and an open doesn't wait to make it. While
another process holds the lock, each one that opens the database still plans with them. An older rq sharing the database writes
them again, and the next open drops them.

*Reverses if:* a query needs a plan that depends on the data, where no single order is
right for a small repo and a large one.

## D82 — Ctrl-C ends rq within half a second, whatever it is doing

*The rule.* A search waiting on an index at a terminal catches the first Ctrl-C to stop
the pass and print the matches so far. It has half a second (`LAST_WORDS`); then a thread
raises the signal again with its default action, which kills rq. A second Ctrl-C does the
same at once. Everywhere else rq has no handler, and Ctrl-C kills it outright.

*Why.* The flag the handler sets is read only between statements, and one SQLite statement
can run for seconds, or minutes under a bad plan (D81): the one time someone most wants
out, rq didn't leave. A clock needs no step's cooperation, so none can be missed.

*Safe to kill.* Batches are committed as they are read, a transaction cut short rolls
back, and a dead pass's mark is seen as dead, so the next search carries on.

*Rejected:*
- **No handler at all**: simpler, but loses the matches so far, which are usually ready.
- **Interrupting the statement** (`sqlite3_interrupt`, on both connections): every step that
  isn't SQL needs its own check, git and parsing included, and one missed is the same bug.

*Reverses if:* rq holds something a kill would leave broken, such as a file it writes in
place.

## D83 — A Ruby definition that opens a heredoc ends at its terminator

*The rule.* `end_line` is the last line of the definition's text, heredocs included:
`QUERY = <<~SQL` spans to its `SQL`. The same holds for an endless def, a macro call
(`scope :x, -> { find_by_sql(<<~SQL) }`), several heredocs on one line, and one nested in
another. Schema v32 requeues Ruby files.

*Why.* Prism ends a node at the opener, since the text sits after the statement's line. So
`--show` printed the first line of the constant and none of the query, and `--anchor` from
inside the text wasn't inside the constant. The other languages' multi-line strings are
one token, and were whole already.

*How.* A walk notes where each heredoc opens and closes, only in a file whose text could
hold one, and a definition's end is the furthest of those opened within it.
