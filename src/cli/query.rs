//! `rq <query>` and batch mode: warm, poll, rank, and settle on an answer.

use super::*;
use crate::search::Matches;

/// Count one run of `rq --{mode}` for `--usage`: a row whose flags lead with
/// the command's name, then its output format and `extra` knobs.
pub(super) fn record_mode(
    store: &Store,
    mode: &str,
    out: Output,
    extra: &[(bool, &str)],
    status: Verdict,
) {
    let mut on = vec![mode];
    on.extend(output_flag(out));
    on.extend(
        extra
            .iter()
            .filter(|(present, _)| *present)
            .map(|(_, name)| *name),
    );
    let _ = store.record_search(&crate::store::SearchRecord {
        source: &crate::origin::detect(),
        flags: &on.join(","),
        status,
        coverage: None,
        live: false,
    });
}

/// The structured format's name, for usage counts; text has none.
fn output_flag(out: Output) -> Option<&'static str> {
    match out {
        Output::Json => Some("json"),
        Output::Ndjson => Some("ndjson"),
        Output::Text => None,
    }
}

/// Count one search for `--usage`. Observability only: nothing reads it back
/// into ranking.
fn record_usage(
    store: &Store,
    args: &SearchArgs,
    verdict: Verdict,
    coverage: Option<Coverage>,
    live: bool,
) {
    let _ = store.record_search(&crate::store::SearchRecord {
        source: &crate::origin::detect(),
        flags: &flag_summary(args),
        status: verdict,
        coverage,
        live,
    });
}

/// The call's flags as a canonical, comma-joined string, for usage counts.
/// A fixed vocabulary in a fixed order, so the same call always produces the
/// same string and the counter table stays small — values are never included,
/// only which knobs were reached for, and the query's shape as the parser
/// reads it.
fn flag_summary(args: &SearchArgs) -> String {
    let mut on: Vec<&str> = output_flag(args.out).into_iter().collect();
    // `None` for a glob; a leaf shorter than the query had a scope
    let leaf = crate::search::literal_leaf(args.query);
    let scoped = leaf.is_some_and(|l| l.len() < args.query.len());
    let constructor = scoped && leaf.is_some_and(|l| l.eq_ignore_ascii_case("new"));
    for (present, name) in [
        (args.explain, "explain"),
        (args.show, "show"),
        (args.open, "open"),
        (args.web, "web"),
        (args.all_repos, "all-repos"),
        (args.no_wait, "no-wait"),
        (args.wait.is_some(), "wait"),
        (args.batch, "batch"),
        (args.anchored, "anchor"),
        (!args.paths.is_empty(), "path"),
        (!args.kinds.is_empty(), "kind"),
        (!args.langs.is_empty(), "lang"),
        (args.limited, "limit"),
        (scoped, "scoped"),
        (constructor, "new"),
        (leaf.is_none(), "glob"),
        (args.kind_keyword, "kind-keyword"),
    ] {
        if present {
            on.push(name);
        }
    }
    on.join(",")
}

/// How often the search re-checks the index while a cold repo warms on the
/// background thread. Each poll runs a full read query against the DB the
/// indexer is actively writing, so polling too fast steals CPU and read-lock
/// churn from the warm; 100 ms keeps that pressure low while staying
/// imperceptible (an early answer or completion appears within a frame, and the
/// progress line only redraws every `PROGRESS_REDRAW` anyway).
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// How often a warm's progress is watched — by the thread that stops a poll in
/// flight, and by a poll waiting out what it can't answer: atomics and a
/// coverage read, so either notices within a few ms.
const FUTILE_TICK: Duration = Duration::from_millis(10);

/// How long a cold-repo query may wait silently before we tell the user we're
/// indexing — short enough to explain the pause, long enough that a repo which
/// indexes quickly never flashes a message.
const HEADS_UP_DELAY: Duration = Duration::from_millis(500);

/// Minimum gap between progress-line redraws once the heads-up is showing — keeps
/// the line from flickering (and the count query off the hot path) while still
/// feeling live.
const PROGRESS_REDRAW: Duration = Duration::from_millis(120);

/// How long a search follows another process's indexing while nobody commits
/// to the index. A live pass commits many times a second, and pauses under a
/// second between batches (a 97k-file rebuild, name index included); a
/// stopped one, or a crashed pass's mark on a reused pid, never commits again.
fn indexer_stall() -> Duration {
    env_budget("RQ_INDEXER_STALL_MS", 5_000)
}

/// Everything `rq <query>` needs, bundled from the parsed CLI flags.
pub(super) struct SearchArgs<'a> {
    pub(super) query: &'a str,
    /// What a row's `query` echoes: a batch line as it arrived, so rows key
    /// on what the caller sent; a typed query's `query` otherwise.
    pub(super) echo: &'a str,
    pub(super) explain: bool,
    pub(super) out: Output,
    pub(super) paths: &'a [String],
    pub(super) kinds: &'a [String],
    pub(super) langs: &'a [String],
    /// Number of results to show (`--limit`).
    pub(super) want: usize,
    /// Whether the caller gave that number, which with `--show` asks for exactly
    /// that many bodies.
    pub(super) limited: bool,
    /// Answer from the committed index without blocking on a (re)index (`--no-wait`).
    pub(super) no_wait: bool,
    /// Cap on how long to wait for the index to warm (`--wait`); `None` = the
    /// default/`RQ_WAIT_BUDGET_MS` budget.
    pub(super) wait: Option<Duration>,
    pub(super) open: bool,
    pub(super) web: bool,
    pub(super) all_repos: bool,
    /// One of several queries sharing a run, so each row says which query it
    /// answers — a single stream serving many questions is otherwise
    /// unattributable.
    pub(super) batch: bool,
    pub(super) show: bool,
    /// Asked from a position (`--anchor`); the anchor itself lives on the session.
    pub(super) anchored: bool,
    /// The query began with a kind keyword (`rq class Foo`), now in `kinds`.
    pub(super) kind_keyword: bool,
}

impl SearchArgs<'_> {
    /// Whether results are filtered after ranking (`--path`, `--kind`, `--lang`).
    fn filters(&self) -> bool {
        !(self.paths.is_empty() && self.kinds.is_empty() && self.langs.is_empty())
    }
}

/// What a search asks, where from, and of which checkouts: all it takes to
/// search again, and get an answer to the same question.
struct Question<'a> {
    args: &'a SearchArgs<'a>,
    /// The checkout asked from, or the directory when it's none.
    root: Option<PathBuf>,
    /// The key the index has `root` under.
    here: Option<String>,
    /// How much of `root` was indexed when asked.
    coverage: Option<Coverage>,
    /// Whether rq may index `root` (`Here::warms`).
    warms: bool,
    /// `root` as the index has it, once a pass has registered it.
    checkout: Option<Checkout>,
    ctx: crate::search::Context,
    /// How many of the top hits are checked against the disk before they print.
    top: usize,
    /// How many hits are ranked.
    depth: usize,
}

impl<'a> Question<'a> {
    fn new(session: &Session, args: &'a SearchArgs<'a>) -> Question<'a> {
        let place = session.here.as_ref();
        let root = place.map(|h| h.root.as_path());
        let coverage = place.and_then(|h| h.coverage);
        // Opportunistic indexing (Layer 5), time-bounded so the first query in a
        // large repo never blocks on a full walk. A subtree index (`--index
        // --path …`) is a seed, not a fence: coverage stays `warming`, so
        // warming continues over the rest of the repo from here.
        let warms = place.is_some_and(Here::warms);
        if crate::trace::enabled() {
            crate::trace!(
                "query {:?}: root={} identity={} coverage={} warming_ok={warms} active={}",
                args.query,
                root.map_or("?".into(), crate::trace::abbrev),
                session.identity.as_deref().unwrap_or("none"),
                coverage.map_or("none", Coverage::as_str),
                session.active_paths.len(),
            );
        }
        let _span = crate::profile::span("setup: repo state");
        let here = root.map(root_key);
        let checkout = (here.as_deref()).and_then(|key| session.store.checkout(key).ok().flatten());
        // post-filters (--path, --kind, --lang) need headroom before the cutoff
        // so a filtered-in result isn't lost to the top-N truncation
        let limit = if args.filters() {
            args.want.saturating_mul(20).max(PATH_HEADROOM)
        } else {
            args.want
        };
        // One deeper than asked: confidence is a comparison against the
        // runner-up, so normalizing over the returned window made `-l 1` read
        // 1.0 every time — and that reading is what gates `--show`.
        let top = limit.max(2);
        Question {
            args,
            root: root.map(PathBuf::from),
            here,
            coverage,
            warms,
            checkout,
            ctx: crate::search::Context {
                active: crate::search::ActiveFiles::new(session.active_paths.clone()),
                anchor: session.anchor.as_ref().map(|a| a.for_query(args.query)),
                filter: post_filter(args, session.cwd.as_deref(), root),
            },
            top,
            // `--show` also asks which others are as good, and says how many
            // it left out
            depth: if args.show { usize::MAX } else { top },
        }
    }

    /// Default: scope results to the current checkout so a search never leaks
    /// another tree's definitions. `--all-repos` searches everything, as does
    /// a dir rq doesn't track — unless a PATH named it, making it the search.
    fn scope(&self) -> Scope {
        match self.checkout {
            _ if self.args.all_repos => Scope::All,
            Some(c) => Scope::Checkout(c),
            None if self.warms || !self.args.paths.is_empty() => Scope::Nothing,
            None => Scope::All,
        }
    }

    fn search(&self, store: &Store) -> crate::store::Result<Matches> {
        let only = match self.scope() {
            Scope::All => None,
            Scope::Checkout(c) => Some(c),
            Scope::Nothing => {
                return Ok(Matches {
                    hits: Vec::new(),
                    total: 0,
                    reach: false,
                });
            }
        };
        let current = self.checkout.map(|c| c.id);
        crate::search::search(store, self.args.query, current, only, &self.ctx, self.depth)
    }

    /// Replace what the index gave `found` with what it holds now, keeping
    /// what a live scan did. A search that fails leaves `found` be.
    fn search_again(&self, store: &Store, found: &mut Matches) {
        let Ok(again) = self.search(store) else {
            return;
        };
        let before = std::mem::replace(found, again);
        let scanned: Vec<_> = (before.hits.into_iter())
            .filter(|h| h.source == crate::search::Source::Live)
            .collect();
        if !scanned.is_empty() {
            let reach = found.reach;
            self.blend(found, scanned, reach);
        }
    }

    /// Rank what a live scan found among what the index gave.
    fn blend(&self, found: &mut Matches, scanned: Vec<crate::search::Hit>, reach: bool) {
        let indexed = std::mem::take(&mut found.hits);
        let query = self.args.query;
        found.hits = crate::search::merge(query, indexed, scanned, reach, self.depth, &self.ctx);
        found.total = found.total.max(found.hits.len());
    }

    /// Keep the hits the caller would see: past the gates, and by `--path`,
    /// `--kind` and `--lang`.
    fn narrow(&self, hits: &mut Vec<crate::search::Hit>) {
        apply_gates(self.args.query, hits);
        hits.retain(|h| self.ctx.filter.keeps(h));
    }

    /// [`Self::narrow`] of a copy: what the poll judges a warming answer by,
    /// since a filter can drop the top match.
    fn shown(&self, hits: &[crate::search::Hit]) -> Vec<crate::search::Hit> {
        let mut hits = hits.to_vec();
        self.narrow(&mut hits);
        hits
    }
}

/// The checkouts a search may answer from.
#[derive(Clone, Copy)]
enum Scope {
    /// `--all-repos`, or a directory that isn't a repo rq tracks, asked from.
    All,
    Checkout(Checkout),
    /// A checkout the index hasn't registered yet — its first query, before
    /// the warm has written anything — or an untracked dir a PATH named.
    /// Nothing is in scope, not every repo.
    Nothing,
}

/// One non-blank line of a batch's stdin.
#[derive(Debug, PartialEq)]
enum BatchLine {
    Query(String),
    /// Its 1-based line number, and its text with each invalid byte as
    /// U+FFFD: the nearest a row can echo back.
    NotUtf8 {
        line: usize,
        text: String,
    },
}

/// The batch's lines as they arrive, trimmed, blanks dropped. A line that
/// isn't UTF-8 is its own item rather than the end of the stream; a read
/// error ends it.
fn batch_lines(input: impl std::io::BufRead) -> impl Iterator<Item = BatchLine> {
    input
        .split(b'\n')
        .map_while(std::result::Result::ok)
        .enumerate()
        .filter_map(|(i, bytes)| match String::from_utf8(bytes) {
            Ok(line) => {
                let line = line.trim();
                (!line.is_empty()).then(|| BatchLine::Query(line.to_string()))
            }
            Err(e) => Some(BatchLine::NotUtf8 {
                line: i + 1,
                text: String::from_utf8_lossy(e.as_bytes()).trim().to_string(),
            }),
        })
}

/// Answer a stream of queries, one per line on stdin, in a single run.
///
/// Everything a query doesn't vary — the store, the repo, its identity, the
/// branch's changed files — is resolved once and reused, which on a large repo
/// is most of what a single lookup costs. Agents and scripts do runs of
/// lookups; this is that shape.
///
/// A cold repo warms **once, up front, until complete** rather than answering
/// each line from whatever happens to be indexed. Block-until-*answered*
/// doesn't generalise to queries we haven't read yet — you can't prioritise
/// toward them — so block-until-*complete* is the batch-shaped equivalent, and
/// it keeps this file's own rule that correctness beats the first query's
/// latency. `--no-wait` opts out, exactly as it does for one query, and any
/// line the index can't yet answer says so with `status: "warming"`.
///
/// The answers are NDJSON whatever the output flags, since each row has to
/// name the query it answers; `--json`, one document, is refused.
pub(super) fn cmd_batch(
    cli: &Cli,
    out: Output,
    paths: &[String],
    kinds: &[String],
    langs: &[String],
) -> ExitCode {
    if out == Output::Json {
        return fail(
            out,
            Failure::Usage,
            format_args!(
                "rq: queries read from stdin are answered as NDJSON, one object per \
                 line naming its query — drop --json"
            ),
        );
    }
    let out = Output::Ndjson;
    if cli.open || cli.web || cli.show {
        return fail(
            out,
            Failure::Usage,
            format_args!(
                "rq: --open, --web and --show act on a single result, not a stream of queries"
            ),
        );
    }

    // Read as each line arrives, not to EOF: a caller holding the pipe open
    // for its next question gets each answer before it asks.
    let mut lines = batch_lines(std::io::stdin().lock()).peekable();
    // An empty batch: nothing matched, and stdout — NDJSON to its reader —
    // stays empty. Help would be the one line that isn't JSON.
    if lines.peek().is_none() {
        eprintln!("rq: no queries on stdin — name one (`rq Widget`), or see `rq --help`");
        return ExitCode::from(Outcome::Miss);
    }

    let mut session = match Session::open(out, paths) {
        Ok(s) => s,
        Err(code) => return code,
    };
    session.anchor = cli.anchor.as_ref().map(|a| session.anchor_at(a));

    // Whether the worktree moved is the repo's question, not a query's: a
    // batch asks it before its first line, where a single search asks after
    // answering, and again before a line that kept it waiting at least as
    // long as asking took. A piped batch never waits, so it asks once; a
    // caller holding the pipe open between edits gets each edit read, and the
    // asking never costs more than half the batch's time.
    let mut asked = freshen(&mut session, cli);

    // The batch ran, and each line's `status` carries its query's outcome, so
    // only a wholly fruitless batch reports failure — with the outcome the
    // caller can act on most (see `Outcome`'s order).
    let mut outcome = None;
    loop {
        let waited = std::time::Instant::now();
        let Some(line) = lines.next() else {
            break;
        };
        if waited.elapsed() >= asked {
            asked = freshen(&mut session, cli);
        }
        let answered = match line {
            BatchLine::NotUtf8 { line, text } => report_query(
                out,
                Failure::Usage,
                Some(&text),
                format_args!("rq: stdin line {line} isn't UTF-8; skipped"),
            )
            .into(),
            BatchLine::Query(line) => {
                let (keyword, query, _) =
                    read_query(line.clone(), Vec::new(), !cli.kind.is_empty());
                let mut kinds = kinds.to_vec();
                kinds.extend(keyword.unwrap_or_default().iter().map(|k| k.to_string()));
                cmd_search(
                    &mut session,
                    &SearchArgs {
                        query: &query,
                        echo: &line,
                        explain: cli.explain,
                        out,
                        paths,
                        kinds: &kinds,
                        langs,
                        want: requested_limit(cli.limit),
                        limited: cli.limit.is_some(),
                        no_wait: cli.no_wait,
                        wait: cli.wait,
                        open: false,
                        web: false,
                        all_repos: cli.all_repos,
                        show: false,
                        batch: true,
                        anchored: cli.anchor.is_some(),
                        kind_keyword: keyword.is_some(),
                    },
                )
            }
        };
        outcome = outcome.max(Some(answered));
    }
    ExitCode::from(outcome.expect("a batch has a line"))
}

/// The names in a `--show` query, when it lists several (`--show a,b`). No
/// language rq reads has a comma in a name, and a word after the query is
/// always a PATH.
pub(super) fn show_names(query: &str) -> Option<Vec<&str>> {
    let names: Vec<&str> = query
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    (names.len() > 1).then_some(names)
}

/// `--show a,b`: each name's definition in turn, sharing one run as a batch
/// does and ending with a batch's outcome.
pub(super) fn cmd_show_each(
    session: &mut Session,
    cli: &Cli,
    args: &SearchArgs,
    names: &[&str],
) -> ExitCode {
    if args.out == Output::Json {
        return fail(
            args.out,
            Failure::Usage,
            format_args!(
                "rq: several names are answered one object per line — use --ndjson, not --json"
            ),
        );
    }
    freshen(session, cli);
    let mut outcome = None;
    for (i, &name) in names.iter().enumerate() {
        if i > 0 && args.out == Output::Text {
            println!();
        }
        let one = SearchArgs {
            query: name,
            echo: name,
            batch: true,
            ..*args
        };
        outcome = outcome.max(Some(cmd_search(session, &one)));
    }
    ExitCode::from(outcome.expect("several names"))
}

/// Bring a batch's index up to its worktree: ask whether the worktree moved
/// since it was indexed, and warm a cold or edited repo to completion before
/// the next answer, so a page of misses never means only "not indexed yet".
/// `--no-wait` leaves the warm to a detached child, and its misses say
/// `warming`. Returns how long the worktree check took, which paces the next.
fn freshen(session: &mut Session, cli: &Cli) -> Duration {
    let started = std::time::Instant::now();
    let Some(here) = session.here.as_mut().filter(|h| h.warms()) else {
        return started.elapsed();
    };
    // a detached warm may have finished the repo since the last line
    here.refresh(&session.store);
    let mut moved = false;
    if here.coverage == Some(Coverage::Complete) {
        let store = &session.store;
        let head = here
            .checkout
            .and_then(|c| store.indexed_head(c.id).ok().flatten());
        moved = worktree_moved(store, &here.root, head.as_deref());
        session.moved = Some(moved);
        if moved && cli.no_wait {
            spawn_detached_warm(&here.root);
        }
    }
    // the check's own cost paces the next one; a warm's would hide edits for as long
    let checked = started.elapsed();
    if !cli.no_wait && (here.coverage != Some(Coverage::Complete) || moved) {
        let budget = cli.wait.unwrap_or_else(wait_budget);
        crate::trace!("batch: warming the index before the next answer");
        let active = &session.active_paths;
        let _ = crate::index::index_budgeted(&mut session.store, &here.root, active, budget, None);
        here.refresh(&session.store);
        // the index has just caught up with the worktree
        session.moved = Some(false);
    }
    checked
}

pub(super) fn cmd_search(session: &mut Session, args: &SearchArgs) -> Outcome {
    let &SearchArgs {
        query,
        out,
        want,
        no_wait,
        wait,
        open,
        web,
        show,
        ..
    } = args;
    // `--wait DUR` overrides the wait budget for this call; `--wait 0` (or
    // `--no-wait`) means don't block or warm in-process at all.
    let wait_budget = wait.unwrap_or_else(wait_budget);
    // A batch's `freshen` warms, between lines; per-query warming would undo
    // the point of batching.
    let no_wait = no_wait || args.batch || wait_budget.is_zero();
    let _timer = crate::trace::Timer::start("search done");
    let t_setup = std::time::Instant::now();
    // Brackets the warm decision as well as the session, so it outlives both.
    let setup_span = crate::profile::span("setup");
    // `-a` reads every checkout, so none may be one deleted from disk
    if args.all_repos {
        crate::index::prune_missing_checkouts(&session.store);
    }
    let mut asked = Question::new(session, args);
    let Session {
        store,
        active_paths,
        branch_refresh,
        identity,
        moved,
        ..
    } = session;
    let root = asked.root.clone();
    let root = root.as_deref();
    let coverage = asked.coverage;
    let here = asked.here.clone();

    let warming_ok = asked.warms;
    let warm_span = crate::profile::span("setup: warm decision");

    // Warm the index on a background thread (its own connection — WAL lets it
    // write while we read) whenever there's work: a not-yet-complete repo, or a
    // complete one changed since it was indexed. The search below reads whatever
    // it has committed so far. This in-process warm only serves *this*
    // answer — leftover work goes to a detached child after results print, so
    // the shell never waits on it.
    let was_warming = coverage != Some(Coverage::Complete);

    // On a complete repo the only question left is whether the worktree moved
    // since it was indexed — and answering it forks `git status`, which on a
    // large worktree is most of a query's cost. It decides nothing this answer
    // depends on: with `was_warming` false, `block` and `polling` below are
    // false too, the search reads the committed index, and `revalidate_top`
    // guarantees the freshness of what we print. So start it alongside the
    // search and collect it in `settle_warm` once results are out.
    //
    // A still-warming repo never ran this check at all — the `||` short-circuit
    // saw to that — so its path here is unchanged.
    let indexed_head = (!was_warming)
        .then(|| {
            asked
                .checkout
                .and_then(|c| store.indexed_head(c.id).ok().flatten())
        })
        .flatten();
    let staleness = (!was_warming && warming_ok)
        .then_some(root)
        .flatten()
        .map(|c| Staleness(c.to_path_buf(), indexed_head));
    // Only a repo that's still warming warms *before* the answer now; a
    // complete-but-edited one is reindexed by `settle_warm` afterwards.
    let want_warm = warming_ok && was_warming && root.is_some();

    // Block-until-answered on a cold/partial repo. A bounded warm exists so a
    // query never hangs, but on a *huge, cold* repo it can expire before the
    // symbol is indexed — turning a real hit into a false "no matches". Since
    // correctness beats the first query's latency (and once warm the repo answers
    // fast), we keep indexing until the answer appears or the repo is fully
    // indexed — for humans *and* programs alike. Small/medium repos finish inside
    // the normal budget and are unaffected; only a genuinely large cold repo
    // waits, and only once.
    // `--no-wait`: a scripted/agent caller that would rather answer from the
    // committed index right now than block up to the wait budget while a
    // background rebuild rewrites the index. It suppresses the block-until-answered
    // escalation *and* the in-process warm (no lock contention, no join) — leftover
    // warming still detaches below, so the index keeps improving for next time.
    let block = want_warm && !no_wait;
    // `-a` reads other checkouts too: one another process is still filling
    // can hold a better match, so the search waits on it as on its own warm
    let follow_others =
        args.all_repos && warming_ok && !no_wait && others_open(store, here.as_deref()).is_some();
    // A human at a plain-text terminal also gets a live progress heads-up and a
    // graceful Ctrl-C; piped/`--json` callers (agents, scripts) block silently and
    // are bounded by a wait budget instead, since there's nothing to draw to and
    // no one to interrupt.
    let progress_ui = (block || follow_others) && show_progress(out, stderr_interactive());
    if progress_ui {
        install_interrupt_handler();
    }

    // `warm_done` lets the poll stop the instant the indexer finishes — so a miss
    // on a small repo returns as soon as it's indexed, not at the deadline.
    let warm_done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Set once the warm has read every file containing the query's name: from
    // then on no unread file can hold an exact or prefix match for it.
    let demanded = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let indexer = block.then(|| {
        crate::trace!(
            "background warm ({wait_budget:?}, progress_ui={progress_ui}, {} jobs)",
            crate::index::parse_jobs()
        );
        let root = root.expect("checked").to_path_buf();
        let active = active_paths.clone();
        let q = query.to_string();
        let warm_done = std::sync::Arc::clone(&warm_done);
        let demanded = std::sync::Arc::clone(&demanded);
        std::thread::spawn(move || {
            if let Ok(mut idx) = open_store() {
                // answered, the search stops the warm, and with it any wait
                // on another writer
                let _ = idx.stop_waiting_when(&INTERRUPTED);
                // path-prioritize toward the query so the relevant file indexes
                // first; the abort flag (`INTERRUPTED`) lets a Ctrl-C, a wait
                // timeout, or an early answer stop the pass without losing
                // committed work
                let started = std::time::Instant::now();
                loop {
                    let left = wait_budget.saturating_sub(started.elapsed());
                    let pass = crate::index::index_budgeted_cancellable(
                        &mut idx,
                        &root,
                        &active,
                        left,
                        Some(&q),
                        &INTERRUPTED,
                        &demanded,
                    );
                    let Err(e) = pass else { break };
                    crate::trace!("warm {}: pass failed: {e}", crate::trace::abbrev(&root));
                    // A `--drop` raced the pass. Nobody else is indexing the
                    // repo now, and the search still wants it: index it again
                    // within what's left of the wait.
                    let stopped = INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed);
                    if !e.is::<crate::index::Dropped>() || stopped || left.is_zero() {
                        break;
                    }
                }
            }
            warm_done.store(true, std::sync::atomic::Ordering::Relaxed);
        })
    });
    // A poll that began before the demand walk or the warm finished can't
    // answer from what changed, yet on a cold pass's suspended name index it
    // can run for seconds past it. So either event stops the poll in flight,
    // and the loop searches again. Only the poll's search: the warm writes on
    // its own connection, and `in_search` brackets the search call alone, so an
    // interrupt never reaches another statement on this one. The one write a
    // search can make (rebuilding a dead pass's name index) is one transaction,
    // which an interrupt rolls back whole.
    let in_search = std::sync::Arc::new(std::sync::Mutex::new(false));
    if indexer.is_some() {
        let handle = store.interrupt_handle();
        let in_search = std::sync::Arc::clone(&in_search);
        let warm_done = std::sync::Arc::clone(&warm_done);
        let demanded = std::sync::Arc::clone(&demanded);
        std::thread::spawn(move || {
            let mut read = false;
            loop {
                let done = warm_done.load(std::sync::atomic::Ordering::Relaxed);
                let now_read = demanded.load(std::sync::atomic::Ordering::Acquire);
                if done || now_read != read {
                    // held while interrupting, so the search can't end and
                    // another statement start in between
                    let searching = in_search.lock().unwrap_or_else(|e| e.into_inner());
                    if *searching {
                        handle.interrupt();
                    }
                }
                if done {
                    break;
                }
                read = now_read;
                std::thread::sleep(FUTILE_TICK);
            }
        });
    }

    // Poll while a cold/partial repo warms. Don't print the first hit off a sparse
    // index — a prefix, fuzzy or path match can be wrong once more is indexed.
    // Hold until the top match is `settled`; otherwise keep waiting while anyone
    // — this warm or another process's — is still indexing, until the index is
    // complete (a "no matches" is then trustworthy), a wait deadline passes, or —
    // interactively — Ctrl-C. A human sees a progress line once the pause is
    // noticeable.
    crate::trace!(
        "setup (open + repo detect + warm decision): {} ms",
        t_setup.elapsed().as_millis()
    );
    let poll_start = std::time::Instant::now();
    // Deadline: an interactive block waits unbounded (Ctrl-C escapes) unless
    // `--wait` names a bound; a programmatic block, or one following another
    // checkout's indexer, waits out the wait budget; a non-block (complete
    // repo) keeps the original fast answer budget.
    let deadline = if progress_ui && wait.is_none() {
        None
    } else if block || follow_others {
        Some(poll_start + wait_budget)
    } else {
        Some(poll_start + answer_warm_budget())
    };
    drop(warm_span);
    let polling = block || follow_others;
    // Everything before the first search: resolving the repo root, checking
    // coverage, deciding whether to warm. It runs on every query, so it counts
    // toward the first-answer budget even though no searching happened yet.
    drop(setup_span);
    let mut query_span = crate::profile::span("query");
    let label = repo_label(root);
    // What a retry would read that this search hasn't, which is what a
    // partial index's top match must not be beatable by to answer (D52).
    let unread = |store: &Store, name_read: bool| Unread {
        here: here
            .clone()
            .filter(|r| want_warm && !is_complete_key(store, r)),
        name_read,
        elsewhere: args
            .all_repos
            .then(|| others_open(store, here.as_deref()))
            .flatten(),
    };
    let mut drew_progress = false;
    let mut last_draw = poll_start;
    // when anyone last committed to the index, so a search stops following
    // an indexer that writes nothing (stopped, or a crashed pass's mark)
    let mut last_version = store.data_version().ok();
    let mut last_write = poll_start;
    // A poll that can't answer ([`may_settle_early`]) stays that way until our
    // warm ends or its demand walk does; searching meanwhile re-reads a
    // suspended name index (D25) for nothing, so the loop just watches for
    // either, at a tick that costs no search.
    let mut futile = false;
    let mut futile_read = false;
    let mut last_cost = Duration::ZERO;
    let case_typed = case_typed(query);
    // whether the demand walk had read every file holding the name when the
    // search behind `found` began
    let mut name_read;
    let mut found = loop {
        if futile
            && !warm_done.load(std::sync::atomic::Ordering::Relaxed)
            && demanded.load(std::sync::atomic::Ordering::Acquire) == futile_read
            && !INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed)
            && !root.is_some_and(|r| is_complete(store, r))
            && !(args.all_repos && others_open(store, here.as_deref()).is_some())
            && deadline.is_none_or(|d| poll_fits(std::time::Instant::now(), d, last_cost))
        {
            if progress_ui
                && poll_start.elapsed() >= HEADS_UP_DELAY
                && last_draw.elapsed() >= PROGRESS_REDRAW
            {
                draw_progress(store, asked.checkout, &label);
                drew_progress = true;
                last_draw = std::time::Instant::now();
            }
            std::thread::sleep(FUTILE_TICK);
            continue;
        }
        // the warm registers a repo it's indexing for the first time, and
        // again under a new id when a `--drop` raced it
        if asked.checkout.is_none() || polling {
            asked.checkout = root.and_then(|r| checkout_at(store, r));
        }
        // before the search, so every file holding the name is in what it read
        let read_before = demanded.load(std::sync::atomic::Ordering::Acquire);
        name_read = read_before;
        let searched_at = std::time::Instant::now();
        *in_search.lock().unwrap_or_else(|e| e.into_inner()) = true;
        let searched = asked.search(store);
        *in_search.lock().unwrap_or_else(|e| e.into_inner()) = false;
        match searched {
            Ok(m) => {
                last_cost = searched_at.elapsed();
                if !polling {
                    break m;
                }
                // as of the search's start: a demand walk finishing during it
                // committed files the search may not have read
                let unread = unread(store, read_before);
                let shown = asked.shown(&m.hits);
                let answered = shown
                    .first()
                    .is_some_and(|top| held_back_by(top, here.as_deref(), &unread).is_none());
                let version = store.data_version().ok();
                if version != last_version {
                    (last_version, last_write) = (version, std::time::Instant::now());
                }
                let own =
                    indexer.is_some() && !warm_done.load(std::sync::atomic::Ordering::Relaxed);
                let stalled = !own && last_write.elapsed() >= indexer_stall();
                // Our own warm ending says nothing about the index while
                // another process is still filling it.
                let indexing = own
                    || !stalled
                        && (root.is_some_and(|r| others_indexing(store, r))
                            || unread.elsewhere.is_some());
                let complete =
                    root.is_some_and(|r| is_complete(store, r)) && unread.elsewhere.is_none();
                let stopped = INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed);
                // A poll costs what the last one did (about a second while a
                // cold pass holds the name index), so stop rather than start
                // one that would end past the deadline.
                let timed_out = deadline.is_some_and(|d| {
                    !poll_fits(std::time::Instant::now(), d, searched_at.elapsed())
                });
                if answered || complete || !indexing || stopped || timed_out {
                    break m;
                }
                futile = own && !may_settle_early(&shown, here.as_deref(), &unread, case_typed);
                futile_read = read_before;
                if progress_ui
                    && poll_start.elapsed() >= HEADS_UP_DELAY
                    && last_draw.elapsed() >= PROGRESS_REDRAW
                {
                    // name the checkout being waited on: ours, or another's
                    match unread.elsewhere.as_deref().filter(|_| !own) {
                        Some(r) => {
                            let r = std::path::Path::new(r);
                            draw_progress(store, checkout_at(store, r), &repo_label(Some(r)));
                        }
                        None => draw_progress(store, asked.checkout, &label),
                    }
                    drew_progress = true;
                    last_draw = std::time::Instant::now();
                }
            }
            Err(e) if polling && interrupted(&e) => continue,
            Err(e) => {
                if let Some(h) = indexer {
                    let _ = h.join();
                }
                let query = args.batch.then_some(args.echo);
                return report_query(out, Failure::Database, query, format_args!("rq: {e}")).into();
            }
        }
        std::thread::sleep(POLL_INTERVAL);
    };
    query_span.note(|| {
        if polling {
            "polled a warming index".to_string()
        } else {
            String::new()
        }
    });
    drop(query_span);
    if drew_progress {
        clear_progress();
    }
    // Captured before we self-cancel below, so it reflects only a *user's* Ctrl-C.
    let interrupted = INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed);

    // Staleness: revalidate the files behind the top hits; re-rank once if changed.
    let mut on_disk = OnDisk::default();
    if on_disk.revalidate(store, found.hits.iter().take(asked.top)) {
        asked.search_again(store, &mut found);
    }

    // A file gone from disk since its index (a branch switch deleted it) is
    // no answer. Only dropped from this one: revalidation never forgets on a
    // failed read, and the warm the switch sets off reconciles the index.
    on_disk.drop_gone(&mut found);

    // Untracked non-git dir — nothing persisted, no warmer running — so scan it
    // live in-memory (substring, then fuzzy) and blend with whatever the index
    // gave. The only non-persisting scan left.
    let mut live_scan = None;
    // only this tree's own answer makes its scan unneeded: under `-a`, another
    // checkout's exact match must not hide the definition beside you
    let answered_here = found
        .hits
        .iter()
        .any(|h| strong(h) && h.root.is_some() && h.root == here);
    if !answered_here
        && indexer.is_none()
        && coverage.is_none()
        && let (Some(root), Some(identity)) = (root, &identity)
    {
        let tree = crate::index::LiveTree::new(root, identity.clone());
        let (tail, cost) = live_fallback(&tree, query, asked.depth, &asked.ctx);
        let reach = found.reach || tail.reach;
        asked.blend(&mut found, tail.hits, reach);
        live_scan = Some(cost);
    }

    // What moved up in place of a hit that went is checked in turn, and what
    // `--show` picks is read: a body counts only when it's from the content
    // the ranking read ([`read_definitions`]), else the search runs again.
    // Each round looks further ahead than the last, so a branch switch under
    // thousands of matches takes a few searches, not one for each `limit`.
    if show {
        let mut ahead = 0;
        loop {
            on_disk.drop_gone(&mut found);
            asked.narrow(&mut found.hits);
            attach_confidence(&mut found.hits);
            let picks = pick_shown(args, &found.hits, &on_disk.unprintable);
            // with none picked, the list prints
            let listed = if picks.is_empty() { want } else { 0 };
            let next: Vec<_> = (picks.iter().map(|&i| &found.hits[i]))
                .chain(found.hits.iter().take(listed.max(ahead)))
                .filter(|h| !on_disk.checked(h))
                .collect();
            let outdated = if next.is_empty() {
                match on_disk.read_bodies(store, &mut found.hits, &picks) {
                    Bodies::Read => break,
                    Bodies::PickOthers => false,
                    Bodies::Outdated => true,
                }
            } else {
                ahead = ahead.saturating_mul(4).max(64);
                let gone = on_disk.gone.len();
                let changed = on_disk.revalidate(store, next);
                // the gates dropped what a hit now gone outranked
                changed || on_disk.gone.len() > gone
            };
            if outdated {
                asked.search_again(store, &mut found);
            }
        }
    }

    // A miss on a complete repo is provisional while its worktree has moved
    // since the index. Settled here, before a last search: asked after it, a
    // warm's commit landing in between read as "nothing moved" and turned a
    // name on disk into a definitive miss.
    if moved.is_none()
        && let Some(Staleness(r, head)) = &staleness
        && asked.shown(&found.hits).is_empty()
    {
        let still = worktree_moved(store, r, head.as_deref());
        *moved = Some(still);
        if still {
            spawn_detached_warm(r);
        } else {
            asked.search_again(store, &mut found);
        }
    }

    on_disk.drop_gone(&mut found);
    asked.narrow(&mut found.hits);
    let Matches {
        mut hits, total, ..
    } = found;
    // A filtered search reports what survived the filter — that's the set the
    // caller asked about — counted before any cut.
    let total = if args.filters() { hits.len() } else { total };

    if hits.is_empty() {
        // Stop a still-running block so the join is prompt, then settle coverage.
        if block {
            INTERRUPTED.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(h) = indexer {
            let _ = h.join();
        }
        // A miss against a *complete* index is definitive (the symbol isn't
        // there); against a still-warming one it's only "not yet". Distinguish
        // them so a caller — agent or script — isn't misled into thinking the
        // symbol is absent when the index simply hasn't reached it. `--no-wait`
        // returns without blocking, so its miss is judged the same way — an
        // incomplete index yields `warming` (exit 2, "retry"), not a false absence.
        // Where nothing warms (a dir rq doesn't track) the live scan was whole.
        let mut incomplete = (block || no_wait)
            && warming_ok
            && root.and_then(|r| store.coverage_status(&root_key(r)).ok().flatten())
                != Some(Coverage::Complete);
        // a "not yet" miss leaves work behind — reindex an edited worktree and
        // let a detached child keep warming, so the retry lands on a better
        // index. This is the path a just-added symbol takes, so it has to do
        // the same settling the render path does.
        // A worktree that has moved since we indexed it makes this miss
        // provisional, not definitive: the symbol may be in an edit the
        // detached warm hasn't caught up with. Say "warming" (exit 2, retry)
        // rather than "no match" (exit 1, absent) — a just-added symbol is
        // exactly this case, and a confident no is the wrong answer to it.
        incomplete |= settle_warm(
            store,
            staleness,
            moved,
            false,
            was_warming,
            warming_ok,
            root,
        );
        // A named scope that matched nothing is a different miss from a name
        // that doesn't exist: re-run on the bare leaf to tell them apart, and
        // say where the name actually lives. Only on the miss path, so a normal
        // search never pays for it, and only a definitive one: while the index
        // is incomplete, the scope asked for may be in a file not read yet.
        let here_id = asked.checkout.map(|c| c.id);
        let elsewhere = match asked.scope() {
            _ if incomplete => None,
            Scope::Nothing => None,
            Scope::All => crate::search::scope_miss_owner(store, query, here_id, None, &asked.ctx),
            Scope::Checkout(c) => {
                crate::search::scope_miss_owner(store, query, here_id, Some(c), &asked.ctx)
            }
        };
        if let (Some(cost), Some(root)) = (&live_scan, root) {
            note_live_scan(root, cost, false);
        }
        // `-a` can't vouch for a checkout nothing has indexed, and warms only
        // the one it runs in: name the others rather than calling it `warming`
        let incomplete_roots = match asked.scope() {
            Scope::All if !incomplete => store.incomplete_roots().unwrap_or_default(),
            _ => Vec::new(),
        };
        // how far this checkout's index got, as a provisional answer says;
        // on a complete one, an edit it hasn't read
        let continuing = warm_detach_enabled() && warming_ok;
        let partial = incomplete
            .then_some(here.as_deref())
            .flatten()
            .and_then(|r| warming_state(store, r, true, continuing));
        let edited = incomplete && partial.is_none();
        let warming = partial.or_else(|| {
            edited
                .then_some(here.as_deref())
                .flatten()
                .and_then(|r| edits_unread(store, r, true, continuing))
        });
        // A live scan stopped at its budget read only part of the dir: its
        // miss is no more definitive than a partial index's. (A scan standing
        // in for an index being built is `incomplete` already.)
        let scan_cut = !warming_ok && !interrupted && live_scan.as_ref().is_some_and(|c| c.cut);
        let warming = warming.or_else(|| {
            scan_cut.then(|| crate::search::Warming {
                read: live_scan.as_ref().map_or(0, |c| c.files as i64),
                of: None,
                interrupted: true,
                phase: None,
                phase_secs: None,
                hint: SCAN_CUT_HINT.to_string(),
            })
        });
        let verdict = if incomplete || scan_cut {
            Verdict::Warming
        } else {
            Verdict::Miss
        };
        let code = no_match_code(
            out,
            args.echo,
            interrupted,
            verdict,
            warming.as_ref(),
            edited,
            elsewhere.as_deref(),
            &incomplete_roots,
            scan_cut,
        );
        // Counted after the answer, and only here: whether this was a
        // definitive miss or a not-ready one is only known on this path, and
        // counting them as one number overstates how often rq truly finds nothing.
        let _span = crate::profile::span("after: record usage");
        record_usage(store, args, verdict, coverage, false);
        return code;
    }

    // Live if any result the caller sees came from the scan; `hits` is
    // already in its final order, so the first `want` are the ones shown.
    let live = hits
        .iter()
        .take(want)
        .any(|h| h.source == crate::search::Source::Live);
    if let (Some(cost), Some(root)) = (&live_scan, root) {
        note_live_scan(root, cost, live);
    }

    // A hit from a checkout still being indexed says how far the index got,
    // and a top match that isn't `settled` is no answer yet: it goes out as
    // `warming` (exit 2), its hits provisional (D52).
    let continuing = (warm_detach_enabled() && warming_ok)
        .then_some(here.as_deref())
        .flatten();
    // a live scan stands in for the index of a checkout rq is building
    let scanned = here.as_deref().filter(|_| warming_ok);
    disclose_warming(store, &mut hits, here.as_deref(), scanned, continuing);
    let unread = unread(store, name_read);
    // the checkout whose unread files could still beat the top match
    let held_back = hits
        .first()
        .and_then(|top| held_back_by(top, here.as_deref(), &unread))
        .map(str::to_string);
    let provisional = held_back.is_some();
    let verdict = if provisional {
        Verdict::Warming
    } else {
        Verdict::Hit
    };

    // A process's first write can stall for milliseconds on a busy machine
    // (DECISIONS D13), so the ranked list counts itself once it has printed.
    // --open/--web leave by their own exit (--open `exec`s), so they count
    // here. Neither they nor --show act on a provisional match.
    let opening = !provisional && (open || web);
    if opening {
        let _span = crate::profile::span("record usage");
        record_usage(store, args, verdict, coverage, live);
    }

    // Confidence first, while the runner-up is still in hand, then cut to the
    // window the caller asked for — `--show`'s gate reads this, so measuring it
    // over an already-truncated list made `-l 1` unconditionally confident.
    attach_confidence(&mut hits);
    // `--show` asks which definition was meant, a question of ranking, as
    // `--open` does; how much of the tree is read is disclosed, not gated on
    let picks = if show && !provisional {
        pick_shown(args, &hits, &on_disk.unprintable)
    } else {
        Vec::new()
    };
    let left_out = if picks.is_empty() {
        Vec::new()
    } else {
        let mut exists = HashMap::new();
        crate::search::left_out(&hits, &picks, |h| {
            let Some(root) = h.root.as_deref() else {
                return false;
            };
            let file = (root, h.file.as_str());
            if exists.len() >= COUNTED_ON_DISK && !exists.contains_key(&file) {
                return false;
            }
            !*exists.entry(file).or_insert_with(|| {
                let path = std::path::Path::new(root).join(&h.file);
                !matches!(path.try_exists(), Ok(false))
            })
        })
    };
    for hit in &mut hits {
        if let Some(w) = &hit.warming {
            hit.confidence = read_share_confidence(hit.confidence, w);
        }
    }
    if picks.is_empty() {
        hits.truncate(want);
    } else {
        let mut at = 0..;
        hits.retain(|_| at.next().is_some_and(|i| picks.binary_search(&i).is_ok()));
    }
    let total = total.max(hits.len());
    for hit in &mut hits {
        hit.total = total;
        if args.explain {
            hit.explain = Some(
                hit.features
                    .iter()
                    .map(|f| (f.name.to_string(), f.reported()))
                    .collect(),
            );
        }
    }

    // Attach each result's definition line (e.g. `def perform(refund)`) — shown
    // in text output and carried in JSON. Cheap: only the displayed results.
    // What `--show` prints has been read already.
    let _signatures_span = crate::profile::span("signatures");
    if picks.is_empty() {
        for hit in &mut hits {
            hit.body = None;
        }
        on_disk.distrust(store, read_definitions(&mut hits, false));
    }
    drop(_signatures_span);

    // --open/--web: pick the best match (prompting on a TTY with several) and
    // hand off to the editor or browser.
    // Returns before the normal print / warm-join — opening should be snappy,
    // and a launcher `exec`s.
    if opening {
        if out == Output::Text
            && let Some(note) = hits.first().and_then(|h| warming_note(h, here.as_deref()))
        {
            eprintln!("{note}");
        }
        return finish_open(&hits, root, web).map_or_else(Outcome::from, |()| Outcome::Hit);
    }

    if let Some(by) = held_back.as_deref() {
        let warming = warming_state(
            store,
            by,
            Some(by) == here.as_deref(),
            Some(by) == continuing,
        );
        if let Err(failed) = emit_provisional(args, &hits, warming.as_ref(), by, here.as_deref()) {
            return failed.into();
        }
    } else {
        let printed = if picks.is_empty() {
            render_hits(args, &hits, show && on_disk.unprintable.is_empty())
        } else {
            show_definitions(args, &mut hits, &left_out)
        };
        if let Err(failed) = printed {
            return failed.into();
        }
        if out == Output::Text && !on_disk.unprintable.is_empty() {
            let mut files: Vec<String> = (on_disk.unprintable.iter())
                .map(|((_, file), why)| format!("{file} ({why})"))
                .collect();
            files.sort_unstable();
            let named = files[..files.len().min(3)].join(", ");
            let rest = match files.len().saturating_sub(3) {
                0 => String::new(),
                n => format!(" and {n} more"),
            };
            eprintln!("rq: nothing printed from {named}{rest}");
        }
        if out == Output::Text
            && let Some(note) = hits.first().and_then(|h| warming_note(h, here.as_deref()))
        {
            eprintln!("{note}");
        }
    }

    // The budget's number. `total` adds the bookkeeping below, which runs
    // after results are out but still before the process exits.
    crate::profile::mark("first answer");

    // Results are out; stop the in-process warm (it persists as it goes, so a
    // cut pass keeps everything written) and join it — then hand whatever's left
    // to a detached child, which finishes coverage with a budget no foreground
    // query could afford. The shell only ever waits on the answer. Stopped
    // before the bookkeeping below, which would otherwise queue behind the
    // warm's writes while it kept parsing.
    if block {
        INTERRUPTED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    if let Some(h) = indexer {
        let _span = crate::profile::span("after: stop warm");
        let _ = h.join();
    }

    // Before the warm child is spawned below, whose own writes it would
    // otherwise queue behind.
    let span = crate::profile::span("after: record usage");
    record_usage(store, args, verdict, coverage, live);
    drop(span);

    // Collect the refresh started back at setup. It ran alongside the search
    // rather than after it, so by now it has usually finished — and it only
    // ever feeds the *next* query, never this one's ranking, so waiting on it
    // can't reorder what was just printed.
    // Taken, not borrowed: the refresh is one-shot, and a session answering
    // several queries must not re-store a result it already consumed.
    if let Some(refresh) = branch_refresh.take() {
        let _span = crate::profile::span("after: branch refresh");
        refresh.store(store);
    }

    let _ = settle_warm(store, staleness, moved, true, was_warming, warming_ok, root);

    // "no answer yet" (2), whether nothing matched or nothing settled
    verdict.into()
}

/// What a retry of this search would read that this one hasn't.
struct Unread {
    /// More of this checkout, at this root: it isn't complete, and a search
    /// here warms it.
    here: Option<String>,
    /// ...though not a file of it containing the name: this search's warm
    /// read them all.
    name_read: bool,
    /// More of another checkout `-a` reads, at this root, which another
    /// process is indexing.
    elsewhere: Option<String>,
}

/// Which checkout keeps the top match on an index still being filled from
/// answering the query, if any: it answers once nothing a retry would read
/// can beat it. An exact match in the capitals
/// typed answers regardless, though another definition of the name may be
/// unread (the hit says so); a literal match once no file a retry would read
/// can hold the name; a fuzzy or path match once a retry would read nothing.
/// A checkout nothing is indexing, other than this one, is as read as it will
/// get, so its hit answers rather than asking for a retry that can't help (D52).
fn held_back_by<'a>(
    top: &crate::search::Hit,
    here: Option<&str>,
    unread: &'a Unread,
) -> Option<&'a str> {
    let has = |name| top.features.iter().any(|f| f.name == name);
    // the class standing in for a constructor (`constructor_owner`) isn't it
    if has("exact") && has("case") && !has("constructor_owner") {
        return None;
    }
    let literal = crate::search::is_literal(&top.features);
    // the demand walk read this checkout's files, not another's
    let from_here = top.root.as_deref().is_none_or(|r| Some(r) == here);
    let here_read = unread.name_read && literal && from_here;
    unread
        .here
        .as_deref()
        .filter(|_| !here_read)
        .or(unread.elsewhere.as_deref())
}

/// Whether a match can answer before the name's files are all read: an exact
/// one in the capitals typed. Not a constructor call's: the class standing in
/// for its constructor is one hop from the answer, which a reopening of the
/// class in a file not read yet may hold.
fn case_typed(query: &str) -> bool {
    crate::search::literal_leaf(query).is_some_and(|l| l.to_lowercase() != l)
}

/// Whether a later poll could answer before this checkout completes, by
/// [`held_back_by`]'s rule: nothing here is unread, another checkout may still
/// commit an exact match, or — before the name's files are all read — an exact
/// match in the capitals typed (`case_typed`) may be committed, or after it a
/// literal match here could still reach the top. Otherwise only the end of the
/// pass can answer.
fn may_settle_early(
    shown: &[crate::search::Hit],
    here: Option<&str>,
    unread: &Unread,
    case_typed: bool,
) -> bool {
    let literal_here = || {
        shown.iter().any(|h| {
            crate::search::is_literal(&h.features)
                && h.root.as_deref().is_none_or(|r| Some(r) == here)
        })
    };
    unread.here.is_none()
        || unread.elsewhere.is_some()
        || if unread.name_read {
            literal_here()
        } else {
            case_typed
        }
}

/// Whether a search failed because the watch on the warm stopped it.
fn interrupted(e: &rusqlite::Error) -> bool {
    e.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted)
}

/// Whether another poll, after the sleep, costing what the last one did,
/// ends by `deadline`.
pub(super) fn poll_fits(
    now: std::time::Instant,
    deadline: std::time::Instant,
    cost: Duration,
) -> bool {
    now + POLL_INTERVAL + cost <= deadline
}

fn is_complete(store: &Store, root: &std::path::Path) -> bool {
    is_complete_key(store, &root_key(root))
}

fn is_complete_key(store: &Store, key: &str) -> bool {
    store.coverage_status(key).ok().flatten() == Some(Coverage::Complete)
}

/// A checkout other than `here`, not complete yet, that another process is
/// indexing.
fn others_open(store: &Store, here: Option<&str>) -> Option<String> {
    store
        .incomplete_roots()
        .unwrap_or_default()
        .into_iter()
        .find(|r| Some(r.as_str()) != here && store.indexed_by_others(r))
}

/// Whether a process other than this one is indexing the checkout at `root`.
fn others_indexing(store: &Store, root: &std::path::Path) -> bool {
    store.indexed_by_others(&root_key(root))
}

/// Mark each hit from a checkout that isn't fully indexed with how far its
/// index got, which scales every candidate from it alike: a live hit too, from
/// `scanned`, the checkout a live scan stood in for (D52). `continuing`: the
/// checkout this rq leaves a warm behind for.
fn disclose_warming(
    store: &Store,
    hits: &mut [crate::search::Hit],
    here: Option<&str>,
    scanned: Option<&str>,
    continuing: Option<&str>,
) {
    let mut seen: HashMap<String, Option<crate::search::Warming>> = HashMap::new();
    for hit in hits.iter_mut() {
        let root = match hit.source {
            crate::search::Source::Index => hit.root.as_deref(),
            crate::search::Source::Live => scanned,
        };
        let Some(root) = root else {
            continue;
        };
        hit.warming = seen
            .entry(root.to_string())
            .or_insert_with(|| {
                warming_state(store, root, Some(root) == here, Some(root) == continuing)
            })
            .clone();
    }
}

/// How far the index of the checkout at `root` has got, or `None` once it is
/// complete. `here`: the checkout this search runs in, which `rq --index`
/// alone names.
fn warming_state(
    store: &Store,
    root: &str,
    here: bool,
    continuing: bool,
) -> Option<crate::search::Warming> {
    if store.coverage_status(root).ok().flatten() == Some(Coverage::Complete) {
        return None;
    }
    // none yet: dropped, or never read, with no pass registered to fill it
    let checkout = store.checkout(root).ok().flatten();
    let read = checkout.map_or(0, |c| store.checkout_file_count(c.id).unwrap_or(0));
    let span = match checkout {
        Some(c) => tree_span(store, root, c.id),
        None => crate::index::count_span_unheld(std::path::Path::new(root)).map(|s| s as i64),
    };
    Some(warming_of(store, root, here, continuing, read, span))
}

/// The `warming` of a complete checkout a search still calls warming: edits
/// since its index, which a warm has yet to read. It holds every file.
fn edits_unread(
    store: &Store,
    root: &str,
    here: bool,
    continuing: bool,
) -> Option<crate::search::Warming> {
    let checkout = store.checkout(root).ok().flatten()?;
    let read = store.checkout_file_count(checkout.id).unwrap_or(0);
    let mut warming = warming_of(store, root, here, continuing, read, Some(read));
    // as the text says it: an edit to read, not a tree to finish
    let index = index_command(root, here);
    warming.hint = if warming.interrupted {
        format!(
            "an edit isn't indexed, and {}: `{index}` reads it",
            nothing_indexing(here)
        )
    } else {
        format!("an edit isn't indexed yet: ask again, or run `{index}` to read it now")
    };
    Some(warming)
}

fn warming_of(
    store: &Store,
    root: &str,
    here: bool,
    continuing: bool,
    read: i64,
    span: Option<i64>,
) -> crate::search::Warming {
    let interrupted = !continuing && !store.indexed_by_others(root);
    let index = index_command(root, here);
    let hint = if interrupted {
        format!("{}: `{index}` finishes it", nothing_indexing(here))
    } else {
        format!(
            "rq is still indexing {}: ask again for a fuller answer, or run `{index}` to finish it now",
            which_checkout(root, here)
        )
    };
    let phase = store.pass_phase(root);
    crate::search::Warming {
        read,
        of: span.map(|s| s.max(read)),
        interrupted,
        phase: phase.map(|(p, _)| p),
        phase_secs: phase.map(|(_, since)| crate::store::phase_secs(since)),
        hint,
    }
}

/// Files the tree at `root` spans: as the last pass recorded it, or counted
/// now — and kept — for a partial index an older rq left without one.
pub(super) fn tree_span(store: &Store, root: &str, checkout: i64) -> Option<i64> {
    if let Some(span) = store.passes(root).ok().and_then(|(_, span)| span) {
        return Some(span);
    }
    let _span = crate::profile::span("warming: count the tree");
    let span = crate::index::count_span(store, std::path::Path::new(root), checkout)?;
    store.keep_span(root, span);
    Some(span as i64)
}

/// Confidence on a partial index, scaled by the share of the tree read — the
/// files that could hold a better match. Floored in whole hundredths, so it
/// never rounds up to a whole the index can't back. A tree nothing could count
/// backs none of it.
pub(super) fn read_share_confidence(confidence: f64, w: &crate::search::Warming) -> f64 {
    match w.of {
        Some(of) if of > 0 => {
            let hundredths = (confidence * 100.0).round() as i64;
            (hundredths * w.read.min(of) / of) as f64 / 100.0
        }
        _ => 0.0,
    }
}

/// What finishes indexing the checkout at `root`: `rq --index` in the one
/// this search runs in, naming the root anywhere else.
pub(super) fn index_command(root: &str, here: bool) -> String {
    if here {
        "rq --index".to_string()
    } else {
        format!("rq --index {root}")
    }
}

/// The stderr line under a hit from a partial index: how far it got, and
/// whether anything is still filling it.
fn warming_note(hit: &crate::search::Hit, here: Option<&str>) -> Option<String> {
    let w = hit.warming.as_ref()?;
    let read = read_so_far(w);
    Some(if w.interrupted {
        let root = hit.root.as_deref().unwrap_or_default();
        format!(
            "rq: {} ({read}) — another definition may not be indexed yet; `{}` finishes it",
            nothing_indexing(Some(root) == here),
            index_command(root, Some(root) == here)
        )
    } else {
        let root = hit.root.as_deref().unwrap_or_default();
        format!(
            "rq: still indexing {} ({read}) — another definition may not be indexed yet",
            which_checkout(root, Some(root) == here)
        )
    })
}

/// What a partial index nothing is filling says of itself; "that" is
/// another checkout, whose root the `rq --index` beside it names.
fn nothing_indexing(here: bool) -> &'static str {
    if here {
        "nothing is indexing this checkout"
    } else {
        "nothing is indexing that checkout"
    }
}

/// "this checkout", or the one at `root` when the search runs elsewhere.
fn which_checkout(root: &str, here: bool) -> String {
    if here {
        "this checkout".to_string()
    } else {
        format!("the checkout at {root}")
    }
}

/// "N of M files read", or "N files read" when nothing counted the tree,
/// and why `read` stands still when a pass is finishing.
pub(super) fn read_so_far(w: &crate::search::Warming) -> String {
    let files = |n| if n == 1 { "file" } else { "files" };
    let read = match w.of {
        Some(of) => format!("{} of {of} {} read", w.read, files(of)),
        None => format!("{} {} read", w.read, files(w.read)),
    };
    format!("{read}{}", finishing_note(w.phase, w.phase_secs))
}

/// ", finishing a pass (N s)" while a pass is past its reads.
pub(super) fn finishing_note(phase: Option<&str>, secs: Option<i64>) -> String {
    match (phase, secs) {
        (Some(crate::store::FINISHING), Some(secs)) => format!(", finishing a pass ({secs} s)"),
        _ => String::new(),
    }
}

/// Report a top match that isn't settled on an index still being filled:
/// `warming`, as a miss would be, with what was found so far as `provisional`.
/// Text lists them as a hit would, under a note saying they may change.
/// `warming` is how far `by`, the checkout holding the answer back, has got.
fn emit_provisional(
    args: &SearchArgs,
    hits: &[crate::search::Hit],
    warming: Option<&crate::search::Warming>,
    by: &str,
    here: Option<&str>,
) -> Result<(), Failure> {
    // A miss's status object, keys in its order, around hits in a result's.
    #[derive(serde::Serialize)]
    struct Provisional<'a> {
        provisional: &'a [crate::search::Hit],
        query: &'a str,
        status: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        warming: Option<&'a crate::search::Warming>,
    }
    match args.out {
        Output::Json | Output::Ndjson => {
            let obj = Provisional {
                provisional: hits,
                query: args.echo,
                status: Verdict::Warming.status(),
                warming,
            };
            emit_json(args.out, &obj)
        }
        Output::Text => {
            render_hits(args, hits, false)?;
            let state = if warming.is_some_and(|w| w.interrupted) {
                nothing_indexing(Some(by) == here)
            } else {
                "still indexing"
            };
            eprintln!(
                "rq: {state} ({}) — no settled match for {:?} yet, so these may change (run again, or `{}` to finish)",
                warming.map_or_else(String::new, read_so_far),
                args.query,
                index_command(by, Some(by) == here)
            );
            Ok(())
        }
    }
}

/// Live in-memory scan of an untracked (non-git, never-indexed) dir: substring
/// pre-filtered first, then the unfiltered fuzzy retry. Persists nothing.
fn live_fallback(
    tree: &crate::index::LiveTree,
    query: &str,
    limit: usize,
    ctx: &crate::search::Context,
) -> (crate::search::LiveScan, LiveCost) {
    let start = std::time::Instant::now();
    let deadline = start + live_fallback_budget();
    let mut files = 0;
    let mut scan = |prefilter| {
        let mut span = crate::profile::span(if prefilter {
            "live scan: prefiltered"
        } else {
            "live scan: unfiltered"
        });
        let found = crate::search::live_search(
            tree,
            query,
            limit,
            &HashSet::new(),
            Some(deadline),
            prefilter,
            ctx,
        );
        span.note(|| format!("{} files", found.files));
        files += found.files;
        found
    };
    let mut found = scan(true);
    if found.hits.is_empty() {
        found = scan(false);
    }
    let cost = LiveCost {
        files,
        elapsed: start.elapsed(),
        cut: std::time::Instant::now() >= deadline,
    };
    (found, cost)
}

/// What a live scan cost, for its `-v` note.
struct LiveCost {
    files: usize,
    elapsed: Duration,
    /// stopped at its budget, so it may not have read the whole dir
    cut: bool,
}

const SCAN_CUT_HINT: &str = "`rq --index` reads this directory whole";

/// Under `-v`, say that a live scan ran and whether the answer came from it —
/// otherwise invisible, since a live result prints like an indexed one.
fn note_live_scan(root: &std::path::Path, cost: &LiveCost, answered: bool) {
    if !crate::trace::enabled() {
        return;
    }
    let budget = live_fallback_budget();
    let files = match cost.files {
        1 => "1 file".to_string(),
        n => format!("{n} files"),
    };
    let what = if answered {
        "answered from a live scan of"
    } else {
        "no answer from a live scan of"
    };
    let cut = if cost.cut {
        " (stopped at the budget)"
    } else {
        ""
    };
    crate::trace!(
        "{what} {}: {files} in {} ms, budget {} ms{cut}",
        crate::trace::abbrev(root),
        cost.elapsed.as_millis(),
        budget.as_millis(),
    );
}

/// A high-confidence name match: exact, prefix, or the constructor `Foo.new`
/// names (not fuzzy/path-only).
fn strong(h: &crate::search::Hit) -> bool {
    h.features
        .iter()
        .any(|f| matches!(f.name, "exact" | "prefix" | "constructor"))
}

/// The result-quality gates, in order:
/// - relevance: when the query lands a real name match ([`strong`]), drop
///   the scattered fuzzy / path-only near-matches — they're noise next to a
///   solid hit, and rq favors fewer, better results. A purely-fuzzy query (no
///   exact/prefix anywhere) keeps its matches.
/// - scope: a qualified query (`Foo::Bar#baz`) that lands inside the named
///   scope keeps only the in-scope results; if none match, the others stay
///   (the definition may live elsewhere).
fn apply_gates(query: &str, hits: &mut Vec<crate::search::Hit>) {
    if hits.iter().any(strong) {
        hits.retain(strong);
    }
    crate::search::apply_scope_gate(query, hits);
}

/// The post-filters as the search reads them. `--path` values may be
/// absolute or cwd-relative; stored files are repo-root-relative, so they're
/// normalized first or an absolute path would silently filter everything out.
fn post_filter(
    args: &SearchArgs,
    cwd: Option<&std::path::Path>,
    root: Option<&std::path::Path>,
) -> crate::search::Filter {
    let here = cwd.map_or_else(|| PathBuf::from("."), PathBuf::from);
    let base = root.map_or_else(|| here.clone(), PathBuf::from);
    crate::search::Filter {
        kinds: args.kinds.to_vec(),
        langs: args.langs.to_vec(),
        paths: args
            .paths
            .iter()
            .map(|p| repo_relative(&base, &here, p))
            .collect(),
    }
}

/// Report a miss and pick its exit code. Structured callers get a reason, not
/// a bare `[]`/empty: `warming` (retry — index incomplete), `interrupted` (a
/// stopped block), or `no_match` (definitive). Text keeps its human message.
/// Exit 2 = indeterminate (index incomplete), 1 = a definitive miss — both
/// non-zero, so `rq … && …` still reads as "found something".
#[allow(clippy::too_many_arguments)]
fn no_match_code(
    out: Output,
    query: &str,
    interrupted: bool,
    // `Warming` when the index couldn't vouch for the miss
    verdict: Verdict,
    warming: Option<&crate::search::Warming>,
    // the index is complete, but not of an edit since
    edited: bool,
    // Where the unqualified name *does* live, when a scope was named and
    // nothing in it matched. "Not in that scope" and "no such name" are
    // different answers and the second is the less useful one.
    elsewhere: Option<&str>,
    // checkouts `-a` read that aren't fully indexed, so the miss isn't theirs
    incomplete_roots: &[String],
    // a live scan stopped at its budget, so the miss isn't the dir's
    scan_cut: bool,
) -> Outcome {
    let incomplete = verdict == Verdict::Warming;
    // a miss's reason, where structured callers can act on more than the verdict
    let status = if interrupted {
        "interrupted"
    } else if !incomplete && elsewhere.is_some() {
        "scope_not_found"
    } else {
        verdict.status()
    };
    match out {
        Output::Json | Output::Ndjson => {
            // keys sorted, as a status object's are; `warming` in a result's order
            #[derive(serde::Serialize)]
            struct Miss<'a> {
                #[serde(skip_serializing_if = "Option::is_none")]
                found_in: Option<&'a str>,
                #[serde(skip_serializing_if = "<[String]>::is_empty")]
                incomplete: &'a [String],
                query: &'a str,
                status: &'a str,
                #[serde(skip_serializing_if = "Option::is_none")]
                warming: Option<&'a crate::search::Warming>,
            }
            let obj = Miss {
                found_in: elsewhere,
                incomplete: incomplete_roots,
                query,
                status,
                warming,
            };
            let _ = emit_json(out, &obj); // the exit code below carries the miss
        }
        Output::Text if interrupted => {
            eprintln!("rq: indexing interrupted — run again to finish")
        }
        Output::Text if scan_cut => {
            eprintln!(
                "rq: the live scan stopped at its budget — no match for {query:?} yet ({SCAN_CUT_HINT})"
            )
        }
        Output::Text if incomplete => {
            // a retry helps only while something is indexing
            let nothing = warming.is_some_and(|w| w.interrupted);
            let state = match (edited, nothing) {
                (true, false) => "an edit isn't indexed yet".to_string(),
                (true, true) => format!("an edit isn't indexed, and {}", nothing_indexing(true)),
                (false, _) => {
                    let state = if nothing {
                        nothing_indexing(true)
                    } else {
                        "still indexing"
                    };
                    match warming {
                        Some(w) => format!("{state} ({})", read_so_far(w)),
                        None => state.to_string(),
                    }
                }
            };
            let next = match (nothing, edited) {
                (true, true) => "`rq --index` reads it",
                (true, false) => "`rq --index` finishes it",
                (false, _) => "run again, or `rq --index` to finish",
            };
            eprintln!("rq: {state} — no match for {query:?} yet ({next})")
        }
        Output::Text if elsewhere.is_some() => eprintln!(
            "rq: nothing matching {query:?} in that scope — the name is defined elsewhere: {}",
            elsewhere.unwrap_or_default()
        ),
        Output::Text if !incomplete_roots.is_empty() => eprintln!(
            "no matches for {query:?} in what's indexed; these checkouts aren't fully indexed (a search in one indexes it):\n  {}",
            incomplete_roots.join("\n  ")
        ),
        Output::Text => eprintln!("no matches for {query:?}"),
    }
    verdict.into()
}

/// Normalized confidence per hit: match quality scaled by dominance over the
/// other results (needs the whole ranked set). "Best other" is the top score —
/// or the runner-up, for the top hit itself.
fn attach_confidence(hits: &mut [crate::search::Hit]) {
    let (top, second) = hits.iter().fold((None::<f64>, None::<f64>), |(t, s), h| {
        if t.is_none_or(|t| h.score > t) {
            (Some(h.score), t)
        } else if s.is_none_or(|s| h.score > s) {
            (t, Some(h.score))
        } else {
            (t, s)
        }
    });
    for hit in hits.iter_mut() {
        let best_other = if Some(hit.score) == top { second } else { top };
        hit.confidence = crate::search::confidence(
            hit.score,
            crate::search::match_quality(&hit.features),
            best_other,
        );
    }
}

/// Set by the SIGINT handler during an interactive cold-start escalation. The
/// poll loop and the running index pass watch it, so Ctrl-C stops the wait
/// promptly and prints the best partial results instead of killing the process.
static INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn on_sigint(_: libc::c_int) {
    // Async-signal-safe: a lone relaxed atomic store — no allocation, no locks.
    INTERRUPTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Install the SIGINT handler once. Scoped to the escalation path: a normal fast
/// query keeps the default behavior (Ctrl-C kills it outright).
fn install_interrupt_handler() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: a zeroed sigaction is valid (empty mask, no flags), its handler
    // is async-signal-safe, and `Once` keeps the install single-threaded.
    ONCE.call_once(|| unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_sigint as *const () as usize;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut());
    });
}

/// How many files `--show` looks for on disk to count what it left out: a stat
/// each, which over the thousands holding an `initialize` is felt.
const COUNTED_ON_DISK: usize = 300;

/// What a search has checked its hits against the disk for.
#[derive(Default)]
struct OnDisk {
    /// The files read, by checkout root and path in it.
    checked: HashSet<(String, String)>,
    /// Those of them deleted since the index read them.
    gone: HashSet<(String, String)>,
    /// Those `--show` would print from and can't, and why.
    unprintable: HashMap<(String, String), &'static str>,
    /// How often each held other content than the index's rows for it.
    outdated: HashMap<(String, String), u8>,
    /// Those that changed and that no pass reads now, so asking again is no use.
    unfollowed: HashSet<(String, String)>,
    /// Another writer holds the index: nothing more is refreshed, rather than
    /// wait for it file after file.
    blocked: bool,
}

/// What reading the bodies of the matches picked came to.
enum Bodies {
    Read,
    /// Some file can't be printed from: pick without it.
    PickOthers,
    /// Some file isn't as the ranking has it: search again.
    Outdated,
}

/// How many times `--show` searches again for a file whose content isn't what
/// its rows were read from, before it leaves the file out.
const OUTDATED_TRIES: u8 = 3;

impl OnDisk {
    fn key(hit: &crate::search::Hit) -> Option<(String, String)> {
        Some((hit.root.clone()?, hit.file.clone()))
    }

    /// Whether `hit` stands as the disk has it. One of no checkout does.
    fn checked(&self, hit: &crate::search::Hit) -> bool {
        Self::key(hit).is_none_or(|key| self.checked.contains(&key))
    }

    /// Revalidate the files behind `hits` against disk — each in the checkout
    /// it was read from, and once — refreshing any that changed, and noting
    /// any deleted since. Returns true if anything changed (so the caller
    /// re-runs the search).
    fn revalidate<'a>(
        &mut self,
        store: &mut Store,
        hits: impl IntoIterator<Item = &'a crate::search::Hit>,
    ) -> bool {
        let mut by_root: HashMap<String, Vec<String>> = HashMap::new();
        for (root, file) in hits.into_iter().filter_map(Self::key) {
            if self.checked.insert((root.clone(), file.clone())) && !self.blocked {
                by_root.entry(root).or_default().push(file);
            }
        }
        let mut changed = false;
        for (root, files) in by_root {
            let Some(checkout) = store.checkout(&root).ok().flatten() else {
                continue; // live rows: nothing stored to refresh
            };
            let at = std::path::Path::new(&root);
            let rels: Vec<&str> = files.iter().map(String::as_str).collect();
            let Ok(outcomes) = crate::index::refresh_files(store, checkout, at, &rels) else {
                continue;
            };
            for (file, outcome) in files.into_iter().zip(outcomes) {
                match outcome {
                    crate::index::Refresh::Updated => changed = true,
                    // the other writer may have read it in
                    crate::index::Refresh::Unwritten => {
                        self.blocked = true;
                        changed = true;
                    }
                    crate::index::Refresh::Missing => {
                        self.gone.insert((root.clone(), file));
                    }
                    crate::index::Refresh::Unfollowed => {
                        self.unfollowed.insert((root.clone(), file));
                    }
                    crate::index::Refresh::Unchanged => {}
                }
            }
        }
        changed
    }

    /// Fill in the bodies of `picks`, where their files are as the ranking has
    /// them.
    fn read_bodies(
        &mut self,
        store: &mut Store,
        hits: &mut [crate::search::Hit],
        picks: &[usize],
    ) -> Bodies {
        let picked = (hits.iter_mut().enumerate())
            .filter(|(i, _)| picks.binary_search(i).is_ok())
            .map(|(_, h)| h);
        let mut then = Bodies::Read;
        let without = read_definitions(picked, true);
        self.distrust(store, without.iter().cloned());
        for (file, why) in without {
            let why = match why {
                NoText::Unreadable => "unreadable",
                NoText::Gone => {
                    self.gone.insert(file);
                    then = Bodies::Outdated;
                    continue;
                }
                NoText::Changed => {
                    let tries = self.outdated.entry(file.clone()).or_default();
                    *tries += 1;
                    if *tries < OUTDATED_TRIES && !self.blocked && !self.unfollowed.contains(&file)
                    {
                        self.checked.remove(&file);
                        then = Bodies::Outdated;
                        continue;
                    }
                    "changed since rq indexed it"
                }
            };
            self.unprintable.insert(file, why);
            if matches!(then, Bodies::Read) {
                then = Bodies::PickOthers;
            }
        }
        then
    }

    /// Have the files found to hold other content than the index's read again
    /// at the next look, even where an edit kept the mtime the index has.
    fn distrust(
        &mut self,
        store: &mut Store,
        without: impl IntoIterator<Item = ((String, String), NoText)>,
    ) {
        let mut by_root: HashMap<String, Vec<String>> = HashMap::new();
        for (file, why) in without {
            if why == NoText::Changed && !self.blocked && !self.unfollowed.contains(&file) {
                by_root.entry(file.0).or_default().push(file.1);
            }
        }
        for (root, files) in by_root {
            if let Some(checkout) = store.checkout(&root).ok().flatten()
                && let Err(e) = store.forget_mtimes(checkout.id, files.iter().map(String::as_str))
            {
                crate::trace!("{} mtime(s) not forgotten: {e}", files.len());
                self.blocked = true;
            }
        }
    }

    /// Drop the hits in files found deleted, and take them off the total.
    fn drop_gone(&self, found: &mut Matches) {
        if self.gone.is_empty() {
            return;
        }
        let before = found.hits.len();
        (found.hits).retain(|h| Self::key(h).is_none_or(|key| !self.gone.contains(&key)));
        found.total = found.total.saturating_sub(before - found.hits.len());
    }
}

/// Which of `hits`, ranked, `--show` prints in full; none means it lists them.
/// A match in an `unprintable` file isn't printed: the next takes its place
/// when the caller gave a number.
fn pick_shown(
    args: &SearchArgs,
    hits: &[crate::search::Hit],
    unprintable: &HashMap<(String, String), &'static str>,
) -> Vec<usize> {
    let mut picks = Vec::new();
    let mut most = args.want;
    if args.limited {
        picks = crate::search::first_exact(hits, usize::MAX);
    }
    if picks.is_empty() {
        picks = crate::search::to_show(hits, args.want);
        most = usize::MAX;
    }
    if !unprintable.is_empty() {
        picks.retain(|&i| OnDisk::key(&hits[i]).is_none_or(|key| !unprintable.contains_key(&key)));
    }
    picks.truncate(most);
    picks
}

#[cfg(test)]
mod tests {
    use super::{BatchLine, batch_lines};

    /// Another rq can take a file in between this one's search and its print,
    /// after which nothing about the file says the rows in hand are old.
    #[test]
    fn a_row_prints_only_from_the_content_it_was_read_from() {
        let old = "class Widget\n  def go\n    1\n  end\nend\n";
        let (_, dir) = crate::tests::support::indexed("printed-content", "a.rb", old);
        let db = dir.join("rq.db");
        let mut ours = crate::store::Store::open(&db).unwrap();
        crate::index::index_path(&mut ours, &dir).unwrap();
        let search = |store: &crate::store::Store| {
            let ctx = crate::search::Context::default();
            let found = crate::search::search(store, "go", None, None, &ctx, 5);
            found.unwrap().hits
        };
        let mut held = search(&ours);
        std::fs::write(dir.join("a.rb"), format!("# a\n# b\n{old}")).unwrap();
        let mut theirs = crate::store::Store::open(&db).unwrap();
        crate::index::index_path(&mut theirs, &dir).unwrap();

        // checked before the file moved on: reading it says to search again
        let mut on_disk = super::OnDisk::default();
        on_disk.checked.extend(super::OnDisk::key(&held[0]));
        let read = on_disk.read_bodies(&mut ours, &mut held, &[0]);
        assert!(matches!(read, super::Bodies::Outdated));
        assert!(!on_disk.checked(&held[0]));
        assert_eq!(
            (held[0].line, &held[0].body, &held[0].signature),
            (2, &None, &None)
        );
        let mut fresh = search(&ours);
        super::read_definitions(&mut fresh, true);
        assert_eq!(fresh[0].body.as_deref(), Some("  def go\n    1\n  end"));
    }

    #[test]
    fn batch_lines_keep_going_past_a_line_that_is_not_utf8() {
        use BatchLine::Query;
        let q = |s: &str| Query(s.to_string());
        let bad = |line, text: &str| BatchLine::NotUtf8 {
            line,
            text: text.to_string(),
        };
        for (input, want) in [
            (&b"a\nb\n"[..], vec![q("a"), q("b")]),
            (b"a\r\n  \n\tb  ", vec![q("a"), q("b")]),
            (b"a\n\xff\nb\n", vec![q("a"), bad(2, "\u{FFFD}"), q("b")]),
            (b"\n\n\xc3\n", vec![bad(3, "\u{FFFD}")]),
            (b" Wid\xffget \r\n", vec![bad(1, "Wid\u{FFFD}get")]),
            (b"caf\xc3\xa9\n", vec![q("café")]),
            (b"", vec![]),
        ] {
            assert_eq!(batch_lines(input).collect::<Vec<_>>(), want, "{input:?}");
        }
    }

    fn hit(feature: &'static str, root: Option<&str>) -> crate::search::Hit {
        crate::search::Hit {
            name: "Widget".into(),
            kind: "class".into(),
            language: "ruby".into(),
            file: "a.rb".into(),
            root: root.map(Into::into),
            line: 1,
            end_line: Some(1),
            content: None,
            parent: None,
            visibility: None,
            singleton: false,
            repo_identity: "r".into(),
            source: crate::search::Source::Index,
            score: 1.0,
            confidence: 0.0,
            features: vec![crate::search::Feature {
                name: feature,
                value: 1.0,
            }],
            signature: None,
            body: None,
            not_shown: 0,
            declarations: 1,
            also_in: Vec::new(),
            total: 0,
            explain: None,
            warming: None,
        }
    }

    #[test]
    fn only_a_name_in_capitals_can_answer_early() {
        use super::case_typed;
        assert!(case_typed("Gadget"));
        assert!(case_typed("Z::fetch_Widget"));
        assert!(!case_typed("Gadget.new"));
        assert!(!case_typed("gadget"));
        assert!(!case_typed("gadget.new"));
        assert!(!case_typed("Gadget::fetch"));
        assert!(!case_typed("Gad*"));
    }

    #[test]
    fn a_poll_stopped_by_its_watch_reads_as_interrupted_and_nothing_else_does() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let handle = conn.get_interrupt_handle();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            handle.interrupt();
        });
        let endless = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) \
                       SELECT count(*) FROM c";
        let err = conn
            .query_row(endless, [], |r| r.get::<_, i64>(0))
            .unwrap_err();
        stopper.join().unwrap();
        assert!(super::interrupted(&err), "{err}");
        // an interrupt with nothing running leaves the next statement be
        conn.get_interrupt_handle().interrupt();
        let one: i64 = conn.query_row("SELECT 1", [], |r| r.get(0)).unwrap();
        assert_eq!(one, 1);
        let other = conn.execute("SELECT * FROM missing", []).unwrap_err();
        assert!(!super::interrupted(&other), "{other}");
    }

    #[test]
    fn only_fuzzy_matches_after_the_name_is_read_wait_for_completion() {
        use super::{Unread, may_settle_early};
        let unread = |name_read, elsewhere: Option<&str>| Unread {
            here: Some("/here".into()),
            name_read,
            elsewhere: elsewhere.map(Into::into),
        };
        let here = Some("/here");
        let fuzzy = [hit("fuzzy", None), hit("path", None)];
        assert!(!may_settle_early(&fuzzy, here, &unread(true, None), true));
        assert!(!may_settle_early(&[], here, &unread(true, None), true));
        // the name's files aren't all read yet: only an exact match in the
        // capitals typed answers before they are
        assert!(may_settle_early(&fuzzy, here, &unread(false, None), true));
        assert!(!may_settle_early(&fuzzy, here, &unread(false, None), false));
        // nothing here is unread
        let read = Unread {
            here: None,
            name_read: false,
            elsewhere: None,
        };
        assert!(may_settle_early(&fuzzy, here, &read, false));
        // another checkout's indexer may commit an exact match
        assert!(may_settle_early(
            &fuzzy,
            here,
            &unread(true, Some("/there")),
            false
        ));
        // a literal match here, below the top, may yet rise to it
        let below = [hit("fuzzy", None), hit("prefix", Some("/here"))];
        assert!(may_settle_early(&below, here, &unread(true, None), false));
        // ...but not one from a checkout the demand walk didn't read
        let other = [hit("fuzzy", None), hit("exact", Some("/there"))];
        assert!(!may_settle_early(&other, here, &unread(true, None), true));
    }
}
