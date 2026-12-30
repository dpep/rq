//! Filling the index behind an answer: the detached `rq --warm` child, the cleanup a pass starts, and the time budgets.

use super::*;

/// Spawn `rq --warm <root>` fully detached. The child nices itself and is
/// single-flighted per checkout.
pub(super) fn spawn_detached_warm(root: &std::path::Path) {
    spawn_detached("--warm", root);
}

/// Spawn `rq <mode> <path>` fully detached: null stdio and its own process
/// group, so it survives this process and a later Ctrl-C in the terminal
/// can't reach it.
fn spawn_detached(mode: &str, path: &std::path::Path) {
    use std::os::unix::process::CommandExt;
    if !warm_detach_enabled() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(mode)
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0);
    let what = mode.trim_start_matches('-');
    match cmd.spawn() {
        Ok(mut child) => {
            crate::trace!(
                "background {what} (detached): pid {} for {}",
                child.id(),
                crate::trace::abbrev(path)
            );
            if warm_detach_waits() {
                let _ = child.wait();
            }
        }
        Err(e) => crate::trace!("detached {what} failed to spawn: {e}"),
    }
}

/// Once a pass is done: start a cleanup of the store it wrote when one is
/// due (D65). Costs a `meta` read and, when an interval has passed, the free
/// page count; never waits on another writer, and never on the cleanup.
pub(super) fn after_pass(store: &mut Store) {
    // the file this pass wrote, which beside a newer rq's is a side store
    let Some(file) = store.file().map(std::path::Path::to_path_buf) else {
        return;
    };
    if !warm_detach_enabled() {
        return;
    }
    match crate::store::cleanup::start(store, now_unix()) {
        Ok(true) => spawn_detached("--cleanup", &file),
        Ok(false) => {}
        Err(e) => crate::trace!("cleanup: can't tell whether one is due: {e}"),
    }
}

/// Drop scheduling priority, and with `throttle_io` disk I/O too on macOS: a
/// background child stays out of the foreground's way. Best-effort — a
/// failure just means a less polite child.
fn run_in_background(throttle_io: bool) {
    // only macOS can throttle a process's disk I/O
    #[cfg(not(target_os = "macos"))]
    let _ = throttle_io;
    #[cfg(target_os = "macos")]
    unsafe extern "C" {
        // <sys/resource.h>; not in the libc crate. Args below:
        // IOPOL_TYPE_DISK=0, IOPOL_SCOPE_PROCESS=0, IOPOL_THROTTLE=3.
        fn setiopolicy_np(
            iotype: libc::c_int,
            scope: libc::c_int,
            policy: libc::c_int,
        ) -> libc::c_int;
    }
    // SAFETY: plain syscalls on this process with constant arguments; neither
    // touches memory we own.
    unsafe {
        libc::nice(10);
        #[cfg(target_os = "macos")]
        if throttle_io {
            setiopolicy_np(0, 0, 3);
        }
    }
}

/// `rq --cleanup STORE`: the detached child a pass starts once a cleanup is
/// due — one pass over exactly the store that pass wrote (D65), reported
/// only in that store's record (`--storage`) and the trace.
pub(super) fn cmd_cleanup(path: &str) -> ExitCode {
    // Niced, but not throttled: a compaction holds the write lock while it
    // writes, and throttled I/O stretched a full rewrite from 1 s to 37 s,
    // with every writer queued behind it.
    run_in_background(false);
    let mut store = match Store::open_existing(std::path::Path::new(path)) {
        Ok(s) => s,
        Err(e) => {
            crate::trace!("cleanup: can't open {path}: {e}");
            return Failure::Database.into();
        }
    };
    let started = std::time::Instant::now();
    let mut hold = test_hold();
    match crate::store::cleanup::run(&mut store, now_unix(), &mut hold) {
        Ok(done) => crate::trace!(
            "cleanup: {:?}, {} bytes back, indexes {:?} ({} ms)",
            done.compacted,
            done.reclaimed_bytes,
            done.indexes,
            started.elapsed().as_millis()
        ),
        Err(e) => {
            crate::trace!("cleanup failed: {e}");
            return Failure::Database.into();
        }
    }
    ExitCode::SUCCESS
}

/// `RQ_TEST_CLEANUP_HOLD=<file>`: a cleanup that, after its first chunk,
/// creates `<file>.held` and waits while `<file>` exists — so a test can act
/// mid-cleanup without guessing at timing.
fn test_hold() -> impl FnMut() {
    let gate = std::env::var_os("RQ_TEST_CLEANUP_HOLD").map(PathBuf::from);
    let mut held = false;
    move || {
        let Some(gate) = gate.as_ref().filter(|_| !held) else {
            return;
        };
        held = true;
        let mut reached = gate.clone().into_os_string();
        reached.push(".held");
        let _ = std::fs::write(&reached, "");
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while gate.try_exists().unwrap_or(false) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// `rq --warm [PATH]`: the detached child a search re-execs after printing —
/// finishes warming the repo's index in the background. Niced so it stays out
/// of the foreground's way; single-flighted per checkout so a burst of queries
/// runs at most one warmer. Safe (and boring) to run by hand.
pub(super) fn cmd_warm(path: Option<&str>) -> ExitCode {
    run_in_background(true);
    let mut store = match open_store_in_place() {
        Ok(s) => s,
        Err(e) => {
            crate::trace!("warm: can't open the store: {e}");
            return Failure::Database.into();
        }
    };
    let _ = store.wait_out_writers(writer_wait(), None);
    let start = path
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let here = Here::at(&store, &start);
    let root = here.root;
    let key = root_key(&root);
    let me = std::process::id();

    // Single-flight: if another live rq is already warming this checkout, bow out.
    // A dead pid or a stale stamp is a crashed warmer — take over. A claim that
    // can't be made at all means another writer is busy; the next search retries.
    match store.claim_warm_lock(&key, me) {
        Ok(true) => {}
        Ok(false) => {
            crate::trace!(
                "warm {}: another warm holds it",
                crate::trace::abbrev(&root)
            );
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            crate::trace!("warm {}: can't claim it: {e}", crate::trace::abbrev(&root));
            return ExitCode::SUCCESS;
        }
    }

    // A search on a complete repo hands us the staleness check rather than
    // wait on `git status` itself, so most runs end here: nothing moved.
    if here.coverage == Some(Coverage::Complete) {
        let checkout = here.checkout;
        let head = indexed_head(&store, checkout);
        if !worktree_moved(&store, &root, head.as_deref()) {
            crate::trace!("warm: unchanged since indexed, nothing to do");
            // but a database from before the name index has none yet
            if let Some(c) = checkout {
                let _ = store.maintain_name_index(c.repo);
            }
            let _ = store.clear_warm_lock(&key, me);
            return ExitCode::SUCCESS;
        }
    }

    // Sweep until coverage completes or a pass stops making progress (each
    // pass converges — mtime-skips what's done). A search that found this
    // child holding the lock bowed out and told its caller rq is still
    // indexing, so the budget bounds a pass, not the sweep: stopping on it
    // would leave the checkout part-read with nobody indexing it (D52).
    let deadline = std::time::Instant::now() + warm_sweep_cap();
    let active = crate::index::branch_changed_files(&root);
    let mut passed = false;
    loop {
        let remaining = deadline
            .saturating_duration_since(std::time::Instant::now())
            .min(warm_bg_budget());
        // woken past the TTL to find a successor warming: the rest is its
        if remaining.is_zero() || !store.holds_warm_lock(&key, me).unwrap_or(false) {
            break;
        }
        let stats = match crate::index::index_budgeted(&mut store, &root, &active, remaining, None)
        {
            Ok(s) => s,
            Err(e) => {
                crate::trace!(
                    "warm {}: pass failed, stopping: {e}",
                    crate::trace::abbrev(&root)
                );
                break;
            }
        };
        passed = true;
        if store.coverage_status(&key).ok().flatten() == Some(Coverage::Complete)
            || stats.files_indexed == 0
        {
            break;
        }
    }
    let _ = store.clear_warm_lock(&key, me);
    if passed {
        after_pass(&mut store);
    }
    ExitCode::SUCCESS
}

/// Inline warm budget on the search path. A *cap*, not a fixed delay:
/// `index_budgeted` returns the moment a full sweep finishes, so small/medium
/// repos index completely and pay only their real cost. The cap only bites a
/// genuinely huge, never-indexed repo — where a bigger budget buys a much better
/// first answer (a tiny budget can return nothing, since a git repo has no
/// live-scan fallback). 500 ms is a one-time cold-cache cost, trivial next to
/// scanning a large tree from scratch; the detached child and later queries
/// fill in the rest.
pub(super) fn answer_warm_budget() -> Duration {
    env_budget("RQ_ANSWER_BUDGET_MS", 500)
}

/// What `--symbols` adds to the answer budget for its synchronous warm: an
/// outline has no answer to get out of the way of.
pub(super) fn deferred_warm_budget() -> Duration {
    env_budget("RQ_DEFERRED_BUDGET_MS", 250)
}

/// Bound for the git-repo live-scan fallback (index empty, still warming): enough
/// to surface a result the warm hasn't reached, without an unbounded walk.
pub(super) fn live_fallback_budget() -> Duration {
    env_budget("RQ_FALLBACK_BUDGET_MS", 250)
}

/// How long a pass nobody is waiting on — `rq --index`, a warm child — waits
/// out another writer, each time: a cold pass's end rebuilds the name index
/// in one transaction, which on a large repo outlasts a search's busy timeout.
pub(super) fn writer_wait() -> Duration {
    env_budget("RQ_WRITER_WAIT_MS", 30_000)
}

/// Tell the human at the terminal, once, why `rq --index` isn't moving.
pub(super) fn say_waiting() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| eprintln!("rq: waiting for another rq writing the index…"));
}

/// Budget for each pass of the *detached* warm child — generous, because
/// nothing waits on it: the shell got its results and the child runs niced in
/// the background.
fn warm_bg_budget() -> Duration {
    env_budget("RQ_WARM_BUDGET_MS", 20_000)
}

/// How long a warm child sweeps in all. Inside the lock's TTL, so a live
/// child's lock never reads as a crashed one's and lets a second warmer in.
fn warm_sweep_cap() -> Duration {
    Duration::from_secs(crate::store::WARM_LOCK_TTL_SECS as u64 / 2)
}

/// Whether a search hands leftover warming to a detached child (default), or
/// never spawns one (`RQ_WARM_DETACH=0`): the index is then only what a
/// search's own in-process warm reads and `rq --index` writes. Recall runs and
/// tests that stage a half-built index use it.
pub(super) fn warm_detach_enabled() -> bool {
    std::env::var("RQ_WARM_DETACH").map_or(true, |v| v != "0")
}

/// `RQ_WARM_DETACH=wait`: the detached child is spawned as in production,
/// and the search waits for it, so a test sees what the child did without
/// racing it.
fn warm_detach_waits() -> bool {
    std::env::var("RQ_WARM_DETACH").is_ok_and(|v| v == "wait")
}

/// How long a query may block indexing a cold repo before giving up with an
/// honest "still indexing" rather than a false miss. A generous backstop, not the
/// real cost: `index_budgeted` returns the moment the sweep completes, so any
/// normal repo finishes well under it, and an interactive run isn't bounded by it
/// at all (Ctrl-C escapes). It mainly bounds a programmatic caller on a
/// pathologically huge repo — where the partial index still persists for the next
/// query. `RQ_WAIT_BUDGET_MS=0` makes a programmatic caller non-blocking again —
/// it answers immediately from whatever's already indexed.
pub(super) fn wait_budget() -> Duration {
    env_budget("RQ_WAIT_BUDGET_MS", 60_000)
}

/// Read a budget (milliseconds) from an env var, else the default. The env knobs
/// exist mainly for testing — a tiny budget reproduces large-repo warming
/// behavior on a small repo.
pub(super) fn env_budget(var: &str, default_ms: u64) -> Duration {
    let ms = std::env::var(var)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default_ms);
    Duration::from_millis(ms)
}
