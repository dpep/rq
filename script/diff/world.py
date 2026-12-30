"""One binary's sandbox: its own directory, HOME and RQ_DB, a logical clock for
mtimes, the asks run in it, and what each ask answered and left in the index."""

import hashlib, json, os, re, shutil, signal, sqlite3, subprocess, threading, time

TIMEOUT = 30
OLD, NEW = 1_000_000_000, 4_000_000_000  # 2001 and 2096: see World.stamp

BUDGETS = {  # as tests/common/mod.rs: a verdict must not depend on machine load
    "RQ_FALLBACK_BUDGET_MS": "20000",
    "RQ_ANSWER_BUDGET_MS": "20000",
    "RQ_DEFERRED_BUDGET_MS": "20000",
    "RQ_WAIT_BUDGET_MS": "30000",
    "RQ_JOBS": "2",
}
MODES = {
    # the warm child runs as in production, and the search waits for it, so
    # what it did is compared too and never raced; its "nothing moved" verdict
    # holds for the whole case, or never
    "wait": {"RQ_WARM_DETACH": "wait", "RQ_WARM_RECHECK_MS": "3600000"},
    "always": {"RQ_WARM_DETACH": "wait", "RQ_WARM_RECHECK_MS": "0"},
    # no child: the search alone has to notice the disk moved on
    "off": {"RQ_WARM_DETACH": "0", "RQ_WARM_RECHECK_MS": "3600000"},
}


class Obs:
    """What one ask answered, and the index and usage rows after it."""

    __slots__ = ("label", "parts")

    def __init__(self, label, **parts):
        self.label, self.parts = label, parts

    def __eq__(self, other):
        return self.label == other.label and self.parts == other.parts


class World:
    def __init__(self, binary, home, mode="wait", dump="each"):
        # dump: what to look at after an ask — "each" the whole index, "git"
        # nothing but keep the clock logical, None nothing (a shared tree)
        self.bin, self.home, self.dump = binary, home, dump
        shutil.rmtree(home, ignore_errors=True)
        os.makedirs(home)
        self.dir = f"{home}/repo"
        self.db = f"{home}/rq.db"
        self.seen, self.tick, self.held = [], 0, None
        self.kept_young, self.git_tick = time.time(), 0
        self.starved = False
        base = {
            k: v
            for k, v in os.environ.items()
            if not k.startswith(("GIT_", "RQ_")) and k in ("PATH", "TMPDIR", "LANG", "USER")
        }
        self.git_env = base | {
            "HOME": home,
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_SYSTEM": "/dev/null",
            "TZ": "UTC",
        }
        self.env = self.git_env | BUDGETS | MODES[mode] | {"RQ_DB": self.db, "RQ_CALLER": "diff"}

    # -- the clock ----------------------------------------------------------
    # Recency ranks by age against the wall clock, continuously, so real mtimes
    # would score the two runs apart. A date long past always scores 0 and a
    # future one always the full boost; ticks keep every write distinct.
    def stamp(self, path, when="old"):
        self.tick += 1
        t = (NEW if when == "new" else OLD) + self.tick * 10
        os.utime(path, (t, t), follow_symlinks=False)

    def restamp(self, git_only=False):
        """Give whatever git (or rq's `git status`) just wrote a logical mtime.
        `.git/HEAD` and `index` too: rq stamps its branch cache with their
        mtimes in whole seconds, which real time would make a coin toss."""
        now = time.time()
        wall = lambda p: abs(os.lstat(p).st_mtime - now) < 86400
        for top, dirs, files in os.walk(f"{self.dir}/.git" if git_only else self.home):
            if "/.git" in top:
                files = [f for f in files if f in ("HEAD", "index")]
            elif top == self.home:
                files = []
            for f in sorted(files):
                p = f"{top}/{f}"
                if wall(p) and "/.git" in top:
                    # its own ticks: how often git rewrites its index can turn
                    # on which of two gits got its lock. Later than any file,
                    # or git calls the file racily clean and rewrites it again.
                    self.git_tick += 1
                    t = NEW + 10**8 + self.git_tick * 10
                    os.utime(p, (t, t))
                elif wall(p):
                    self.stamp(p, "new" if hash_of(f) % 2 else "old")
            dirs[:] = sorted(d for d in dirs if d != "objects" and not os.path.islink(f"{top}/{d}"))

    # -- the disk -----------------------------------------------------------
    def path(self, rel):
        return rel if rel.startswith("/") else f"{self.dir}/{rel}"

    def write(self, rel, text, when="old"):
        """`when`: old | new | keep (the mtime it had) | now."""
        p = self.path(rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        kept = os.stat(p).st_mtime_ns if when == "keep" else None
        with open(p, "wb") as f:
            f.write(text if isinstance(text, bytes) else text.encode())
        if kept:
            os.utime(p, ns=(kept, kept))
        elif when != "now":
            self.stamp(p, when)

    def read(self, rel):
        with open(self.path(rel), encoding="utf8", errors="surrogateescape") as f:
            return f.read()

    def edit(self, rel, old, new, when="old"):
        text = self.read(rel)
        assert old in text, f"{old!r} not in {rel}"
        self.write(rel, text.replace(old, new).encode("utf8", "surrogateescape"), when)

    def shift(self, rel, when="old", n=3):
        """Move every definition down `n` lines."""
        mark = "// pad\n" if rel.endswith((".rs", ".go", ".ts", ".js")) else "# pad\n"
        self.write(rel, (mark * n + self.read(rel)).encode("utf8", "surrogateescape"), when)

    def rm(self, rel):
        p = self.path(rel)
        shutil.rmtree(p) if os.path.isdir(p) and not os.path.islink(p) else os.unlink(p)

    def mv(self, a, b):
        os.makedirs(os.path.dirname(self.path(b)), exist_ok=True)
        os.rename(self.path(a), self.path(b))

    def chmod(self, rel, mode):
        os.chmod(self.path(rel), mode)

    def git(self, *args, at=None):
        self.tick += 1
        date = f"{OLD + self.tick * 10} +0000"
        env = self.git_env | {
            f"GIT_{who}_{what}": v
            for who in ("AUTHOR", "COMMITTER")
            for what, v in (("NAME", "t"), ("EMAIL", "t@example.com"), ("DATE", date))
        }
        subprocess.run(
            ["git", *args], cwd=at or self.dir, env=env, check=True, capture_output=True
        )
        self.restamp()

    def git_init(self, at=None):
        self.git("init", "-q", "-b", "main", "--template=", at=at)
        # by mtime and size alone: ctime, a wall-clock second here, would make
        # noticing an edit that kept both depend on when it was made
        self.git("config", "core.trustctime", "false", at=at)
        self.git("config", "core.checkStat", "minimal", at=at)
        # nothing in the background that packs objects while a tree is copied
        self.git("config", "gc.auto", "0", at=at)
        self.git("config", "maintenance.auto", "false", at=at)

    def commit(self, at=None, *extra):
        self.git("add", "-A", at=at)
        self.git("commit", "-q", "--allow-empty", "-m", "c", *extra, at=at)

    def forget(self):
        """No index at all, as on a new machine."""
        for f in (self.db, self.db + "-wal", self.db + "-shm"):
            if os.path.exists(f):
                os.unlink(f)

    def settle(self):
        """A miss waits for the whole tree, so what follows meets a finished
        index however fast this machine is."""
        self.ask("no_such_thing", early=True)

    # -- the index file -----------------------------------------------------
    def sql(self, statement, *args):
        conn = sqlite3.connect(self.db, timeout=10)
        conn.execute(statement, args)
        conn.commit()
        conn.close()

    def keep_young(self):
        """rq recomputes a branch's changed files 15 s after it last did: on a
        busy machine a case can take that long on one side only. Date the list
        as if just made; a case that wants it old dates it so itself."""
        self.kept_young = time.time()
        if self.held or not os.access(self.home, os.W_OK) or not os.path.exists(self.db):
            return
        conn = sqlite3.connect(self.db, timeout=1)
        try:
            for key, value in conn.execute("SELECT key, value FROM meta WHERE key LIKE 'branch_files:%'").fetchall():
                stamp, at, *files = value.split("\n")
                at = ":".join([str(int(time.time())), *at.split(":")[1:]])
                conn.execute("UPDATE meta SET value = ? WHERE key = ?", ("\n".join([stamp, at, *files]), key))
            conn.commit()
        except sqlite3.Error:
            pass  # no such table yet, or not ours to write
        finally:
            conn.close()

    def lock(self):
        self.held = sqlite3.connect(self.db, isolation_level=None, check_same_thread=False)
        self.held.execute("BEGIN IMMEDIATE")

    def unlock(self):
        if self.held:
            self.held.execute("COMMIT")
            self.held.close()
            self.held = None

    def mark_pass(self, root, phase=None):
        """Another live rq (this process) is indexing `root`."""
        me, now = os.getpid(), str(int(time.time()))
        self.sql("INSERT OR REPLACE INTO meta VALUES (?, ?)", f"pass:{root}:{me}", now)
        if phase:
            self.sql(
                "INSERT OR REPLACE INTO meta VALUES (?, ?)", f"phase:{root}:{me}", f"{phase}:{now}"
            )

    # -- asking -------------------------------------------------------------
    def norm(self, text):
        # the two sandboxes differ in one letter of their path
        text = text.replace(self.home, "$W")
        # how long a pass has been finishing, in seconds of wall clock
        text = re.sub(r"finishing a pass \(\d+ s\)", "finishing a pass (N s)", text)
        return re.sub(r'("phase_secs": ?)\d+', r"\1N", text)

    @staticmethod
    def norm_trace(text):
        # durations, the child's pid, and a throttled count of progress
        text = re.sub(r"\b[\d.]+ ?(ms|µs|s)\b", r"N \1", text)
        if text.startswith('{"total_ms"'):  # --profile: which phases ran, not when each ended
            text = "\n".join(sorted({p["name"] for p in json.loads(text)["phases"]}))
        return re.sub(r"pid \d+", "pid N", text)

    def run(self, args, cwd=None, stdin=None, env=None, cwd_abs=None):
        at = cwd_abs or (f"{self.dir}/{cwd}" if cwd else self.dir)
        proc = subprocess.Popen(
            [self.bin, *args],
            cwd=at,
            env=self.env | (env or {}),
            stdin=subprocess.PIPE if stdin is not None else subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )
        try:
            out, err = proc.communicate(
                stdin.encode("utf8", "surrogateescape") if stdin is not None else None, TIMEOUT
            )
            return proc.returncode, out, err
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, signal.SIGKILL)
            proc.communicate()
            self.seen.append(Obs(self.norm(f"rq {' '.join(args)}"), exit="HUNG"))
            raise TimeoutError(f"rq hung past {TIMEOUT} s") from None

    def ask(self, *args, cwd=None, stdin=None, env=None, cwd_abs=None, note="", early=False):
        """`early`: a waiting search of a tree not yet indexed, which answers
        when its name's files are read, wherever the rest of the pass is. How
        far that was (and the confidence it scales) is timing; the answer isn't."""
        code, out, err = self.run(args, cwd, stdin, env, cwd_abs)
        out, err = (self.norm(b.decode("utf8", "backslashreplace")) for b in (out, err))
        label = f"{note}rq {' '.join(args)}" + (f" <<< {stdin!r}" if stdin is not None else "")
        parts = {"exit": code, "stdout": out, "stderr": err}
        if "-v" in args or "--profile" in args:
            parts["trace"] = self.norm_trace(parts.pop("stderr"))
        if early:
            out = re.sub(r',?"warming":\{[^{}]*\}', "", out)
            parts["stdout"] = re.sub(r'"confidence":[\d.]+', '"confidence":N', out)
            parts["stderr"] = re.sub(r"rq: (still|nothing is) indexing .*\n", "", err)
        self.observe(label, parts, index=not early)
        return code, out

    def observe(self, label, parts, index=True):
        if self.dump and time.time() - self.kept_young > 4:
            self.keep_young()
        if self.dump == "git":
            self.restamp(git_only=True)
        elif self.dump:
            self.restamp()
            parts["usage"], parts["index"] = self.state()
            if not index:
                del parts["index"]
        self.seen.append(Obs(self.norm(label), **parts))

    def look(self, label):
        """The usage rows and the index as they stand."""
        parts = dict(zip(("usage", "index"), self.state()))
        self.seen.append(Obs(label, **parts))

    def note(self, what):
        """A disk change, so a report reads as a script."""
        self.seen.append(Obs(f"-- {what}"))

    def at_terminal(self, *args, cue=None, then=None):
        """Asked as from a terminal; once stderr holds `cue`, `then` acts on the
        running child. Its progress line redraws on a clock, so what it said is
        compared as the lines it drew, once each, without their counts."""
        proc = subprocess.Popen(
            [self.bin, *args], cwd=self.dir, env=self.env | {"RQ_ASSUME_INTERACTIVE": "1"},
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True,
        )
        guard = threading.Timer(TIMEOUT, lambda: os.killpg(proc.pid, signal.SIGKILL))
        guard.start()
        said = b""
        while chunk := os.read(proc.stderr.fileno(), 4096):
            said += chunk
            if then and cue.encode() in said:
                then(proc)
                then = None
        out = proc.stdout.read().decode()
        proc.wait()
        guard.cancel()
        proc.stdout.close(), proc.stderr.close()
        said = re.sub(r"\x1b\[[0-9;]*[A-Za-z]", "", self.norm(said.decode()))
        drawn = sorted({re.sub(r"\d+", "N", s).strip() for s in re.split(r"[\r\n]", said)} - {""})
        self.seen.append(
            Obs(self.norm(f"at a terminal: rq {' '.join(args)}"), exit=proc.returncode, stdout=self.norm(out),
                stderr="\n".join(drawn), cue="missed" if then else "seen")
        )

    def session(self, args, steps, cwd=None):
        """A batch held open: ask a line, read its row, change the disk, ask on.
        `args` keep it to a row a line (`-l 1`)."""
        proc = subprocess.Popen(
            [self.bin, *args],
            cwd=f"{self.dir}/{cwd}" if cwd else self.dir,
            env=self.env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )
        guard = threading.Timer(TIMEOUT, lambda: os.killpg(proc.pid, signal.SIGKILL))
        guard.start()
        try:
            for step in steps:
                if callable(step):
                    time.sleep(0.1)  # rq counts the last line after printing it
                    step()
                    # rq asks git again once a line kept it waiting as long as
                    # asking took: a few ms, so this is far past it
                    time.sleep(0.25)
                    continue
                proc.stdin.write(step.encode() + b"\n")
                proc.stdin.flush()
                row = proc.stdout.readline().decode("utf8", "backslashreplace")
                self.seen.append(Obs(f"batch line {step!r}", stdout=self.norm(row)))
            out, err = proc.communicate()
        finally:
            guard.cancel()
        self.observe(
            "batch end",
            {"exit": proc.returncode, "stdout": self.norm(out.decode()), "stderr": self.norm(err.decode())},
        )

    # -- what the index was left holding -------------------------------------
    def state(self):
        """The usage rows, and the index's content by meaning: no row ids, no
        wall-clock columns, unordered sets sorted."""
        if not os.path.exists(self.db):
            return "no database", "no database"
        try:
            conn = sqlite3.connect(f"file:{self.db}?mode=ro", uri=True, timeout=10)
            conn.text_factory = lambda b: b.decode("utf8", "backslashreplace")
            try:
                return self.read_state(conn)
            finally:
                conn.close()
        except sqlite3.Error as e:
            return f"unreadable: {e}", f"unreadable: {e}"

    def read_state(self, conn):
        q = lambda s: conn.execute(s).fetchall()
        lines = lambda rows: self.norm("\n".join(sorted(json.dumps(r) for r in rows)))
        usage = lines(  # without `day`: a run may cross midnight
            q(
                "SELECT source, flags, sum(searches), sum(misses), sum(warming),"
                " sum(on_complete), sum(live) FROM usage_daily GROUP BY source, flags"
            )
        )
        roots = dict(q("SELECT id, root_path FROM checkouts"))
        rows = [("checkout", r) for r in roots.values()]
        rows += [
            ("held", *r)
            for r in q(
                "SELECT c.root_path, cf.path, f.content_hash, cf.mtime, cf.git_ts"
                " FROM checkout_files cf JOIN files f ON f.id = cf.file_id"
                " JOIN checkouts c ON c.id = cf.checkout_id"
            )
        ]
        rows += [
            ("file", *r)
            for r in q(
                "SELECT r.identity, f.path, f.content_hash, f.language, f.generated"
                " FROM files f JOIN repositories r ON r.id = f.repository_id"
            )
        ]
        rows += [
            ("symbol", *r)
            for r in q(
                "SELECT f.path, f.content_hash, s.name, s.kind, s.line, s.end_line, s.parent,"
                " s.visibility, s.stub, s.singleton FROM symbols s JOIN files f ON f.id = s.file_id"
            )
        ]
        rows += [
            ("coverage", *r)
            for r in q(
                "SELECT c.root_path, scope, files_seen, files_indexed, status FROM coverage"
                " JOIN checkouts c ON c.id = checkout_id"
            )
        ]
        for key, value in q("SELECT key, value FROM meta"):
            kind, _, of = key.partition(":")
            if kind in ("created_by", "schema_by", "cleanup"):
                continue  # versions, and when a cleanup last looked
            if kind in ("head", "edited", "git_ts_head"):
                of = roots.get(int(of), f"no checkout {of}") if of.isdigit() else of
            if kind == "edited":
                value = sorted(value.splitlines())  # a set
            elif kind == "branch_files":
                value = sorted(value.splitlines()[2:])  # after its git stamp and its cost
            elif kind == "warm_verified":
                value = value.splitlines()[1:3]  # between when, and .git/index's mtime
            elif kind == "phase":
                value, of = value.split(":")[0], of.rpartition(":")[0]
            elif kind in ("pass", "warm_lock"):
                value, of = "held", of.rpartition(":")[0] if kind == "pass" else of
            elif kind == "retired_id":
                value = ""
            rows.append(("meta", kind, of, value))
        return usage, lines(rows)

    def close(self):
        self.unlock()
        for top, dirs, files in os.walk(self.home):  # undo the chmods, or rmtree fails
            for d in dirs:
                if not os.path.islink(f"{top}/{d}"):
                    os.chmod(f"{top}/{d}", 0o755)
        shutil.rmtree(self.home, ignore_errors=True)


def hash_of(text):
    """Python's own hash() is seeded per process."""
    return int.from_bytes(hashlib.sha1(text.encode()).digest()[:4], "big")
