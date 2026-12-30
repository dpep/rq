"""Part B: small generated repos put into every state the freshness code has to
notice. A scenario builds its tree, then yields each time the disk has moved;
at each yield an ask profile runs, every ask twice."""

import os, random, shutil, signal, threading, time

from world import World

FILES = {
    "app/account.rb": '''class Account
  attr_reader :balance

  def initialize(owner)
    @owner = owner
  end

  def settle
    :account_settle
  end

  def settle_up
    :account_settle_up
  end

  def doomed
    :account_doomed
  end
end
''',
    "app/ledger.rb": '''module Books
  class Ledger
    LIMIT = 10

    def settle
      :ledger_settle
    end

    def reconcile_quarter(year)
      settle
    end

    class Entry
      def post
        :entry_post
      end
    end
  end
end
''',
    "app/widget.rb": '''class Widget
  def initialize(size)
    @size = size
  end

  def spin
    :widget_spin
  end
end
''',
    "app/widget_more.rb": '''class Widget
  def spin_twice
    :widget_spin_twice
  end
end
''',
    "lib/settlement_job.rb": '''class SettlementJob
  def perform
    :job_perform
  end

  def self.settle(now)
    :job_settle
  end
end
''',
    "lib/ledger.rb": '''class Ledger
  def close_books
    :top_ledger_close
  end
end
''',
    "db/migrate/001_settle.rb": '''class Settle
  def change
    :migration_change
  end
end
''',
    "test/account_test.rb": '''class AccountTest
  def settle
    :test_settle
  end
end
''',
    "py/settler.py": '''class Settler:
    def settle(self, amount):
        return "py_settle"

    def spin(self):
        return "py_spin"


def fetch_total(rows):
    return sum(rows)
''',
    "src/pay.rs": '''pub struct Pay {
    pub total: u32,
}

impl Pay {
    pub fn settle(&self) -> u32 {
        self.total
    }
}

pub enum Speed { Fast, Slow }
''',
    "web/pay.ts": '''import { fetchTotal } from "./total";

export function settle(amount: number) {
  return fetchTotal(amount);
}

export interface Payment { id: string }
''',
    "web/total.ts": '''export function fetchTotal(n: number) {
  return n;
}
''',
    "go/pay.go": '''package pay

type Payer struct{}

func (p Payer) Settle() int {
	return 1
}
''',
    "README.md": "settle\n",
}
FRESH = "class Fresh\n  def freshly_added\n    :fresh_body\n  end\n\n  def settle\n    :fresh_settle\n  end\nend\n"
SETTLERS = [f for f, text in FILES.items() if "settle" in text.lower() and not f.endswith(".md")]


def lay(w, files=FILES):
    for i, (rel, text) in enumerate(files.items()):
        w.write(rel, text, "new" if i % 3 == 0 else "old")


MADE = {}


def repo(w, index=True, files=FILES):
    """A committed repo of `files`: built once, then copied, dates and all."""
    made = f"{os.path.dirname(os.path.dirname(w.home))}/made-{len(files)}-{os.getpid()}"
    if made not in MADE:
        first = World("", made)
        lay(first, files)
        first.git_init()
        first.commit()
        MADE[made] = first.tick, first.git_tick
    shutil.copytree(f"{made}/repo", w.dir, symlinks=True)
    w.tick, w.git_tick = MADE[made]
    if index:
        w.ask("--index")


# -- ask profiles -------------------------------------------------------------

J = "-J"
# every name an edit below adds, renames or deletes, a stable one, and a miss
NAMES = "settle\ndoomed\nfreshly_added\nrenamed_settle\nAccount\nBooks::Ledger#settle\nno_such_thing\n"
PROFILES = {
    "list": [("settle", J), ("settle",)],
    "show": [("--show", "settle"), ("--show", "settle", "-l", "1")],
    "show-all": [("--show", "settle", "-l", "0", J), ("--show", "settle", "-l", "3")],
    "show-qualified": [("--show", "Account#settle"), ("--show", "Account", J)],
    "show-each": [("--show", "doomed,settle_up,freshly_added,Widget", J), ("--show", "renamed_settle,settle", "-l", "2")],
    "one": [("settle", "-l", "1", "--json"), ("spin",)],
    "every": [("settle", "-l", "0", J), ("*settle*", "-l", "0")],
    "missing": [("freshly_added", J), ("doomed",), ("renamed_settle", "--json"), ("no_such_thing",)],
    "missing-now": [("freshly_added", "--no-wait"), ("doomed", J, "--no-wait"), ("Account#freshly_added", J)],
    "batch": [("-J", "<", NAMES)],
    "batch-now": [("--no-wait", "-l", "2", "<", "doomed\nfn settle\n" + NAMES)],
    "explain": [("settle", "--explain", J), ("stl", "-e")],
    "filtered": [("settle", "app", J), ("settle", "-k", "class", "--json"), ("fn", "settle", "-x", "py", J)],
    "anchor": [("settle", "--anchor", "web/pay.ts:4", J), ("settle", "--anchor", "app/account.rb:9", "--show")],
    "everywhere": [("-a", "settle", J), ("-a", "--show", "settle_up"), ("-a", "freshly_added", J)],
    "fuzzy": [("rcnclqtr", J), ("setle", J), ("Widget.new", "--show")],
    "trace": [("settle", "-v", J), ("--show", "settle", "-v"), ("freshly_added", "-v"), ("settle", "--profile", J)],
    "open": [("doomed", "--open"), ("settle", "--open", "-l", "1")],
    "outline": [("--symbols", "app/account.rb", J), ("settle", J)],
}
CORE = ["list", "show", "show-all", "missing"]  # asked of every state, with and without the warm child


def ask(w, args):
    if "<" in args:
        at = args.index("<")
        w.ask(*args[:at], stdin=args[at + 1])
    elif "--open" in args:
        w.ask(*args, env={"RQ_OPEN": "echo opened {file} {line}"})
    else:
        w.ask(*args)


def play(w, scenario, profile):
    """Run `scenario`, and at each state it stops in, ask `profile` twice over
    and then the questions that show what the index was left believing."""
    for state in scenario(w):
        w.note(state or "")
        for args in PROFILES[profile] * 2:
            ask(w, args)
        w.ask("freshly_added", J, "--no-wait", env={"RQ_WARM_DETACH": "0"}, note="[after] ")
    w.unlock()
    w.ask("settle", "-l", "0", J, "--no-wait", env={"RQ_WARM_DETACH": "0"}, note="[after] ")
    w.ask("--status", J)


# -- scenarios ----------------------------------------------------------------

SCENARIOS = {}
# these ask their own questions on the way, so one profile after is enough
SCRIPTED = {"at_a_terminal", "beside_repos", "capped_passes", "cold_now", "emptied_now", "from_elsewhere", "held_open_batch",
            "indexing_elsewhere", "linked_worktree", "never_indexed", "several_checkouts", "other_part_read", "partly_indexed", "pushed"}


def scenario(f):
    SCENARIOS[f.__name__] = f
    return f


@scenario
def clean(w):
    repo(w)
    yield "indexed, nothing moved"


@scenario
def moved_lines(w):
    repo(w)
    w.shift("app/account.rb")
    yield "one file's definitions moved down"
    for f in SETTLERS:
        w.shift(f, "new", 1)
    yield "every file's did"


@scenario
def renamed_def(w):
    repo(w)
    w.edit("app/account.rb", "def settle\n", "def renamed_settle\n")
    yield "Account#settle renamed"
    w.edit("app/ledger.rb", "def settle\n", "def renamed_settle\n", "new")
    w.edit("app/account.rb", "def renamed_settle\n", "def settle\n")
    yield "Ledger#settle renamed, Account's back"


@scenario
def deleted_def(w):
    repo(w)
    w.edit("app/account.rb", "  def settle\n    :account_settle\n  end\n", "")
    w.edit("app/account.rb", "  def doomed\n    :account_doomed\n  end\n", "")
    yield "Account#settle and #doomed deleted"


@scenario
def added_def(w):
    repo(w)
    w.edit("app/account.rb", "  def settle\n", "  def freshly_added\n    :fresh_body\n  end\n\n  def settle\n")
    yield "a method added above settle"


@scenario
def added_def_elsewhere(w):
    repo(w)
    w.write("app/widget.rb", FILES["app/widget.rb"] + FRESH, "new")
    yield "a class added to a file no answer names"


@scenario
def body_only(w):
    repo(w)
    w.edit("app/account.rb", ":account_settle\n", ":account_settle_v2\n")
    yield "a body changed, no line moved"


@scenario
def kept_mtime(w):
    repo(w)
    w.shift("app/account.rb", "keep")
    yield "lines moved, mtime kept"
    w.edit("app/account.rb", "def settle\n", "def settle(now)\n", "keep")
    yield "a signature changed, mtime kept"
    w.edit("app/ledger.rb", "def settle\n", "def renamed_settle\n", "keep")
    yield "renamed, mtime kept"


@scenario
def kept_mtime_and_size(w):
    repo(w)
    w.edit("app/account.rb", "def settle\n    :account_settle\n", "def seXtle\n    :account_settle\n", "keep")
    yield "renamed to the same length, mtime kept"
    w.edit("app/ledger.rb", ":ledger_settle", ":LEDGER_SETTLE", "keep")
    yield "a body changed to the same length, mtime kept"


@scenario
def kept_mtime_everywhere(w):
    repo(w)
    for f in SETTLERS:
        w.shift(f, "keep")
    yield "every file's lines moved, every mtime kept"


@scenario
def touched(w):
    repo(w)
    for f in SETTLERS:
        w.stamp(w.path(f), "new")
    yield "mtimes moved, content the same"
    w.edit("app/account.rb", ":account_settle\n", ":edited_after_touch\n", "keep")
    yield "then an edit under the new mtime"


@scenario
def deleted_file(w):
    repo(w)
    w.rm("app/account.rb")
    yield "a file deleted without git rm"
    w.write("app/account.rb", FILES["app/account.rb"])
    yield "and written back"


@scenario
def deleted_files(w):
    repo(w)
    for f in SETTLERS:
        w.rm(f)
    yield "every file that settles deleted"


@scenario
def deleted_but_one(w):
    repo(w)
    for f in SETTLERS:
        if f != "py/settler.py":
            w.rm(f)
    w.shift("py/settler.py")
    yield "all but one deleted, that one moved"


@scenario
def git_rm(w):
    repo(w)
    w.git("rm", "-q", "app/account.rb")
    yield "a file removed with git rm"


@scenario
def renamed_file(w):
    repo(w)
    w.mv("app/account.rb", "app/bank_account.rb")
    yield "a file renamed behind git's back"
    w.git("add", "-A")
    yield "and the rename staged"


@scenario
def recased_file(w):
    repo(w)
    w.mv("app/account.rb", "app/tmp.rb")
    w.mv("app/tmp.rb", "app/Account.rb")
    yield "a file's name changed only in case"


@scenario
def moved_dir(w):
    repo(w)
    w.mv("app", "engine/app")
    yield "a directory moved"


def branched(w):
    repo(w, index=False)
    w.git("checkout", "-q", "-b", "feature")
    w.write("app/fresh.rb", FRESH)
    w.edit("app/account.rb", "def settle\n", "def renamed_settle\n")
    w.git("rm", "-q", "lib/settlement_job.rb")
    w.commit()
    w.git("checkout", "-q", "main")
    w.ask("--index")


@scenario
def branch_switch(w):
    branched(w)
    w.git("checkout", "-q", "feature")
    yield "on a branch that added, renamed and deleted"
    w.git("checkout", "-q", "main")
    yield "and back"


@scenario
def branch_edits(w):
    branched(w)
    w.git("checkout", "-q", "feature")
    w.ask("--index")
    w.shift("app/fresh.rb")
    w.edit("lib/ledger.rb", "def close_books", "def settle\n    :unstaged\n  end\n\n  def close_books")
    yield "edits on a feature branch, its changed files cached"
    w.sql(  # as if written long ago: aged out of its window, so refreshed alongside
        "UPDATE meta SET value = substr(value, 1, instr(value, char(10))) || '5:0' ||"
        " ifnull(substr(value, instr(value, char(10)) + 1 + instr("
        "substr(value, instr(value, char(10)) + 1) || char(10), char(10)) - 1), '')"
        " WHERE key LIKE 'branch_files:%'"
    )
    yield "that cache aged out"


@scenario
def new_commit(w):
    repo(w)
    w.write("app/fresh.rb", FRESH)
    w.shift("app/account.rb")
    w.commit()
    yield "a commit that added a file and moved lines"
    w.git("commit", "-q", "--allow-empty", "-m", "empty")
    yield "an empty one"


@scenario
def reset_and_stash(w):
    repo(w)
    w.edit("app/account.rb", "def settle\n", "def renamed_settle\n")
    w.ask("renamed_settle", J)
    w.git("stash", "-q")
    yield "an edit asked about, then stashed"
    w.git("stash", "pop", "-q")
    yield "and popped"
    w.git("checkout", "-q", "--", "app/account.rb")
    yield "then discarded"


@scenario
def untracked(w):
    repo(w)
    w.write("app/fresh.rb", FRESH)
    yield "a new file git doesn't track"
    w.git("add", "app/fresh.rb")
    yield "then staged"


@scenario
def ignored_since(w):
    repo(w)
    w.write(".gitignore", "app/\n")
    yield "an indexed directory ignored, unedited"
    w.shift("app/account.rb")
    w.edit("app/ledger.rb", "def settle\n", "def renamed_settle\n")
    yield "then edited"


@scenario
def ignored_committed(w):
    repo(w)
    w.write(".gitignore", "app/\n")
    w.git("rm", "-rq", "--cached", "app")
    w.commit()
    yield "indexed files untracked and ignored, committed"


@scenario
def ignored_and_kept_mtime(w):
    repo(w)
    w.write(".ignore", "*.rb\n")
    w.shift("app/account.rb", "keep")
    w.shift("app/ledger.rb")
    yield "ignored by .ignore, one edit keeping its mtime"


@scenario
def swapped_symlink(w):
    repo(w)
    w.write("elsewhere.txt", "class Account\n  def settle\n    :linked\n  end\nend\n")
    w.rm("app/account.rb")
    os.symlink("../elsewhere.txt", w.path("app/account.rb"))
    yield "a file swapped for a symlink"
    w.rm("app/ledger.rb")
    os.symlink("nowhere", w.path("app/ledger.rb"))
    yield "another for a dangling one"


@scenario
def swapped_symlink_in_tree(w):
    repo(w)
    w.rm("app/account.rb")
    os.symlink("ledger.rb", w.path("app/account.rb"))
    yield "a file swapped for a symlink to a source file"


@scenario
def swapped_dir(w):
    repo(w)
    w.rm("app/account.rb")
    w.write("app/account.rb/inner.rb", FRESH)
    yield "a file swapped for a directory"


@scenario
def swapped_dir_for_file(w):
    repo(w)
    w.rm("app")
    w.write("app", "class Account; end\n")
    yield "a directory swapped for a file"


@scenario
def swapped_fifo(w):
    repo(w)
    w.rm("app/account.rb")
    os.mkfifo(w.path("app/account.rb"))
    w.stamp(w.path("app/account.rb"))
    yield "a file swapped for a FIFO"


@scenario
def unreadable_file(w):
    repo(w)
    w.chmod("app/account.rb", 0)
    yield "a file made unreadable"
    w.chmod("app/account.rb", 0o644)
    w.shift("app/account.rb")
    w.chmod("app/account.rb", 0)
    yield "edited, and unreadable"
    w.chmod("app/account.rb", 0o644)
    yield "readable again"


@scenario
def unreadable_dir(w):
    repo(w)
    w.shift("app/ledger.rb")
    w.chmod("app", 0)
    yield "a directory that can't be entered"
    w.chmod("app", 0o755)
    yield "and can again"


@scenario
def emptied(w):
    repo(w)
    w.write("app/account.rb", "")
    yield "a file emptied, long ago by its mtime"


@scenario
def emptied_ahead(w):
    repo(w)
    w.write("app/account.rb", "", "new")
    yield "a file emptied, dated ahead"


@scenario
def emptied_now(w):
    """Within the tenth of a second an editor may be mid-write: held there, by
    dating it now over and over. A machine too busy to keep it there, or rq
    itself past its own window, says nothing: the case is played again."""
    repo(w)
    path = w.path("app/account.rb")
    for args in [("settle", J), ("--show", "settle"), ("doomed", J)]:
        w.write("app/account.rb", "", "now")
        done = threading.Event()

        def hold():
            last = time.time()
            while not done.wait(0.004):
                os.utime(path)
                w.starved |= time.time() - last > 0.05
                last = time.time()

        thread = threading.Thread(target=hold)
        thread.start()
        started = time.time()
        try:
            w.ask(*args)
        finally:
            w.starved |= time.time() - started > 0.09
            done.set()
            thread.join()
        w.write("app/account.rb", FILES["app/account.rb"].replace(":account_settle\n", ":rewritten\n"))
        w.ask(*args)
        if w.starved:
            return
    yield "a file emptied and rewritten, asked about in between"


@scenario
def not_text(w):
    repo(w)
    w.write("app/account.rb", b"class Account\n  def settle\n    '\xff\xfe'\n  end\nend\n")
    w.write("app/ledger.rb", b"\x00\x01\x02 def settle")
    yield "files no longer text"


@scenario
def generated_now(w):
    repo(w)
    w.write("app/account.rb", "# Code generated by x. DO NOT EDIT.\n" + FILES["app/account.rb"])
    yield "a file turned generated"


@scenario
def nothing_left(w):
    repo(w)
    for f in FILES:
        w.rm(f)
    yield "every tracked file deleted"


@scenario
def readonly_index(w):
    repo(w)
    w.shift("app/account.rb")
    w.rm("app/ledger.rb")
    for f in (w.db, w.db + "-wal", w.db + "-shm"):
        if os.path.exists(f):
            os.chmod(f, 0o444)
    os.chmod(w.home, 0o555)
    yield "edits, and an index that can't be written"
    os.chmod(w.home, 0o755)
    os.chmod(w.db, 0o644)
    yield "and can again"


@scenario
def never_indexed(w):
    """A search that waits builds what it needs; from nothing each time."""
    repo(w, index=False)
    for args in [("settle", J), ("Account", J), ("Widget.new",), ("--show", "settle_up"), ("rcnclqtr", J),
                 ("Account#settle", J), ("-a", "settle", J), ("no_such_thing", J), ("NoOwner#settle",), ("settle", "app", J)]:
        w.ask(*args, early=True)
        w.forget()
    w.ask(J, stdin=NAMES)
    yield "a repo never indexed, then a batch"


@scenario
def cold_now(w):
    repo(w, index=False)
    for args in [("settle", J), ("settle",), ("nope", J), ("--show", "Widget"), ("-a", "settle"), ("Account", J)]:
        w.ask(*args, "--no-wait", env={"RQ_WARM_DETACH": "0"})
        w.ask(*args, "--wait", "0", env={"RQ_WARM_DETACH": "0"})
    w.ask("settle", J, "--no-wait")
    w.settle()
    yield "first asked without waiting"


@scenario
def no_commits(w):
    lay(w)
    w.git_init()
    w.ask("--index")
    w.edit("app/account.rb", "def settle\n", "def renamed_settle\n")
    w.write("app/fresh.rb", FRESH)
    yield "a repo with no commits, edited"
    w.git("add", "-A")
    w.shift("app/ledger.rb")
    yield "staged, and edited again"
    w.commit()
    yield "and committed"


@scenario
def partly_indexed(w):
    """No waiting: a waiting search finishes the index, whose moment is timing."""
    repo(w, index=False)
    w.ask("--index", "lib")
    for args in [("Ledger", J), ("settle", J), ("settle",), ("Sett", J), ("Account",), ("--show", "Settle"),
                 ("--show", "SettlementJob"), ("LedgerX", J), ("settle", "-l", "1", "--open"), ("Ledger#settle",)]:
        w.ask(*args, "--no-wait", env={"RQ_WARM_DETACH": "0", "RQ_OPEN": "echo opened"})
    w.shift("lib/ledger.rb")
    w.ask("Ledger", J, "--no-wait", env={"RQ_WARM_DETACH": "0"})
    w.ask("clsbks", J, "--no-wait")
    w.settle()
    yield "a subtree indexed, then the rest"


@scenario
def capped_passes(w):
    repo(w, index=False)
    w.env["RQ_COLLECT_CAP"] = "2"
    for args in [("stl", J), ("settle", J), ("no_such_thing", J), ("Widget.new", J)]:
        w.ask(*args, "--no-wait")
    del w.env["RQ_COLLECT_CAP"]  # else a waiting search never finishes, and each pass's end is timing
    w.settle()
    yield "after passes that read two files at a time"


@scenario
def indexing_elsewhere(w):
    """Another live rq holds this checkout, part-read; it never finishes."""
    repo(w, index=False)
    w.ask("--index", "lib")
    w.env["RQ_INDEXER_STALL_MS"] = "300"
    root = os.path.realpath(w.dir)
    for phase in (None, "finishing"):
        w.mark_pass(root, phase)
        for args in [("settle", J), ("settle",), ("Ledger", J), ("--show", "Ledger"), ("nope", J), ("nope",)]:
            w.ask(*args, "--no-wait", env={"RQ_WARM_DETACH": "0"})
    w.settle()
    yield "another pass marked as under way"


@scenario
def at_a_terminal(w):
    """An rq elsewhere holds the lock and a pass on this part-read checkout, so
    a waiting search draws its progress until it gives up, is stopped, or the
    other lets go."""
    repo(w, index=False)
    w.ask("--index", "lib")
    w.env |= {"RQ_WARM_DETACH": "0", "RQ_WRITER_WAIT_MS": "50"}
    root = os.path.realpath(w.dir)
    w.mark_pass(root)
    w.lock()
    for args in [("settle",), ("Ledger",), ("nope",)]:
        w.at_terminal(*args, "--wait", "1s")
    for args in [("settle",), ("nope",), ("nope", J)]:
        w.at_terminal(*args, *(["--wait", "1s"] if J in args else []), cue="indexing",
                      then=lambda p: p.send_signal(signal.SIGINT))
    w.ask("settle", J, "--wait", "300ms")
    # let go of while a search waits: it answers from the finished index
    free = threading.Timer(0.7, w.unlock)
    free.start()
    w.ask("doomed", early=True)
    free.join()
    w.forget()  # how far the stopped passes got is timing
    w.ask("--index")
    yield "the other rq gone, and all indexed"


@scenario
def pushed(w):
    repo(w, index=False)
    w.git("remote", "add", "origin", "git@github.com:example/fake.git")
    w.git("update-ref", "refs/remotes/origin/main", "HEAD")
    w.ask("--index")
    asks = [("Account",), ("settle",), ("doomed",), ("nope",), ("freshly_added",)]
    for args in asks:
        w.ask(*args, "--web", env={"BROWSER": "echo"})
    w.shift("app/account.rb")
    w.edit("app/ledger.rb", "def settle\n", "def freshly_added\n")
    for args in asks:
        w.ask(*args, "--web", env={"BROWSER": "echo"})
    yield "a repo with a remote, opened on the web and edited"


@scenario
def not_git(w):
    lay(w)
    w.ask("--index")
    yield "a plain directory, indexed"
    w.shift("app/account.rb")
    w.write("app/fresh.rb", FRESH)
    w.rm("app/ledger.rb")
    yield "edited, added to, deleted from"


@scenario
def not_git_never_indexed(w):
    lay(w)
    yield "a plain directory, never indexed"
    for args in [("settle",), ("settle", J), ("nope", J), ("nope",)]:
        w.ask(*args, env={"RQ_FALLBACK_BUDGET_MS": "0"})
    w.shift("app/account.rb")
    yield "edited"


def second_repo(w, name="other"):
    at = f"{w.home}/{name}"
    w.write(f"{at}/lib/other.rb", "class Other\n  def settle\n    :other_settle\n  end\n\n  def settle_up\n    :other_up\n  end\nend\n")
    w.write(f"{at}/lib/other.ts", "export function settle() {}\n\nexport function settleUpp() {}\n")
    w.git_init(at=at)
    w.commit(at=at)
    return at


@scenario
def several_checkouts(w):
    repo(w)
    at = second_repo(w)
    w.ask("--index", cwd_abs=at)
    changes = [
        ("two checkouts in one index", lambda: None),
        ("both edited", lambda: (w.shift(f"{at}/lib/other.rb"), w.shift("app/account.rb"))),
        ("one's file deleted", lambda: w.rm(f"{at}/lib/other.rb")),
        ("one checkout deleted from disk", lambda: w.rm(at)),
    ]
    for what, change in changes:
        change()
        for args in [("settle_up", J), ("--show", "settle"), ("settleUpp", J)]:
            w.ask("-a", *args)
        yield what


@scenario
def other_part_read(w):
    repo(w)
    at = second_repo(w)
    w.write(f"{at}/z/zed.rb", "class Zed\n  def doomed\n  end\nend\n")
    w.commit(at=at)
    w.ask("--index", "z", cwd_abs=at)
    w.env["RQ_INDEXER_STALL_MS"] = "300"
    for args in [("settleUpp",), ("doomed",), ("no_such_thing",), ("--show", "doomed")]:
        w.ask("-a", *args, J, "--no-wait")
        w.ask("-a", *args)
    yield "another checkout part-read, nobody at it"
    w.mark_pass(os.path.realpath(at))
    yield "a pass under way there"


@scenario
def beside_repos(w):
    """Asked from an untracked directory: the index for the repos, a live scan
    for what lies here, and one ranking over both."""
    at = second_repo(w, "mix")
    w.ask("--index", cwd_abs=at)
    w.write("c.ts", "export function settleUppp() {}\n")
    w.write("d.ts", 'import x from "y";\nsettleUp();\n')
    w.write("e.rb", "class Loose\n  def settle_upon\n  end\nend\n")
    asks = [
        ("stlUp", "--anchor", "d.ts:2", J, "-e"),
        ("stlUp", J),
        ("settle", J),
        ("settle_up", "--show"),
        ("settle_up", "--show", "--anchor", "d.ts:2"),
        ("sttlup", "--anchor", "d.ts:2", "--show", "-l", "3"),
    ]
    # with Ruby lying here, then without: only then can an edit to the repo's
    # Ruby leave nothing the anchor's language can't reach
    for loose_ruby in (True, False):
        for args in asks:
            w.ask(*args)
        for n, args in enumerate(asks):
            w.shift(f"{at}/lib/other.{'ts' if n % 2 else 'rb'}")
            w.ask(*args)
            w.write(f"{at}/lib/other.rb", "class Other\nend\n")
            w.ask(*args)
            w.write(f"{at}/lib/other.rb", "class Other\n  def settle_up\n    :again\n  end\nend\n")
            w.write(f"{at}/lib/other.ts", f"// {n}\n")
            w.ask(*args)
            w.ask(*args)
            w.write(f"{at}/lib/other.ts", "export function settle() {}\n\nexport function settleUpp() {}\n")
            # nothing in the answer names a file again once its names are gone
            w.ask("--index", cwd_abs=at)
            w.ask(*args)
        if loose_ruby:
            w.rm("e.rb")
    yield "a loose directory beside an indexed repo"


@scenario
def linked_worktree(w):
    branched(w)
    tree = f"{w.home}/tree"
    w.git("worktree", "add", "-q", tree, "feature")
    w.ask("no_such_thing", cwd_abs=tree, early=True)
    for args in [("settle", J), ("freshly_added", J), ("renamed_settle", "--show"), ("-a", "settle", J)]:
        w.ask(*args, cwd_abs=tree)
        w.ask(*args)
    w.shift(f"{tree}/app/fresh.rb")
    w.edit(f"{tree}/app/ledger.rb", "def settle\n", "def freshly_added\n")
    for args in [("settle", J), ("freshly_added", J), ("--show", "settle", "-l", "0"), ("doomed", "app")]:
        w.ask(*args, cwd_abs=tree)
        w.ask(*args, cwd_abs=tree)
    yield "a linked worktree on the branch, edited"
    w.git("commit", "-qam", "x", at=tree)
    w.ask("settle", J, cwd_abs=tree)
    w.rm(tree)
    yield "and deleted"


@scenario
def from_elsewhere(w):
    repo(w)
    w.shift("app/account.rb")
    w.ask("settle", J, cwd="app")
    w.ask("settle", "../lib", J, cwd="app")
    w.ask("--show", "settle", "--anchor", "account.rb:2", cwd="app")
    w.edit("app/ledger.rb", "def settle\n", "def renamed_settle\n")
    w.ask("settle", w.dir, J, cwd_abs=w.home)
    w.ask("renamed_settle", w.dir, cwd_abs=w.home)
    w.ask("doomed", J, cwd_abs=w.home)
    w.ask("settle", w.path("nowhere"), J)
    yield "asked from below, above and beside"


@scenario
def dropped(w):
    repo(w)
    w.ask("--drop")
    w.settle()
    yield "a checkout forgotten"


@scenario
def broken_index(w):
    repo(w)
    with open(w.db, "r+b") as f:
        f.write(b"not a database at all" * 50)
    for f in (w.db + "-wal", w.db + "-shm"):
        if os.path.exists(f):
            os.unlink(f)
    # set aside under a name holding the second it happened
    w.dump = None
    code, _, _ = w.run(["no_such_thing", J])  # a miss: it waits for the whole index
    w.observe("rq over a corrupt database", {"exit": code})
    w.dump = "each"
    w.settle()
    yield "an index file overwritten with junk"


@scenario
def held_open_batch(w):
    repo(w)
    w.session(
        [J, "-l", "1"],
        [
            "settle",
            "freshly_added",
            lambda: w.shift("app/account.rb"),
            "settle",
            lambda: w.edit("app/ledger.rb", "def settle\n", "def freshly_added\n"),
            "freshly_added",
            "doomed",
            lambda: w.rm("app/account.rb"),
            "doomed",
            "settle",
            lambda: w.edit("lib/ledger.rb", "def close_books\n", "def close_book_s(a)\n", "keep"),
            "close_books",
            "close_books",
        ],
    )
    w.write("app/account.rb", FILES["app/account.rb"])
    w.session(
        [J, "--no-wait", "-l", "1"],
        ["settle", lambda: w.edit("app/account.rb", "def doomed", "def redoomed"), "redoomed", "redoomed", "settle"],
    )
    yield "after batches held open across edits"


@scenario
def many(w):
    """Hundreds of matches, so what `--show` checks ahead runs out in rounds."""
    files = {f"m/c{i:03}.rb": f"class C{i:03}\n  def settle\n    :body{i}\n  end\nend\n" for i in range(240)}
    repo(w, files=files | FILES)
    for i in range(0, 200):
        w.rm(f"m/c{i:03}.rb")
    yield "200 of 240 namesakes deleted"
    for i in range(200, 240):
        w.shift(f"m/c{i:03}.rb", "keep" if i % 3 else "old")
    yield "the rest moved, most keeping their mtime"


@scenario
def many_renamed(w):
    files = {f"m/c{i:03}.rb": f"class C{i:03}\n  def settle\n    :body{i}\n  end\nend\n" for i in range(120)}
    repo(w, files=files | FILES)
    for i in range(0, 110):
        w.edit(f"m/c{i:03}.rb", "def settle", "def renamed_settle", "keep" if i % 2 else "old")
    yield "110 of 120 namesakes renamed"


@scenario
def many_ignored(w):
    files = {f"m/c{i:03}.rb": f"class C{i:03}\n  def settle\n    :body{i}\n  end\nend\n" for i in range(30)}
    repo(w, files=files | FILES)
    for i in range(30):
        w.shift(f"m/c{i:03}.rb")
    w.write(".gitignore", "m/\n")
    yield "30 namesakes moved and ignored"


def write_locked(w):
    """Not in SCENARIOS: each write waits out the lock for seconds."""
    repo(w)
    w.shift("app/account.rb")
    w.rm("app/ledger.rb")
    w.edit("py/settler.py", "def settle", "def renamed_settle")
    w.env["RQ_WRITER_WAIT_MS"] = "50"
    w.lock()
    yield "edits, while another connection holds the write lock"
    w.unlock()
    yield "and lets go"


def write_locked_once(w):
    repo(w)
    w.shift("app/account.rb")
    w.rm("app/ledger.rb")
    w.lock()
    # -v: how many writes it waited out, each of them seconds, shows nowhere else
    for args in [("settle", J), ("--show", "settle", "-v")]:
        w.ask(*args, "--no-wait")
    w.unlock()
    w.ask("settle", J)


LOCKED_PROFILES = ["list", "show-all", "missing-now"]


# -- random walks -------------------------------------------------------------

def fuzz(w, seed, steps=10):
    """Any change after any other, a few asks after each, all from `seed`."""
    r = random.Random(seed)
    names = "settle settle_up doomed freshly_added renamed_settle Account Ledger Books::Ledger Widget spin fetch_total Pay Settle Fresh".split()
    git = r.random() < 0.85
    lay(w)
    if git:
        w.git_init()
        w.commit()
        w.git("checkout", "-q", "-b", "side")
        w.write("app/fresh.rb", FRESH)
        w.rm("lib/ledger.rb")
        w.commit()
        w.git("checkout", "-q", "main")
    if r.random() < 0.9:
        w.ask("--index")
    else:
        w.settle()
    count = [0]

    def files():
        out = []
        for top, dirs, names_ in os.walk(w.dir):
            dirs[:] = sorted(d for d in dirs if d != ".git")
            out += [os.path.relpath(f"{top}/{n}", w.dir) for n in names_ if n.endswith((".rb", ".py", ".rs", ".ts", ".go"))]
        return sorted(f for f in out if os.path.isfile(w.path(f)) and not os.path.islink(w.path(f)))

    def rename_def(f, when):
        text = w.read(f)
        a, b = r.sample(["settle", "doomed", "renamed_settle", "freshly_added", "spin"], 2)
        for kw in ("def ", "fn ", "function "):
            if kw + a in text:
                w.write(f, text.replace(kw + a, kw + b, 1), when)
                return

    def step():
        f = r.choice(files() or [None])
        when = r.choice(["old", "old", "new", "keep"])
        ops = ["shift", "rename", "rename", "touch", "delete", "add", "mv", "body", "empty"]
        if git:
            ops += ["commit", "switch", "stage", "discard", "ignore", "stash"]
        op = r.choice(ops)
        w.note(f"{op} {f} {when}")
        count[0] += 1
        if op == "add":
            w.write(f"app/new{count[0]}.rb", FRESH.replace("Fresh", f"Fresh{count[0]}"))
        elif op == "commit":
            w.commit()
        elif op == "switch":
            w.git("checkout", "-qf", r.choice(["side", "main"]))
        elif op == "stage":
            w.git("add", "-A")
        elif op == "stash":
            w.git("stash", "-q")
        elif op == "discard":
            w.git("reset", "-q", "--hard")
        elif op == "ignore":
            w.write(".gitignore", r.choice(["app/\n", "lib/\n", "", "*.py\n"]))
        elif f is None:
            return
        elif op == "shift":
            w.shift(f, when, r.randint(1, 4))
        elif op == "rename":
            rename_def(f, when)
        elif op == "touch":
            w.stamp(w.path(f), "new")
        elif op == "delete":
            w.rm(f)
        elif op == "mv":
            w.mv(f, f"moved/{count[0]}_{os.path.basename(f)}")
        elif op == "body":
            w.write(f, w.read(f).replace(":", ": ", 1), when)
        elif op == "empty":
            w.write(f, "", when)

    def question():
        n = r.choice(names)
        flags = r.choice([[J], [], ["--show"], ["--show", "-l", "0"], ["--show", J], ["-l", "1", J], ["-l", "0"], ["-e", J],
                          ["-a", J], ["--no-wait", J], ["-k", "method", J], ["app", J], ["-v"], ["--anchor", "web/pay.ts:3", J]])
        if flags == ["app", J] and not os.path.isdir(w.path("app")):
            flags = [J]
        if r.random() < 0.15:
            w.ask(J, stdin="\n".join(r.sample(names, 4)) + "\n")
        elif r.random() < 0.1:
            w.ask("--show", ",".join(r.sample(names, 3)), J)
        else:
            w.ask(n, *flags)

    for _ in range(steps):
        for _ in range(r.choice([1, 1, 2, 3])):
            step()
        for _ in range(r.randint(2, 3)):
            question()
    w.ask("*", "-l", "0", J)
    w.ask("settle", "-l", "0")
