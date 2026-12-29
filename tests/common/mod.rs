//! The harness every integration test shares: the built `rq`, run hermetically
//! against a database and a directory of the test's own.

#![allow(dead_code, reason = "each test binary uses its own subset")]

use std::fs;
use std::io::Read;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

/// The built binary, run from `cwd` against the database at `db`. Warming
/// runs as in production, detached child and all, except that rq waits for
/// the child (`RQ_WARM_DETACH=wait`), so it never races a test's asserts or
/// cleanup. A test staging an index nobody is filling sets `=0` (no child);
/// one of a truly detached child removes the variable.
///
/// The wall-clock budgets are generous: a verdict must not depend on how
/// loaded the machine is. A test that probes a budget sets it again.
pub(crate) fn rq_cmd(db: &Path, cwd: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rq"));
    scrub_git(&mut cmd);
    sandbox_home(&mut cmd, db);
    cmd.current_dir(cwd)
        .env("RQ_DB", db)
        .env("RQ_WARM_DETACH", "wait")
        .env("RQ_FALLBACK_BUDGET_MS", GENEROUS_MS)
        .env("RQ_ANSWER_BUDGET_MS", GENEROUS_MS)
        .env("RQ_DEFERRED_BUDGET_MS", GENEROUS_MS);
    cmd
}

/// Keep a test off the user's index: refuse a `db` inside the real default
/// location, and point `HOME` beside `db`, so a test that empties `RQ_DB`
/// gets a default inside its own scratch.
fn sandbox_home(cmd: &mut Command, db: &Path) {
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        let real = Path::new(&home).join(".local/share/rq");
        assert!(
            !db.starts_with(&real),
            "a test would touch the user's index: {}",
            db.display()
        );
    }
    if let Some(dir) = db.parent().filter(|d| d.is_absolute()) {
        cmd.env("HOME", dir);
    }
}

/// A budget no test's tree comes near, but short of hanging a broken run.
const GENEROUS_MS: &str = "20000";

/// `git` in `cwd`, scrubbed like [`rq_cmd`].
pub(crate) fn git_cmd(cwd: &Path) -> Command {
    let mut cmd = Command::new("git");
    scrub_git(&mut cmd);
    cmd.current_dir(cwd);
    cmd
}

/// An inherited `GIT_DIR` and friends (a hook, `git rebase -x`) would point
/// every git call at the outer repo instead of the test's, and the user's own
/// config can sign each commit or ignore a fixture.
fn scrub_git(cmd: &mut Command) {
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(key);
        }
    }
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null");
}

/// The exit code: 1 (a miss), 2 (warming) and 64 (usage) are the contract.
pub(crate) fn code(out: &Output) -> i32 {
    out.status.code().expect("rq exited on a signal")
}

/// Run rq: its exit code and stdout.
pub(crate) fn rq(db: &Path, cwd: &Path, args: &[&str]) -> (i32, String) {
    let (code, out, _) = rq_both(db, cwd, args);
    (code, out)
}

/// Run rq: its exit code, stdout and stderr — `--profile` and `-v` report to
/// stderr so stdout stays exactly the machine-readable result.
pub(crate) fn rq_both(db: &Path, cwd: &Path, args: &[&str]) -> (i32, String, String) {
    let out = rq_cmd(db, cwd).args(args).output().expect("run rq");
    (
        code(&out),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Run rq with extra env and optional piped stdin, killing it after `limit`:
/// its exit code and stdout, or `None` when it hung.
pub(crate) fn rq_bounded(
    db: &Path,
    cwd: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    stdin: Option<&str>,
    limit: Duration,
) -> Option<(i32, String)> {
    use std::io::Write;
    let mut child = rq_cmd(db, cwd)
        .args(args)
        .envs(env.iter().copied())
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("run rq");
    if let Some(input) = stdin {
        // dropped at the end of the statement: the batch sees EOF
        let _ = child
            .stdin
            .take()
            .expect("stdin piped")
            .write_all(input.as_bytes());
    }
    let deadline = Instant::now() + limit;
    let hung = loop {
        if child.try_wait().expect("poll rq").is_some() {
            break false;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            break true;
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    let out = child.wait_with_output().expect("rq exits");
    (!hung).then(|| {
        (
            code(&out),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    })
}

/// Run rq as at a terminal and, once its stderr holds `cue`, call `then` on
/// the running child: a test acts when rq says where it is, not after a guess
/// at how long getting there takes. Its exit code (`None` when it was killed
/// after a minute), stdout and stderr.
pub(crate) fn rq_at_terminal(
    db: &Path,
    cwd: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    cue: &str,
    then: impl FnOnce(&Child),
) -> (Option<i32>, String, String) {
    let mut child = rq_cmd(db, cwd)
        .args(args)
        .env("RQ_ASSUME_INTERACTIVE", "1")
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run rq");
    let mut stderr = child.stderr.take().expect("stderr piped");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        // by the read, not the line: progress redraws one line in place
        let mut buf = [0; 4096];
        while let Ok(n @ 1..) = stderr.read(&mut buf) {
            let _ = tx.send(buf[..n].to_vec());
        }
    });
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut said = Vec::new();
    let mut then = Some(then);
    loop {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(more) => said.extend(more),
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                let _ = child.kill();
                break;
            }
        }
        if String::from_utf8_lossy(&said).contains(cue)
            && let Some(then) = then.take()
        {
            then(&child);
        }
    }
    let out = child.wait_with_output().expect("rq exits");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&said).into_owned(),
    )
}

/// A FIFO at `path`. On drop it releases any reader still blocked opening it,
/// so a hang the test caught doesn't outlive the test.
pub(crate) struct Fifo(pub(crate) PathBuf);

impl Fifo {
    pub(crate) fn new(path: PathBuf) -> Fifo {
        mkfifo(&path);
        Fifo(path)
    }
}

pub(crate) fn mkfifo(path: &Path) {
    let ok = Command::new("mkfifo")
        .arg(path)
        .status()
        .expect("run mkfifo");
    assert!(ok.success(), "mkfifo {}", path.display());
}

impl Drop for Fifo {
    fn drop(&mut self) {
        use std::os::unix::fs::OpenOptionsExt;
        // non-blocking: succeeds only while a reader waits, which it releases;
        // a hung run may then open it again
        for _ in 0..25 {
            let reader = fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&self.0);
            if reader.is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// A fresh temp directory, removed on drop with the database beside it — so
/// a failing assert leaks nothing.
///
/// Both live under one root, `rq-{label}-{pid}-{n}`: the repo is the root's
/// namesake subdirectory, and the database and whatever rq keeps beside it
/// (`-wal`, `-shm`, `.lock`, a set-aside copy) go with the root. The harness
/// never has to know the database's file list.
pub(crate) struct Scratch {
    root: PathBuf,
    dir: PathBuf,
}

impl Scratch {
    /// `n` counts up per process, so two tests that share a label never
    /// share a dir.
    pub(crate) fn new(label: &str) -> Scratch {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("rq-{label}-{}-{n}", std::process::id());
        #[allow(
            clippy::disallowed_methods,
            reason = "the one place a test names the temp dir"
        )]
        let root = std::env::temp_dir().join(&name);
        let _ = fs::remove_dir_all(&root);
        let dir = root.join(&name);
        fs::create_dir_all(&dir).unwrap();
        Scratch { root, dir }
    }

    /// The same directory by its real path: macOS's temp dir is behind a
    /// symlink, and git reports roots resolved.
    pub(crate) fn canonical(mut self) -> Scratch {
        self.dir = self.dir.canonicalize().unwrap();
        self
    }

    /// A database path beside the directory, outside any repo in it.
    pub(crate) fn db(&self) -> PathBuf {
        self.root.join("rq.db")
    }

    /// Another database beside [`Scratch::db`], removed with it.
    pub(crate) fn db_named(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // A detached warm may still be writing beside the database, which
        // fails the removal (not empty); once the root is gone it can't
        // recreate it, since a detached child never makes the database's
        // directory.
        // Bounded generously: a loaded machine can keep a child at it a while.
        for _ in 0..600 {
            match fs::remove_dir_all(&self.root) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                _ => return,
            }
        }
    }
}

impl Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.dir
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.dir
    }
}
