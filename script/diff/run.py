#!/usr/bin/env python3
"""run.py BASE NEW [--quick] — do two builds of rq behave the same?

Runs both through the same asks over the same trees and disk changes, and
compares stdout, stderr, exit code, the usage rows and what the index is left
holding. The repos are the checkouts under ~/code/lib that corpora.py names, only
read. Exit 0: no difference. 1: a difference. 3: only cases BASE itself
answers differently run to run. 4: the harness itself broke.
"""

import argparse, collections, difflib, multiprocessing, os, shutil, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import corpora, scenarios
from world import MODES, Obs, World, hash_of

# outside any git repo, or rq would answer for the one around it
OUT = f"{os.path.realpath(tempfile.gettempdir())}/rq-diff"
WORK = f"{OUT}/work/{os.getpid()}"
CONFIRM = 4  # reruns of BASE and of NEW that settle what a difference is
CONFIRMED_CASES = 15


BUSY = "-- skipped: the machine is too busy for a case that has a tenth of a second"


class Case:
    def __init__(self, part, name, body, mode="wait"):
        self.part, self.name, self.body, self.mode = part, name, body, mode

    def play(self, binary, side, tries=12):
        home = f"{WORK}/{hash_of(self.part + self.name):08x}/{side}"
        w = World(binary, home, self.mode)
        try:
            self.body(w)
        except Exception as e:  # the script's own mistake, unless NEW alone hits it
            w.note(f"script failed: {type(e).__name__}: {w.norm(str(e))}")
        finally:
            w.close()
        if w.starved:
            return self.play(binary, side, tries - 1) if tries else [Obs(BUSY)]
        return w.seen


def differences(a, b):
    """(index, channel) of each place two runs of a case part ways."""
    out = []
    for i in range(max(len(a), len(b))):
        x, y = (s[i] if i < len(s) else None for s in (a, b))
        if x is None or y is None or x.label != y.label:
            out.append((i, "script"))
            break
        out += [(i, k) for k in x.parts if x.parts[k] != y.parts.get(k)]
    return out


def judge(case, base, new):
    a, b = both(case, base, new)
    found = differences(a, b)
    if BUSY in (a[-1].label, b[-1].label):
        return "skipped", a, b, found
    if a[-1].label.startswith("-- script failed"):
        return "broken", a, b, found
    if not found:
        return "same", a, b, found
    if all(k == "trace" for _, k in found):
        return "trace", a, b, found
    return "differs", a, b, found


WORK_ON = None


def call(n):
    return WORK_ON(n)


def one(n, case, base, new):
    t = time.time()
    kind, a, b, found = judge(case, base, new)
    counts = {case.part: sum(1 for o in a if o.parts), "index states": sum("index" in o.parts for o in a)}
    codes = collections.Counter(o.parts["exit"] for o in a if "exit" in o.parts)
    return n, kind, counts, codes, (a, b, found) if kind != "same" else None, time.time() - t


def both(case, base, new):
    # which goes first alternates by case, so neither always meets a warm cache
    if hash_of(case.name) % 2:
        b = case.play(new, "b")
        return case.play(base, "a"), b
    a = case.play(base, "a")
    return a, case.play(new, "b")


def settle(case, base, new, a, b):
    """Rerun a case that differs: NEW's fault, or one BASE doesn't repeat itself?"""
    bases = [a] + [case.play(base, "a") for _ in range(CONFIRM)]
    news = [b] + [case.play(new, "b") for _ in range(CONFIRM)]
    serious = lambda x, y: any(k != "trace" for _, k in differences(x, y))
    if any(serious(a, x) for x in bases):
        if any(not serious(x, y) for x in bases for y in news):
            return "FLAKY: BASE differs from itself, and NEW gives an answer BASE also gives"
        return "DIFFERS from every run of BASE, which isn't steady itself"
    away = sum(serious(a, x) for x in news)
    if away == len(news):
        return "DIFFERS every time"
    return f"DIFFERS in {away} of {len(news)} runs, BASE steady (a race in NEW, or a rare flake)"


def describe(case, a, b, found, verdict):
    i, channel = next(((i, k) for i, k in found if k != "trace"), found[0])
    out = [f"{verdict}: {case.part} {case.name}", f"  first at step {i}, in {channel}"]
    out.append(f"  channels: {dict(collections.Counter(k for _, k in found))}")
    for back in range(max(0, i - 6), i + 1):
        if back < len(a):
            mark = ">>" if back == i else "  "
            out.append(f"  {mark} {a[back].label[:220]}")
    if channel != "script":
        x, y = (str(s[i].parts.get(channel)).splitlines() for s in (a, b))
        lines = list(difflib.unified_diff(x, y, "BASE", "NEW", lineterm="", n=1))
        out += ["     " + line[:400] for line in lines[:14]]
        if len(lines) > 14:
            out.append(f"     … {len(lines) - 14} more lines")
    return "\n".join(out)


def cases(quick, exhaustive, seed, index_of, stores):
    lanes = dict(mastodon=1, express=1, trekr=1, rails=1) if quick else dict(
        discourse=1, rails=2, django=2, mastodon=1, express=1, trekr=1
    )
    for name, n in lanes.items():
        for i in range(n):
            body = corpora.settled(stores[name], index_of, f"{seed}-{name}-{i}", 50 if quick else 150 if name == "discourse" else 300)
            yield Case("A", f"settled/{name}/{i}", body)
    for name in ["express"] if quick else ["express", "trekr", "mastodon", "django"]:
        body = corpora.edited(stores[name], index_of, f"{seed}-{name}", 10 if quick else 30)
        yield Case("A", f"edited/{name}", body)

    # every scenario under every core profile, and a seeded share of the rest
    for name, scenario in scenarios.SCENARIOS.items():
        for profile in scenarios.PROFILES:
            pick = hash_of(f"{seed}/{name}/{profile}")
            modes = ["off", "wait"]
            if exhaustive:
                modes = list(MODES)
            elif name in scenarios.SCRIPTED:
                modes = [] if profile != "list" else modes[hash_of(name) % 2 :][:1] if quick else list(MODES)
            elif quick:
                modes = [modes[pick % 2]] if pick // 2 % 20 < (7 if profile in scenarios.CORE else 1) else []
            elif profile not in scenarios.CORE:
                modes = [list(MODES)[pick % 3]] if pick // 3 % 3 == 0 else []
            for mode in modes:
                body = lambda w, s=scenario, p=profile: scenarios.play(w, s, p)
                yield Case("B", f"{name}/{profile}/{mode}", body, mode)
    yield Case("B", "write_locked_once/off", scenarios.write_locked_once, "off")
    for profile in [] if quick else scenarios.LOCKED_PROFILES:
        body = lambda w, p=profile: scenarios.play(w, scenarios.write_locked, p)
        yield Case("B", f"write_locked/{profile}/off", body, "off")
    for i in range(8 if quick else 100):
        mode = list(MODES)[i % 3]
        body = lambda w, i=i: scenarios.fuzz(w, f"{seed}-{i}")
        yield Case("B", f"random/{seed}-{i}/{mode}", body, mode)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("base")
    ap.add_argument("new")
    ap.add_argument("--quick", action="store_true", help="a sample, under a minute")
    ap.add_argument("--exhaustive", action="store_true", help="every scenario by every ask profile by every mode")
    ap.add_argument("--only", default="", help="cases whose name contains this")
    ap.add_argument("--seed", default="1", help="draws other names, asks and random walks")
    ap.add_argument("--jobs", type=int, default=4)
    ap.add_argument("--no-confirm", action="store_true", help="don't rerun what differs")
    args = ap.parse_args()
    base, new = os.path.realpath(args.base), os.path.realpath(args.new)
    started = time.time()
    os.makedirs(WORK)

    # frozen, so a rebuild or an upgrade mid-run can't swap a binary under it
    for side, binary in (("base", base), ("new", new)):
        shutil.copy(binary, f"{WORK}/{side}")
    base, new = f"{WORK}/base", f"{WORK}/new"
    pool = ThreadPoolExecutor(args.jobs)
    names = ["express", "mastodon", "rails", "trekr"] if args.quick else list(corpora.REPOS)
    stores = dict(zip(names, pool.map(lambda n: corpora.prepare(n, f"{OUT}/corpora", base), names)))

    built = {}

    def index_of(binary, corpus):
        """(database, definitions, what indexing said) of a corpus as `binary`
        indexes it; the names both builds are asked for are BASE's."""
        return built[binary or base, corpus]

    def index(key):
        binary, corpus = key
        w = World(binary, f"{WORK}/index-{os.path.basename(corpus)}/{'a' if binary == base else 'b'}", dump=None)
        w.dir = corpus
        w.ask("--index", "--json")
        w.look("a corpus indexed whole")
        w.sql("PRAGMA wal_checkpoint(TRUNCATE)")
        return key, (w.db, corpora.definitions(w.db), w.seen)

    chosen = [c for c in cases(args.quick, args.exhaustive, args.seed, index_of, stores) if args.only in f"{c.part} {c.name}"]
    # the long lanes first, so none is left running alone at the end
    chosen.sort(key=lambda c: (c.part, "settled" not in c.name, "locked" not in c.name and "terminal" not in c.name))
    if any(c.part == "A" for c in chosen):
        built.update(pool.map(index, [(b, c) for c in stores.values() for b in (base, new)]))
    pool.shutdown()

    # forked, so each worker holds the cases (closures, which don't pickle)
    # and Python's own share of the work isn't one core's
    global WORK_ON
    WORK_ON = lambda n: one(n, chosen[n], base, new)
    fork = multiprocessing.get_context("fork").Pool(args.jobs)
    compared, tally, exits, bad, slow = *(collections.Counter() for _ in range(3)), [], []
    for n, kind, counts, codes, runs, took in fork.imap_unordered(call, range(len(chosen))):
        case = chosen[n]
        compared.update(counts)
        exits.update(codes)
        tally[kind] += 1
        slow.append((took, case.name))
        if kind != "same":
            bad.append((case, kind, *runs))
    for corpus in stores.values() if built else ():
        a, b = built[base, corpus][2], built[new, corpus][2]
        if found := differences(a, b):
            bad.append((Case("A", f"index/{os.path.basename(corpus)}", None), "differs", a, b, found))
    bad.sort(key=lambda x: (x[0].part, x[0].name))

    traced = [x for x in bad if x[1] == "trace"]
    real = [x for x in bad if x[1] == "differs"]
    confirm = [x for x in real if x[0].body and not args.no_confirm][:CONFIRMED_CASES]
    WORK_ON = lambda n: settle(confirm[n][0], base, new, *confirm[n][2:4])
    with multiprocessing.get_context("fork").Pool(args.jobs) as fork:
        settled = fork.map(call, range(len(confirm)), chunksize=1)
    verdicts = {x[0].name: v for x, v in zip(confirm, settled)}
    report, flaky = [], 0
    for case, _, a, b, found in real:
        verdict = verdicts.get(case.name, "DIFFERS (not rerun)")
        flaky += verdict.startswith("FLAKY")
        report.append(describe(case, a, b, found, verdict))
    for case, _, a, b, found in traced:
        report.append(describe(case, a, b, found, "trace only (-v), advisory"))
    full = f"{OUT}/last-report.txt"
    with open(full, "w") as f:
        f.write("\n\n".join(report) + "\n")
    print("\n\n".join(report[:12]))
    if len(report) > 12:
        print(f"\n… {len(report) - 12} more in {full}; every case that differs:")
        print("  " + "\n  ".join(f"{c.part} {c.name}" for c, *_ in real))
    print(
        f"\n{len(chosen)} cases: {compared['A']} asks of real repos, {compared['B']} over disk states"
        f" ({compared['index states']} index states compared) in {time.time() - started:.0f} s"
    )
    print("BASE's exits: " + ", ".join(f"{n} of {code}" for code, n in exits.most_common()))
    print(f"{len(real) - flaky} differ, {flaky} flaky, {len(traced)} differ only in -v traces")
    if tally["skipped"]:
        print(f"{tally['skipped']} skipped, the machine too busy: " + ", ".join(c.name for c, k, *_ in bad if k == "skipped"))
    if os.environ.get("SLOW"):
        print("\n".join(f"{t:6.1f} s  {n}" for t, n in sorted(slow, reverse=True)[:20]))
    if tally["broken"]:
        print(f"{tally['broken']} cases never ran whole: the harness's fault, and nothing compared them")
    sys.exit(1 if len(real) > flaky else 4 if tally["broken"] else 3 if flaky else 0)


if __name__ == "__main__":
    try:
        main()
    finally:
        shutil.rmtree(WORK, ignore_errors=True)
