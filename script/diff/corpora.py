"""Part A: real repos, asked as they stand, and copies of them edited."""

import os, random, re, shutil, sqlite3, subprocess

from world import NEW, OLD, World, hash_of

LIB = os.path.expanduser("~/code/lib")
REPOS = {
    "discourse": "ruby/discourse",
    "mastodon": "ruby/mastodon",
    "rails": "ruby/rails",
    "django": "python/django",
    "express": "js/express",
    "trekr": "rust/trekr",
}
J = "-J"


def prepare(name, store, rq):
    """A copy of the repo's HEAD, kept between runs and never edited: fixed
    dates, and two commits on a branch so commit recency and changed files
    both split it. The original is only read."""
    at = f"{store}/{name}"
    if os.path.exists(f"{at}/.git/ready"):
        return at
    shutil.rmtree(at, ignore_errors=True)
    os.makedirs(at)
    archive = subprocess.Popen(
        ["git", "-C", f"{LIB}/{REPOS[name]}", "archive", "HEAD"], stdout=subprocess.PIPE
    )
    subprocess.run(["tar", "-x", "-C", at], stdin=archive.stdout, check=True)
    assert archive.wait() == 0
    # rq orders two definitions of one name on one line by chance (a sort whose
    # ties fall back to hash order), BASE from run to run: leave their files out
    w = World(rq, f"{store}/.{name}-git", dump=None)
    w.dir = at
    w.ask("--index")
    conn = sqlite3.connect(w.db)
    tied = conn.execute(
        "SELECT DISTINCT f.path FROM symbols s JOIN files f ON f.id = s.file_id"
        " GROUP BY f.path, s.name, s.line HAVING count(*) > 1"
    ).fetchall()
    conn.close()
    for (rel,) in tied:
        os.unlink(f"{at}/{rel}")
    late = []
    for top, dirs, files in os.walk(at):
        for f in files:
            p = os.path.join(top, f)
            rel = os.path.relpath(p, at)
            when = NEW if hash_of("m" + rel) % 10 == 0 else OLD
            os.utime(p, (when, when), follow_symlinks=False)
            if hash_of("c" + rel) % 25 == 0:
                late.append(rel)
    # no restamp here: every mtime is set, and git's own files are read only
    w.restamp = lambda git_only=False: None
    w.git_init()
    w.git("add", "-f", "-A")
    for i in range(0, len(late), 500):
        w.git("rm", "-q", "--cached", "--", *late[i : i + 500])
    w.git("commit", "-q", "-m", "one")
    w.git("checkout", "-q", "-b", "feature")
    w.git("add", "-f", "-A")
    w.tick = (NEW - OLD) // 10
    w.git("commit", "-q", "-m", "two")
    w.git("status")
    w.close()
    # past every date in the tree, or git counts the newest files as racily
    # clean and rewrites the index under both builds each time rq asks it
    os.utime(f"{at}/.git/index", (NEW + 10**8, NEW + 10**8))
    with open(f"{at}/.git/ready", "w") as f:
        f.write(f"{len(tied)} files left out\n")
    return at


def definitions(db):
    conn = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
    rows = conn.execute(
        "SELECT DISTINCT s.name, s.kind, s.parent, f.path, s.line FROM symbols s"
        " JOIN files f ON f.id = s.file_id ORDER BY 4, 5, 1, 2, 3"
    ).fetchall()
    conn.close()
    return rows


def spell(r, name, kind, parent):
    """`name` as someone might type it."""
    leaf = (parent or "").replace("::", ".").split(".")[-1]
    n = len(name)
    i = r.randrange(max(1, n - 1))
    return r.choice(
        [
            name,
            name,
            name[: max(3, n * 2 // 3)],
            name[0] + re.sub("[aeiou_]", "", name[1:]),
            name[:i] + name[i + 1 : i + 2] + name[i : i + 1] + name[i + 2 :],
            name.lower() if name != name.lower() else name.upper(),
            name + "Zqx",
            f"{leaf}#{name}" if leaf else name,
            f"{parent}::{name}" if parent else name,
            f"NoSuchOwner#{name}",
            f"{name}.new" if kind in ("class", "struct") else name,
            f"{name[:2]}*{name[-3:]}",
            re.sub(r"(?<=[a-z])(?=[A-Z])|_", " ", name).strip().replace(" ", "-"),
        ]
    )


def questions(rows, seed, count, root):
    """`count` asks over names the repo defines, all drawn from `seed`."""
    r = random.Random(seed)
    # half drawn by name, so one spelled in a thousand files isn't every other
    names = sorted({row[0]: row for row in rows}.items())
    draw = lambda: r.choice(names)[1] if r.random() < 0.5 else r.choice(rows)
    word = lambda: spell(r, *draw()[:3])
    for _ in range(count):
        name, kind, parent, path, line = draw()
        q = spell(r, name, kind, parent)
        q = "x" + q if q.startswith("-") else q
        top = path.split("/")[0]
        near = draw()
        flags = r.choice(
            [
                [],
                [J],
                ["--json"],
                [J, "-l", "1"],
                [J, "-l", "0"],
                ["-l", "3"],
                ["-l", "0"],
                ["--show"],
                ["--show", J],
                ["--show", "-l", "2"],
                ["--show", "-l", "0", J],
                ["--explain", J],
                ["--explain"],
                ["-k", kind, J],
                ["-k", r.choice(["class", "method,class", "f", "const", "type"])],
                ["-x", r.choice(["ruby", "py", "ts,js", "r"]), J],
                ["-a", J],
                ["-a", "--show"],
                ["PATH", J],
                ["PATH", "--show"],
                ["PATH", "-l", "0"],
                ["--anchor", f"{near[3]}:{near[4]}", J, "-e"],
                ["--anchor", f"{path}:{line + 1}", J],
                ["--anchor", f"{near[3]}:{near[4]}", "--show"],
                ["--no-wait"],
                ["--no-wait", J],
                ["--wait", "2s", J],
                ["-v", J],
                ["KIND"],
                ["KIND", J],
                ["LIST"],
                ["LIST", J],
                ["BATCH"],
                ["BATCH", "-l", "2", "-e"],
                ["BATCH", "-l", "0"],
            ]
        )
        if flags[:1] == ["BATCH"]:
            lines = [q, "", "def " + word(), "class " + word(), *(word() for _ in range(6))]
            yield [*flags[1:]], "\n".join(lines) + "\n"
        elif flags[:1] == ["LIST"]:
            yield ["--show", ",".join([q, word(), word()]), *flags[1:]], None
        elif flags[:1] == ["KIND"]:
            yield [r.choice(["class", "def", "fn", "module", "const", "interface"]), q, *flags[1:]], None
        elif flags[:1] == ["PATH"]:
            yield [q, r.choice([top, os.path.dirname(path) or top]), *flags[1:]], None
        else:
            yield [q, *flags], None


def settled(corpus, index_of, seed, count):
    """One lane: `count` asks of a corpus as it stands. The last tenth run
    with the warm child, which must find nothing to do."""

    def lane(w):
        shutil.copy(index_of(w.bin, corpus)[0], w.db)
        w.dir, w.dump = corpus, None
        for i, (args, stdin) in enumerate(questions(index_of(None, corpus)[1], seed, count, corpus)):
            env = {"RQ_WARM_DETACH": "0" if i < count * 0.9 else "wait"}
            w.ask(*args, stdin=stdin, env=env)
        w.ask("--status", J)
        w.look("the index and usage after every ask")

    return lane


def edited(corpus, index_of, seed, count):
    """One lane: a copy of a corpus, a definition at a time moved, renamed,
    deleted or hidden, and asked for."""

    def lane(w):
        subprocess.run(["cp", "-cRp", corpus, w.dir], check=True)
        w.dump = "git"
        w.restamp(git_only=True)
        w.ask("--index")
        rows = index_of(None, corpus)[1]
        r = random.Random(seed)
        for n in range(count):
            name, kind, parent, path, line = r.choice(rows)
            if not os.path.isfile(w.path(path)):
                continue
            when = r.choice(["old", "new", "keep"])
            op = r.choice(["shift", "rename", "delete", "cut", "commit", "discard", "ignore"])
            w.note(f"{op} {path} {when}")
            text = w.read(path)
            put = lambda s: w.write(path, s.encode("utf8", "surrogateescape"), when)
            if op == "shift":
                w.shift(path, when)
            elif op == "rename":
                put(text.replace(name, name + "_moved"))
            elif op == "delete":
                w.rm(path)
            elif op == "cut":
                put("".join(text.splitlines(True)[line:]))
            elif op == "commit":
                w.shift(path, when)
                w.git("commit", "-qam", "x")
            elif op == "discard":
                w.git("checkout", "-q", "-f")
            elif op == "ignore":
                w.write(".ignore", f"/{path}\n")
            for args in r.sample(
                [[name, J], ["--show", name], [name, "-l", "0", J], [name + "_moved", J], ["--show", f"{name},{name}_moved"]], 3
            ):
                env = {"RQ_WARM_DETACH": r.choice(["0", "0", "wait"])}
                w.ask(*args, env=env)
                w.ask(*args, env=env)
        w.look("the index and usage after every ask")

    return lane
