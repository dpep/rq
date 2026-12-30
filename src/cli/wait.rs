//! Waiting for an answer from an index still being filled: this search's own
//! warm, another process's pass, and when a top match is settled (D52).

use super::*;
use crate::search::Matches;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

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

/// One search's wait. Don't print the first hit off a sparse index — a prefix,
/// fuzzy or path match can be wrong once more is indexed. Hold until the top
/// match is settled; otherwise keep waiting while anyone — this warm or another
/// process's — is still indexing, until the index is complete (a "no matches"
/// is then trustworthy), the budget passes, or — interactively — Ctrl-C.
/// For humans *and* programs alike: correctness beats the first query's
/// latency, and only a genuinely large cold repo waits, once.
pub(super) struct Wait {
    /// How long to wait at most, or `None` for a search that answers from
    /// what the index holds now.
    budget: Option<Duration>,
    /// A human at a plain-text terminal gets a progress line and a graceful
    /// Ctrl-C; piped and `--json` callers wait silently.
    progress: bool,
    /// This search's own warm, when the checkout isn't complete.
    warm: Option<Warm>,
    /// Whether the warm had read every file holding the name when the last
    /// search to finish began.
    name_read: bool,
}

impl Wait {
    /// Decide whether the search waits, and start its warm if so.
    pub(super) fn begin(store: &Store, asked: &Question, active: &[String]) -> Wait {
        let block = asked.warming() && asked.wait.is_some();
        // `-a` reads other checkouts too: one another process is still filling
        // can hold a better match, so the search waits on it as on its own warm
        let follow_others = asked.args.all_repos
            && asked.warms
            && asked.wait.is_some()
            && others_open(store, asked.here.as_deref()).is_some();
        let budget = asked.wait.filter(|_| block || follow_others);
        let progress = budget.is_some() && show_progress(asked.args.out, stderr_interactive());
        if progress {
            install_interrupt_handler();
        }
        let warm = budget
            .filter(|_| block)
            .map(|budget| Warm::start(store, asked, active, budget, progress));
        Wait {
            budget,
            progress,
            warm,
            name_read: false,
        }
    }

    pub(super) fn waits(&self) -> bool {
        self.budget.is_some()
    }

    /// Whether the search warms its own checkout.
    pub(super) fn warms(&self) -> bool {
        self.warm.is_some()
    }

    /// Search, and with an index still being filled, again until it answers.
    pub(super) fn answer(
        &mut self,
        store: &Store,
        asked: &mut Question,
    ) -> crate::store::Result<Matches> {
        let answered = match self.budget {
            Some(budget) => self.poll(store, asked, budget, |a| a.search(store, a.depth)),
            None => asked.search(store, asked.depth),
        };
        if answered.is_err()
            && let Some(warm) = self.warm.take()
        {
            let _ = warm.indexer.join();
        }
        answered
    }

    fn poll(
        &mut self,
        store: &Store,
        asked: &mut Question,
        budget: Duration,
        mut search: impl FnMut(&Question) -> crate::store::Result<Matches>,
    ) -> crate::store::Result<Matches> {
        let running = |warm: &Option<Warm>| warm.as_ref().is_some_and(Warm::running);
        let name_read = |warm: &Option<Warm>| warm.as_ref().is_some_and(Warm::name_read);
        let started = Instant::now();
        // An interactive search waits unbounded (Ctrl-C escapes) unless
        // `--wait` names a bound.
        let bounded = !self.progress || asked.args.wait.is_some();
        let deadline = bounded.then(|| started + budget);
        let fits = |cost| deadline.is_none_or(|d| poll_fits(Instant::now(), d, cost));
        let mut progress = Progress {
            on: self.progress,
            started,
            last: started,
            drew: false,
        };
        // when anyone last committed to the index, so a search stops following
        // an indexer that writes nothing (stopped, or a crashed pass's mark)
        let mut last_version = store.data_version().ok();
        let mut last_write = started;
        // What the last poll cost, when it can't answer ([`may_settle_early`])
        // until our warm ends or its demand walk does: searching meanwhile
        // re-reads a suspended name index (D25) for nothing, so the loop just
        // watches for either, at a tick that costs no search.
        let mut futile: Option<Duration> = None;
        let case_typed = case_typed(asked.args.query);
        let found = loop {
            if let Some(cost) = futile
                && running(&self.warm)
                && name_read(&self.warm) == self.name_read
                && !stopped()
                && !asked.complete(store)
                && !(asked.args.all_repos && others_open(store, asked.here.as_deref()).is_some())
                && fits(cost)
            {
                progress.draw(store, asked.root.as_deref());
                std::thread::sleep(FUTILE_TICK);
                continue;
            }
            // the warm registers a repo it's indexing for the first time, and
            // again under a new id when a `--drop` raced it
            asked.checkout = (asked.root.as_deref()).and_then(|r| checkout_at(store, r));
            // before the search, so every file holding the name is in what it read
            let read = name_read(&self.warm);
            let searched_at = Instant::now();
            let searched = match &self.warm {
                Some(warm) => warm.watch(|| search(asked)),
                None => search(asked),
            };
            let found = match searched {
                Ok(found) => found,
                Err(e) if interrupted(&e) => continue,
                Err(e) => return Err(e),
            };
            let cost = searched_at.elapsed();
            // only now: a search that was stopped read nothing
            self.name_read = read;
            // as of the search's start: a demand walk finishing during it
            // committed files the search may not have read
            let unread = Unread::of(store, asked, self.name_read);
            let shown = asked.shown(&found.hits);
            let here = asked.here.as_deref();
            let answered = shown
                .first()
                .is_some_and(|top| held_back_by(top, here, &unread).is_none());
            let version = store.data_version().ok();
            if version != last_version {
                (last_version, last_write) = (version, Instant::now());
            }
            let own = running(&self.warm);
            let stalled = !own && last_write.elapsed() >= indexer_stall();
            // Our own warm ending says nothing about the index while
            // another process is still filling it.
            let indexing = own
                || !stalled
                    && (here.is_some_and(|key| store.indexed_by_others(key))
                        || unread.elsewhere.is_some());
            let complete = asked.complete(store) && unread.elsewhere.is_none();
            // A poll costs what the last one did (about a second while a
            // cold pass holds the name index), so stop rather than start
            // one that would end past the deadline.
            if answered || complete || !indexing || stopped() || !fits(cost) {
                break found;
            }
            futile = (own && !may_settle_early(&shown, here, &unread, case_typed)).then_some(cost);
            // name the checkout being waited on: ours, or another's
            let other = unread.elsewhere.as_deref().filter(|_| !own);
            let on = other.map(std::path::Path::new).or(asked.root.as_deref());
            progress.draw(store, on);
            std::thread::sleep(POLL_INTERVAL);
        };
        if progress.drew {
            clear_progress();
        }
        Ok(found)
    }

    /// The checkout whose unread files could still beat the answer's `top`
    /// match, which makes it no answer yet ([`held_back_by`]).
    pub(super) fn held_back_by(
        &self,
        store: &Store,
        asked: &Question,
        top: Option<&crate::search::Hit>,
    ) -> Option<String> {
        let unread = Unread::of(store, asked, self.name_read);
        held_back_by(top?, asked.here.as_deref(), &unread).map(str::to_string)
    }

    /// Stop the search's warm and join it. It persists as it goes, so a cut
    /// pass keeps everything written.
    pub(super) fn stop(self) {
        if let Some(warm) = self.warm {
            INTERRUPTED.store(true, Ordering::Relaxed);
            let _ = warm.indexer.join();
        }
    }
}

/// The progress line a wait draws once it is noticeable.
struct Progress {
    on: bool,
    started: Instant,
    last: Instant,
    drew: bool,
}

impl Progress {
    fn draw(&mut self, store: &Store, root: Option<&std::path::Path>) {
        if self.on
            && self.started.elapsed() >= HEADS_UP_DELAY
            && self.last.elapsed() >= PROGRESS_REDRAW
        {
            let checkout = root.and_then(|r| checkout_at(store, r));
            draw_progress(store, checkout, &repo_label(root));
            self.drew = true;
            self.last = Instant::now();
        }
    }
}

/// A search's own pass over its checkout, on a background thread with its own
/// connection: WAL lets it write while the search reads what it has committed
/// so far. It serves only this answer; what it leaves goes to a detached child.
struct Warm {
    indexer: std::thread::JoinHandle<()>,
    /// The indexer finished, so a miss on a small repo returns as soon as it's
    /// indexed, not at the deadline.
    done: Arc<AtomicBool>,
    /// The warm has read every file containing the query's name: from then on
    /// no unread file can hold an exact or prefix match for it.
    name_read: Arc<AtomicBool>,
    /// A search is running, which the watch may interrupt.
    searching: Arc<Mutex<bool>>,
}

impl Warm {
    fn start(
        store: &Store,
        asked: &Question,
        active: &[String],
        budget: Duration,
        progress: bool,
    ) -> Warm {
        crate::trace!(
            "background warm ({budget:?}, progress_ui={progress}, {} jobs)",
            crate::index::parse_jobs()
        );
        let done = Arc::new(AtomicBool::new(false));
        let name_read = Arc::new(AtomicBool::new(false));
        let searching = Arc::new(Mutex::new(false));
        let indexer = {
            let root = asked.root.clone().expect("a checkout to warm");
            let active = active.to_vec();
            let query = asked.args.query.to_string();
            let (done, name_read) = (Arc::clone(&done), Arc::clone(&name_read));
            std::thread::spawn(move || {
                warm_toward(&query, &root, &active, budget, &name_read);
                done.store(true, Ordering::Relaxed);
            })
        };
        let warm = Warm {
            indexer,
            done,
            name_read,
            searching,
        };
        warm.interrupt_stale_polls(store);
        warm
    }

    fn running(&self) -> bool {
        !self.done.load(Ordering::Relaxed)
    }

    fn name_read(&self) -> bool {
        self.name_read.load(Ordering::Acquire)
    }

    /// Run `search` as one [`Self::interrupt_stale_polls`] may stop.
    fn watch<T>(&self, search: impl FnOnce() -> T) -> T {
        let mark = |on| *self.searching.lock().unwrap_or_else(|e| e.into_inner()) = on;
        mark(true);
        let found = search();
        mark(false);
        found
    }

    /// A poll that began before the demand walk or the warm finished can't
    /// answer from what changed, yet on a cold pass's suspended name index it
    /// can run for seconds past it. So either event stops the poll in flight,
    /// and the loop searches again. Only the poll's search: the warm writes on
    /// its own connection, and `searching` brackets the search call alone, so an
    /// interrupt never reaches another statement on this one. The one write a
    /// search can make (rebuilding a dead pass's name index) is one transaction,
    /// which an interrupt rolls back whole.
    fn interrupt_stale_polls(&self, store: &Store) {
        let handle = store.interrupt_handle();
        let searching = Arc::clone(&self.searching);
        let (done, name_read) = (Arc::clone(&self.done), Arc::clone(&self.name_read));
        std::thread::spawn(move || {
            let mut read = false;
            loop {
                let done = done.load(Ordering::Relaxed);
                let now_read = name_read.load(Ordering::Acquire);
                if done || now_read != read {
                    // held while interrupting, so the search can't end and
                    // another statement start in between
                    let searching = searching.lock().unwrap_or_else(|e| e.into_inner());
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
}

/// Index the checkout at `root`, the files `query` points at first, until it
/// is done, `budget` is spent, or the search is answered.
fn warm_toward(
    query: &str,
    root: &std::path::Path,
    active: &[String],
    budget: Duration,
    name_read: &AtomicBool,
) {
    let Ok(mut idx) = open_store() else {
        return;
    };
    // answered, the search stops the warm, and with it any wait on another
    // writer
    let _ = idx.stop_waiting_when(&INTERRUPTED);
    let started = Instant::now();
    loop {
        let left = budget.saturating_sub(started.elapsed());
        let pass = crate::index::index_budgeted_cancellable(
            &mut idx,
            root,
            active,
            left,
            Some(query),
            &INTERRUPTED,
            name_read,
        );
        let Err(e) = pass else { break };
        crate::trace!("warm {}: pass failed: {e}", crate::trace::abbrev(root));
        // A `--drop` raced the pass. Nobody else is indexing the repo now, and
        // the search still wants it: index it again within what's left of the
        // wait.
        if !e.is::<crate::index::Dropped>() || stopped() || left.is_zero() {
            break;
        }
    }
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

impl Unread {
    fn of(store: &Store, asked: &Question, name_read: bool) -> Unread {
        let here = asked.here.as_deref();
        Unread {
            here: here
                .filter(|key| asked.warming() && !is_complete_key(store, key))
                .map(str::to_string),
            name_read,
            elsewhere: (asked.args.all_repos)
                .then(|| others_open(store, here))
                .flatten(),
        }
    }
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

pub(super) fn is_complete_key(store: &Store, key: &str) -> bool {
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

/// Set by the SIGINT handler during an interactive cold-start escalation. The
/// poll loop and the running index pass watch it, so Ctrl-C stops the wait
/// promptly and prints the best partial results instead of killing the process.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Set by the SIGINT handler alone: an answered search sets `INTERRUPTED` too.
static SIGNALLED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_sigint(_: libc::c_int) {
    // Async-signal-safe: relaxed atomic stores — no allocation, no locks.
    INTERRUPTED.store(true, Ordering::Relaxed);
    SIGNALLED.store(true, Ordering::Relaxed);
}

/// Whether the wait was stopped, by Ctrl-C or (once answered) by the search.
pub(super) fn stopped() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
}

/// How long rq has after a Ctrl-C to print what it knows.
const LAST_WORDS: Duration = Duration::from_millis(500);

/// Install the SIGINT handler once. Scoped to the escalation path: a normal fast
/// query keeps the default behavior (Ctrl-C kills it outright).
///
/// The flag is read only between steps, and one statement can run for minutes,
/// so a thread ends rq as the signal would have once [`LAST_WORDS`] is up. A
/// second Ctrl-C meets the default at once.
fn install_interrupt_handler() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: a zeroed sigaction is valid (empty mask, no flags), its handler
        // is async-signal-safe, and `Once` keeps the install single-threaded.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_sigint as *const () as usize;
            action.sa_flags = libc::SA_RESETHAND;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut());
        }
        std::thread::spawn(|| {
            while !SIGNALLED.load(Ordering::Relaxed) {
                std::thread::sleep(FUTILE_TICK);
            }
            std::thread::sleep(LAST_WORDS);
            // SAFETY: SA_RESETHAND put the default action back, which ends the process.
            unsafe { libc::raise(libc::SIGINT) };
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(interrupted(&err), "{err}");
        // an interrupt with nothing running leaves the next statement be
        conn.get_interrupt_handle().interrupt();
        let one: i64 = conn.query_row("SELECT 1", [], |r| r.get(0)).unwrap();
        assert_eq!(one, 1);
        let other = conn.execute("SELECT * FROM missing", []).unwrap_err();
        assert!(!interrupted(&other), "{other}");
    }

    /// The poll that finds the name's files read is the one the watch stops, for
    /// having begun beside the end of that read: the next answers, with no wait
    /// for the warm to end.
    #[test]
    fn a_poll_stopped_as_the_name_is_read_searches_again_at_once() {
        let args = SearchArgs {
            query: "gadget",
            echo: "gadget",
            explain: false,
            out: Output::Json,
            paths: &[],
            kinds: &[],
            langs: &[],
            want: 1,
            limited: true,
            no_wait: false,
            wait: None,
            open: false,
            web: false,
            all_repos: false,
            batch: false,
            show: false,
            anchored: false,
            kind_keyword: false,
        };
        let mut asked = Question {
            args: &args,
            root: Some("/here".into()),
            here: Some("/here".into()),
            coverage: None,
            warms: true,
            checkout: None,
            wait: None,
            ctx: Default::default(),
            top: 2,
            depth: 2,
        };
        let (done, name_read) = (Arc::<AtomicBool>::default(), Arc::<AtomicBool>::default());
        let (answers, answered) = std::sync::mpsc::channel();
        let ending = Arc::clone(&done);
        let mut wait = Wait {
            budget: None,
            progress: false,
            name_read: false,
            warm: Some(Warm {
                // a warm that outlasts the answer, given up on if none comes
                indexer: std::thread::spawn(move || {
                    let _ = answered.recv_timeout(Duration::from_secs(20));
                    ending.store(true, Ordering::Relaxed);
                }),
                done: Arc::clone(&done),
                name_read: Arc::clone(&name_read),
                searching: Default::default(),
            }),
        };
        let mut searches = 0;
        let mut warm_ended = false;
        let store = Store::open_in_memory().unwrap();
        let found = wait.poll(&store, &mut asked, Duration::from_secs(3600), |_| {
            searches += 1;
            let hits = match searches {
                1 => {
                    name_read.store(true, Ordering::Release);
                    Vec::new()
                }
                2 => {
                    let stop = rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT);
                    return Err(rusqlite::Error::SqliteFailure(stop, None));
                }
                _ => {
                    warm_ended = done.load(Ordering::Relaxed);
                    let _ = answers.send(());
                    vec![hit("exact", Some("/here"))]
                }
            };
            Ok(Matches {
                total: hits.len(),
                hits,
                reach: false,
            })
        });
        assert_eq!(found.unwrap().hits.len(), 1);
        assert!(!warm_ended, "sat until the warm ended");
        assert!(wait.name_read, "the answer's search began after the read");
    }

    #[test]
    fn only_fuzzy_matches_after_the_name_is_read_wait_for_completion() {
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
