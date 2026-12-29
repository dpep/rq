//! A `--drop` fired while a pass is still enumerating the tree (D64). A `git`
//! shim on the pass's `PATH` holds it inside its enumeration (`git ls-files`)
//! until the drop has answered, so the window is deterministic rather than a
//! few milliseconds wide.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use common::{Scratch, code, git_cmd, rq_both, rq_cmd};

/// Lets the held `git ls-files` go on however the test ends.
struct Gate(PathBuf);

impl Gate {
    fn entered(&self) -> bool {
        self.0.join("entered").try_exists().unwrap()
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        let _ = fs::write(self.0.join("release"), "");
    }
}

fn shim(bin: &Path) {
    fs::create_dir_all(bin).unwrap();
    let path = bin.join("git");
    fs::write(
        &path,
        r#"#!/bin/sh
case " $* " in
  *" ls-files "*)
    if [ ! -e "$RQ_TEST_GATE/entered" ]; then
      : > "$RQ_TEST_GATE/entered"
      while [ ! -e "$RQ_TEST_GATE/release" ]; do sleep 0.01; done
    fi ;;
esac
PATH="$RQ_TEST_REAL_PATH" exec git "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A committed repo holding `class Widget`, and its database.
fn repo(label: &str) -> (Scratch, PathBuf, PathBuf) {
    let scratch = Scratch::new(label).canonical();
    let dir = scratch.join("repo");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    for args in [
        &["init", "-q"][..],
        &["add", "-A"],
        &[
            "-c",
            "user.email=t@e.st",
            "-c",
            "user.name=t",
            "commit",
            "-qm",
            "c",
        ],
    ] {
        assert!(git_cmd(&dir).args(args).status().unwrap().success());
    }
    let db = scratch.db();
    (scratch, dir, db)
}

/// `rq` with `args`, held inside its enumeration until the gate drops.
fn held(scratch: &Scratch, dir: &Path, db: &Path, args: &[&str]) -> (Gate, Child) {
    let bin = scratch.join("bin");
    shim(&bin);
    let gate = Gate(scratch.join("gate"));
    fs::create_dir_all(&gate.0).unwrap();
    let real = std::env::var("PATH").unwrap_or_default();
    let mut child = rq_cmd(db, dir)
        .args(args)
        .env("PATH", format!("{}:{real}", bin.display()))
        .env("RQ_TEST_REAL_PATH", &real)
        .env("RQ_TEST_GATE", &gate.0)
        .env("RQ_WARM_DETACH", "0")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !gate.entered() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "finished without enumerating through git"
        );
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "never enumerated"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    (gate, child)
}

#[test]
fn a_drop_while_an_index_enumerates_is_refused() {
    let (scratch, dir, db) = repo("drop-enum");
    let (gate, mut index) = held(&scratch, &dir, &db, &["--index"]);

    let (dropped, out, err) = rq_both(&db, &dir, &["--drop"]);
    drop(gate);
    let status = index.wait().unwrap();
    assert_eq!(
        dropped, 75,
        "the enumerating pass holds the checkout: {out}{err}"
    );
    assert!(status.success(), "the index finishes undisturbed");

    let out = rq_cmd(&db, &dir).args(["--drop"]).output().unwrap();
    assert_eq!(code(&out), 0, "and once it has, the drop goes ahead");
}

/// A drop that read the marks before the search's pass left its own ends that
/// pass, and nothing else is indexing: the search indexes again within its
/// wait, rather than give up as `warming`.
#[test]
fn a_cold_search_outlasts_a_drop_under_its_pass() {
    let (scratch, dir, db) = repo("drop-search");
    let (gate, search) = held(&scratch, &dir, &db, &["Widget", "--json"]);

    // registered since, so the dropped checkout comes back under a new row id
    let other = scratch.join("other");
    fs::create_dir_all(&other).unwrap();
    assert_eq!(rq_both(&db, &other, &["--index"]).0, 0);
    let unmarked = rusqlite::Connection::open(&db)
        .unwrap()
        .execute("DELETE FROM meta WHERE key LIKE 'pass:%'", [])
        .unwrap();
    assert_eq!(unmarked, 1, "the search's pass is under way");
    let (dropped, out, err) = rq_both(&db, &dir, &["--drop"]);
    assert_eq!(dropped, 0, "{out}{err}");
    assert!(out.starts_with("dropped"), "{out}");
    drop(gate);

    let found = search.wait_with_output().unwrap();
    let answer = String::from_utf8_lossy(&found.stdout);
    assert_eq!(code(&found), 0, "{answer}");
    assert!(answer.contains("a.rb"), "{answer}");
}
