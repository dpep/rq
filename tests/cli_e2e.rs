//! End-to-end: drive the real `rq` binary through index → search.
//!
//! Hermetic and reproducible — no shell `cd`, no git required. Each run uses an
//! isolated `RQ_DB`, a fresh temp repo, and sets the subprocess working
//! directory, so the shell's cwd is irrelevant.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::{Scratch, git_cmd, rq, rq_at_terminal, rq_both, rq_cmd};

/// A fresh repo dir for this test, removed on drop, and a db path beside it.
fn scratch(label: &str) -> (Scratch, PathBuf) {
    let dir = Scratch::new(&format!("e2e-{label}"));
    let db = dir.db();
    (dir, db)
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

/// Whether a search finds work for the warm child: a `-v` miss, which runs
/// the worktree check itself and spawns the child only when something moved
/// (a hit hands the check to the child unasked). The harness waits for the
/// child, so its reindex has landed when this returns.
fn warmed(db: &Path, cwd: &Path) -> bool {
    let run = rq_cmd(db, cwd)
        .args(["-v", "NoSuchSymbolAnywhere"])
        .output()
        .expect("run rq");
    String::from_utf8_lossy(&run.stderr).contains("background warm (detached)")
}

/// Run git in `dir`, failing the test if it fails: a missing or broken git
/// would otherwise surface as a puzzling assert much later.
fn git(dir: &Path, args: &[&str]) {
    let out = git_cmd(dir).args(args).output().expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `git init` a directory (no commits needed) so it reads as a git repo.
fn git_init(dir: &Path) {
    git(dir, &["init", "-q"]);
}

/// `git init` + commit everything, so files are *tracked* (warming enumerates a
/// committed repo from `git ls-files`, not a filesystem walk).
fn git_init_commit(dir: &Path) {
    git_init(dir);
    git(dir, &["add", "-A"]);
    git(
        dir,
        &[
            "-c",
            "user.email=t@e.st",
            "-c",
            "user.name=test",
            "commit",
            "--allow-empty",
            "-qm",
            "init",
        ],
    );
}

#[test]
fn index_search_and_status_through_the_cli() {
    let (dir, db) = scratch("basic");
    fs::write(dir.join("alpha.rb"), "class HandlerA\nend\n").unwrap();
    fs::write(dir.join("beta.rb"), "class HandlerB\nend\n").unwrap();

    // index the working directory
    let (code, out) = rq(&db, &dir, &["--index"]);
    assert_eq!(code, 0, "index failed: {out}");
    assert!(out.contains("symbol"), "index output: {out}");

    // search — the tie breaks alphabetically, so HandlerA leads
    let (code, out) = rq(&db, &dir, &["handler"]);
    assert_eq!(code, 0, "search failed: {out}");
    assert!(
        first_line(&out).contains("HandlerA"),
        "search output: {out}"
    );

    // status shows the repo
    let (code, out) = rq(&db, &dir, &["--status"]);
    assert_eq!(code, 0, "status failed: {out}");
    assert!(out.contains("local:"), "status output: {out}");
}

/// A reader that stops early (`rq --status | head -1`) ends rq quietly, not
/// with a panic over the broken pipe.
#[test]
fn a_closed_stdout_ends_rq_quietly() {
    let (dir, db) = scratch("epipe");
    fs::write(dir.join("alpha.rb"), "class HandlerA\nend\n").unwrap();
    assert_eq!(rq(&db, &dir, &["--index"]).0, 0);
    for args in [&["--status"][..], &["--status", "--json"], &["handler"]] {
        let mut child = rq_cmd(&db, &dir)
            .args(args)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("run rq");
        drop(child.stdout.take()); // gone before rq writes
        let out = child.wait_with_output().expect("wait for rq");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.code() != Some(101) && !err.contains("panicked"),
            "{args:?}: {:?} {err}",
            out.status
        );
    }
}

#[test]
fn a_strong_match_suppresses_the_scattered_tail() {
    // when the query lands an exact/prefix name match, fuzzy near-matches are
    // dropped — `employeescontroller` keeps EmployeesController, not the scattered
    // EmployeeStatusController (employee + s + …controller, skipping "tatus").
    let (dir, db) = scratch("gate");
    fs::write(
        dir.join("employees_controller.rb"),
        "class EmployeesController\nend\n",
    )
    .unwrap();
    fs::write(
        dir.join("employee_status_controller.rb"),
        "class EmployeeStatusController\nend\n",
    )
    .unwrap();
    rq(&db, &dir, &["--index"]);

    let (_, out) = rq(&db, &dir, &["employeescontroller", "--ndjson"]);
    assert!(out.contains("EmployeesController"), "exact kept: {out}");
    assert!(
        !out.contains("EmployeeStatusController"),
        "scattered fuzzy dropped: {out}"
    );
}

#[test]
fn a_wildcard_bridges_an_explicit_gap() {
    // `*` reaches across words: `widget*controller` finds
    // WidgetAlphaBravoController. An unrelated file stays out.
    let (dir, db) = scratch("wildcard");
    fs::write(
        dir.join("widget_alpha_bravo_controller.rb"),
        "class WidgetAlphaBravoController\nend\n",
    )
    .unwrap();
    fs::write(dir.join("gadget_service.rb"), "class GadgetService\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);

    let (code, out) = rq(&db, &dir, &["widget*controller", "--ndjson"]);
    assert_eq!(code, 0, "wildcard search should match: {out}");
    assert!(
        out.contains("WidgetAlphaBravoController"),
        "star bridges the gap: {out}"
    );
    assert!(!out.contains("GadgetService"), "non-match excluded: {out}");

    // without the star, the fuzzy matcher skips the words too, at a price
    let (code, out) = rq(&db, &dir, &["widgetcontroller"]);
    assert!(
        code == 0 && out.contains("WidgetAlphaBravoController"),
        "{out}"
    );
}

#[test]
fn cold_index_builds_a_working_fuzzy_index() {
    // a cold `--index` suspends per-row index upkeep and builds in bulk at the
    // end; a mid-word substring (not a prefix of the name) only resolves
    // through fuzzy recall, so this proves the bulk pass produced a usable index
    let (dir, db) = scratch("coldindex");
    fs::write(dir.join("a.rb"), "class AlphaWidgetController\nend\n").unwrap();
    let (code, out) = rq(&db, &dir, &["--index"]);
    assert_eq!(code, 0, "index failed: {out}");

    // "widget" is mid-word in AlphaWidgetController — exact/prefix can't reach it
    let (code, out) = rq(&db, &dir, &["widget"]);
    assert_eq!(code, 0, "fuzzy recall should find it: {out}");
    assert!(out.contains("AlphaWidgetController"), "fuzzy recall: {out}");
}

#[test]
fn the_name_index_answers_fuzzy_queries_and_keeps_up_with_edits() {
    // fuzzy recall reads the name index: built at the end of a cold index,
    // then appended to as files are written
    let (dir, db) = scratch("nameindex");
    fs::write(dir.join("a.rb"), "class AlphaWidgetController\nend\n").unwrap();
    fs::write(dir.join("connection_pool.rb"), "module Base\nend\n").unwrap();
    let (code, out) = rq(&db, &dir, &["--index"]);
    assert_eq!(code, 0, "index failed: {out}");
    let scan = |query: &str| {
        let out = rq_cmd(&db, &dir)
            .args([query, "--json"])
            .output()
            .expect("run rq");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    // an abbreviation, not a substring of the name
    assert!(scan("wdgctl").contains("AlphaWidgetController"));
    // a module named only by its file
    assert!(scan("conpool").contains("\"Base\""));

    fs::write(dir.join("b.rb"), "class BetaGadgetFactory\nend\n").unwrap();
    let (code, out) = rq(&db, &dir, &["--index"]);
    assert_eq!(code, 0, "reindex failed: {out}");
    assert!(
        scan("gdgfac").contains("BetaGadgetFactory"),
        "an appended name"
    );
}

#[test]
fn a_search_that_warms_a_cold_repo_leaves_a_working_fuzzy_index() {
    // the same, when the first contact is a search rather than `--index`: the
    // budgeted warm it runs must leave the name index usable, both for this
    // answer and for the next query
    let (dir, db) = scratch("coldwarm");
    fs::write(dir.join("a.rb"), "class AlphaWidgetController\nend\n").unwrap();
    fs::write(dir.join("b.rb"), "class BetaGadget\nend\n").unwrap();
    git_init_commit(&dir);

    let (code, out) = rq(&db, &dir, &["widget"]);
    assert!(
        code == 0 && out.contains("AlphaWidgetController"),
        "warm: {out}"
    );
    let (code, out) = rq(&db, &dir, &["gadget"]);
    assert!(code == 0 && out.contains("BetaGadget"), "next query: {out}");
}

#[test]
fn a_compact_namespaced_class_is_found_by_its_leaf_name() {
    // `class A::B::EmployeesController` must be found by `employeescontroller`
    // (its leaf), and must survive next to a top-level EmployeesController — the
    // relevance gate shouldn't prune a legitimate exact-leaf match
    let (dir, db) = scratch("namespaced");
    fs::write(
        dir.join("a.rb"),
        "class My::Module::EmployeesController\n  def index; end\nend\n",
    )
    .unwrap();
    fs::write(
        dir.join("b.rb"),
        "class EmployeesController\n  def show; end\nend\n",
    )
    .unwrap();
    rq(&db, &dir, &["--index"]);

    let (code, out) = rq(&db, &dir, &["employeescontroller", "--ndjson"]);
    assert_eq!(code, 0, "search failed: {out}");
    // both files surface — the namespaced one isn't pruned
    assert!(out.contains("a.rb"), "namespaced class kept: {out}");
    assert!(out.contains("b.rb"), "top-level class kept: {out}");
}

#[test]
fn a_bare_class_name_answers_the_top_level_class_first() {
    // a nested one has the bigger body, which used to decide it
    let (dir, db) = scratch("top-level");
    for (path, src) in [
        (
            "app/models/account.rb",
            "class Account < ApplicationRecord\n  has_many :users\n  has_many :invoices\nend\n",
        ),
        (
            "app/services/billing/providers/account.rb",
            "module Billing\n  module Providers\n    class Account\n      def charge\n        1\n      end\n    end\n  end\nend\n",
        ),
        (
            "app/reports/types/account.rb",
            "module Reports\n  module Types\n    class Account\n    end\n  end\nend\n",
        ),
    ] {
        let file = dir.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, src).unwrap();
    }
    rq(&db, &dir, &["--index"]);

    let (code, out) = rq(&db, &dir, &["Account", "--json"]);
    assert_eq!(code, 0, "search failed: {out}");
    let hits: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(hits[0]["file"], "app/models/account.rb", "{out}");
    assert!(
        hits[0]["features"]
            .as_array()
            .unwrap()
            .contains(&"top_level".into())
    );
}

#[test]
fn foo_dot_new_finds_the_constructor() {
    // `Widget.new` runs `initialize` (Ruby) / `__init__` (Python) — the name
    // the user typed is not the name the definition carries.
    let (dir, db) = scratch("constructor");
    fs::write(
        dir.join("a.rb"),
        "class Widget\n  def initialize; end\n  def self.build; end\nend\nclass Other\n  def initialize; end\nend\n",
    )
    .unwrap();
    fs::write(
        dir.join("b.py"),
        "class Gadget:\n    def __init__(self):\n        pass\n",
    )
    .unwrap();
    rq(&db, &dir, &["--index"]);

    let (code, out) = rq(&db, &dir, &["Widget.new", "--ndjson"]);
    assert_eq!(code, 0, "Widget.new should resolve: {out}");
    assert!(out.contains("\"initialize\""), "finds initialize: {out}");
    assert!(out.contains("\"line\":2"), "the one in Widget: {out}");
    assert!(!out.contains("\"line\":6"), "not Other's: {out}");

    let (code, out) = rq(&db, &dir, &["Gadget.new", "--ndjson"]);
    assert!(code == 0 && out.contains("__init__"), "python too: {out}");

    // `.` is a scope separator generally, not only for `new`
    let (code, out) = rq(&db, &dir, &["Widget.build", "--ndjson"]);
    assert!(
        code == 0 && out.contains("\"build\""),
        "class method: {out}"
    );

    // a slip in the scope recovers on the typo retry, flagged as a guess
    let (code, out) = rq(&db, &dir, &["Widgit.new", "--ndjson"]);
    assert!(
        code == 0 && out.contains("\"line\":2"),
        "scope typo recovers: {out}"
    );
    assert!(!out.contains("\"confidence\":1.0"), "not certain: {out}");

    // no scope answers `Widget.Builder`, so `.` falls back to a one-char wildcard
    fs::write(dir.join("c.rb"), "class Widget2Builder\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);
    let (code, out) = rq(&db, &dir, &["Widget.Builder", "--ndjson"]);
    assert!(
        code == 0 && out.contains("Widget2Builder"),
        "wildcard fallback: {out}"
    );
}

#[test]
fn foo_dot_new_ranks_the_constructor_above_new_prefixed_methods() {
    // `new_items` and `new?` are prefix matches for `new`; the constructor is
    // the exact answer and must survive the relevance gate beside them
    let (dir, db) = scratch("constructor-vs-prefix");
    fs::write(
        dir.join("widget.rb"),
        "class Widget\n  def initialize; end\n  def new_items; end\n  def new?; end\nend\n",
    )
    .unwrap();
    fs::write(
        dir.join("gadget.py"),
        "class Gadget:\n    def __init__(self):\n        pass\n    def new_items(self):\n        pass\n",
    )
    .unwrap();
    rq(&db, &dir, &["--index"]);

    for (q, ctor) in [("Widget.new", "initialize"), ("Gadget.new", "__init__")] {
        let (code, out) = rq(&db, &dir, &[q, "--json"]);
        assert_eq!(code, 0, "{q}: {out}");
        let hits: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(hits[0]["name"], ctor, "{q}: {out}");
    }
}

#[test]
fn foo_dot_new_keeps_a_constructor_the_filters_keep() {
    // the class `Widget` answers `Widget.new` over `Dev::Widget#initialize`,
    // but not when a path, kind or language filter would drop the class
    let (dir, db) = scratch("constructor-filters");
    fs::create_dir_all(dir.join("app")).unwrap();
    fs::create_dir_all(dir.join("lib")).unwrap();
    fs::write(dir.join("app/widget.rb"), "class Widget < Base\nend\n").unwrap();
    fs::write(dir.join("app/widget.js"), "export class Widget {}\n").unwrap();
    fs::write(
        dir.join("lib/dev.rb"),
        "module Dev\n  class Widget\n    def initialize; end\n  end\nend\n",
    )
    .unwrap();
    rq(&db, &dir, &["--index"]);

    let (code, out) = rq(&db, &dir, &["Widget.new", "--json"]);
    assert_eq!(code, 0, "{out}");
    let hits: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(hits[0]["kind"], "class", "unfiltered: {out}");

    for filter in [
        &["lib"][..],
        &["-k", "method"],
        &["--lang", "ruby", "-k", "m"],
    ] {
        let mut args = vec!["Widget.new", "--json"];
        args.extend_from_slice(filter);
        let (code, out) = rq(&db, &dir, &args);
        assert_eq!(code, 0, "{filter:?}: {out}");
        let hits: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(hits[0]["name"], "initialize", "{filter:?}: {out}");
    }
}

#[test]
fn foo_dot_new_without_its_own_constructor_finds_the_class() {
    // Widget inherits `initialize`; rq doesn't track inheritance, so the class
    // is the answer — never a similarly named class's constructor.
    let (dir, db) = scratch("inherited-constructor");
    fs::write(
        dir.join("a.rb"),
        "class Base\n  def initialize; end\nend\nclass Widget < Base\n  def run; end\nend\nclass Widgey\n  def initialize; end\nend\n",
    )
    .unwrap();
    fs::write(
        dir.join("b.py"),
        "class Gadget(Base):\n    def run(self):\n        pass\n",
    )
    .unwrap();
    rq(&db, &dir, &["--index"]);

    let (code, out) = rq(&db, &dir, &["Widget.new", "--ndjson"]);
    assert_eq!(code, 0, "Widget.new should resolve: {out}");
    assert_eq!(out.lines().count(), 1, "just the class: {out}");
    assert!(
        out.contains("\"class\"") && out.contains("\"line\":4"),
        "Widget: {out}"
    );
    assert!(out.contains("constructor_owner"), "flagged: {out}");
    assert!(out.contains("\"confidence\":0.75"), "not certain: {out}");

    let (code, out) = rq(&db, &dir, &["Gadget.new", "--ndjson"]);
    assert!(code == 0 && out.contains("\"Gadget\""), "python too: {out}");
}

#[test]
fn a_qualified_query_resolves_to_the_method_in_the_named_scope() {
    // `Foo::Bar#baz` must find the `baz` defined inside `Foo::Bar` and, since a
    // scope match exists, suppress the same-named `baz` in another scope.
    let (dir, db) = scratch("qualified");
    fs::write(
        dir.join("a.rb"),
        "module Foo\n  class Bar\n    def baz; end\n  end\nend\n",
    )
    .unwrap();
    fs::write(
        dir.join("b.rb"),
        "module Other\n  class Bar\n    def baz; end\n  end\nend\n",
    )
    .unwrap();
    rq(&db, &dir, &["--index"]);

    let (code, out) = rq(&db, &dir, &["Foo::Bar#baz", "--ndjson"]);
    assert_eq!(code, 0, "search failed: {out}");
    assert!(out.contains("a.rb"), "in-scope baz surfaces: {out}");
    assert!(
        !out.contains("b.rb"),
        "out-of-scope baz is gated out: {out}"
    );

    // A scope nothing lives in is a miss, not a fallback to every candidate.
    // It used to fall back, which made a made-up owner indistinguishable from
    // the real one whenever the leaf name was unique.
    let (code, out) = rq(&db, &dir, &["Nope::Bar#baz", "--ndjson"]);
    assert_ne!(code, 0, "an unmatched scope must not succeed: {out}");
    assert!(out.contains("scope_not_found"), "and says why: {out}");
    // reported as "not there, but here" — the useful half of the answer
    assert!(out.contains("found_in"), "names where it does live: {out}");
}

#[test]
fn a_package_or_module_scope_is_found_in_the_path() {
    // Go packages and Python modules name a scope no parent records: the
    // directory does. Two `Widget`s, one per package.
    let (dir, db) = scratch("path-scope");
    for (path, src) in [
        ("shop/widget.go", "package shop\n\ntype Widget struct{}\n"),
        ("store/widget.go", "package store\n\ntype Widget struct{}\n"),
        ("pkg/db/models/query.py", "class Widget:\n    pass\n"),
    ] {
        let file = dir.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, src).unwrap();
    }
    rq(&db, &dir, &["--index"]);

    let (code, out) = rq(&db, &dir, &["store.Widget", "--ndjson"]);
    assert_eq!(code, 0, "package scope resolves: {out}");
    assert!(first_line(&out).contains("store/widget.go"), "{out}");
    assert!(
        !out.contains("shop/"),
        "the other package is out of scope: {out}"
    );

    let (code, out) = rq(&db, &dir, &["pkg.db.models.Widget", "--ndjson"]);
    assert!(code == 0 && first_line(&out).contains("query.py"), "{out}");

    // a scope neither a parent nor a path holds is still a miss, and the
    // name's real home is reported only for that very name
    let (code, out) = rq(&db, &dir, &["orders.Widget", "--ndjson"]);
    assert!(code != 0 && out.contains("found_in"), "{out}");
    let (code, out) = rq(&db, &dir, &["orders.Widgt", "--ndjson"]);
    assert!(
        code != 0 && !out.contains("found_in"),
        "a fuzzy leaf is no home: {out}"
    );
}

#[test]
fn a_godoc_receiver_reads_as_its_type() {
    // `(*Widget).Build` is how godoc names a method; the `*` is not a glob
    let (dir, db) = scratch("godoc-receiver");
    fs::write(
        dir.join("widget.go"),
        "package shop\n\ntype Widget struct{}\n\nfunc (w *Widget) Build() {}\n\ntype Gadget struct{}\n\nfunc (g *Gadget) Build() {}\n",
    )
    .unwrap();
    rq(&db, &dir, &["--index"]);

    let (code, out) = rq(&db, &dir, &["(*Widget).Build", "--ndjson"]);
    assert_eq!(code, 0, "search failed: {out}");
    assert!(
        first_line(&out).contains("\"parent\":\"Widget\""),
        "Widget's Build: {out}"
    );
    assert!(!out.contains("Gadget"), "not Gadget's: {out}");
}

#[test]
fn json_results_carry_the_definition_span() {
    // a result reports line..=end_line so a caller can read the exact span
    let (dir, db) = scratch("endline");
    fs::write(
        dir.join("a.rb"),
        "class Widget\n  def go\n    1\n  end\nend\n",
    )
    .unwrap();
    rq(&db, &dir, &["--index"]);

    let (code, out) = rq(&db, &dir, &["Widget", "-l", "1", "--ndjson"]);
    assert_eq!(code, 0, "search failed: {out}");
    // class Widget spans line 1 through its `end` on line 5
    assert!(out.contains("\"line\":1"), "start line present: {out}");
    assert!(out.contains("\"end_line\":5"), "end line present: {out}");
    // absent optionals are omitted, not null — same shape as --symbols
    assert!(
        !out.contains("\"parent\":null"),
        "no null fields in hit JSON: {out}"
    );
}

#[test]
fn show_prints_the_body_when_confident_and_lists_when_not() {
    let (dir, db) = scratch("show");
    fs::write(
        dir.join("a.rb"),
        "class Widget\n  def go\n    42\n  end\nend\n",
    )
    .unwrap();
    // two same-named classes so a bare fuzzy query is ambiguous
    fs::write(dir.join("b.rb"), "class Thing\nend\nclass Thang\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);

    // confident (exact, dominant): --show prints the full source span as `body`
    let (code, out) = rq(&db, &dir, &["--show", "Widget", "-j"]);
    assert_eq!(code, 0, "show failed: {out}");
    assert!(
        out.contains("\"body\""),
        "confident show carries body: {out}"
    );
    assert!(
        out.contains("def go"),
        "body has the definition source: {out}"
    );
    assert!(!out.contains("\"score\""), "score dropped from JSON: {out}");
    assert!(out.contains("\"confidence\""), "confidence present: {out}");

    // ambiguous (two fuzzy `Th*` matches): no body, falls back to the list
    let (_ok, out) = rq(&db, &dir, &["--show", "Th", "-j"]);
    assert!(
        !out.contains("\"body\""),
        "ambiguous show prints no body: {out}"
    );
}

#[test]
fn show_prints_every_good_match_when_they_are_few() {
    let (dir, db) = scratch("show-few");
    for (file, class) in [("cart", "Cart"), ("order", "Order")] {
        let src = format!("class {class}\n  def settle\n    :{file}\n  end\nend\n");
        fs::write(dir.join(format!("{file}.rb")), src).unwrap();
    }
    fs::create_dir_all(dir.join("spec")).unwrap();
    fs::write(
        dir.join("spec/fake.rb"),
        "class FakeCart\n  def settle\n    :fake\n  end\nend\n",
    )
    .unwrap();
    git_init_commit(&dir);

    let (code, out, err) = rq_full(&db, &dir, &["--show", "settle"], &[], None);
    assert_eq!(code, 0, "{out}{err}");
    for part in [
        "cart.rb:2",
        "Cart",
        ":cart",
        "order.rb:2",
        "Order",
        ":order",
    ] {
        assert!(out.contains(part), "missing {part}: {out}");
    }
    // the one held back is said to be, and where
    assert!(!out.contains(":fake"), "{out}");
    assert!(err.contains("1 more") && err.contains("tests"), "{err}");

    // the shape the list has, each row with its body
    let (_, out) = rq(&db, &dir, &["--show", "settle", "--json"]);
    let rows = json(&out);
    assert_eq!(rows.as_array().unwrap().len(), 2, "{out}");
    for row in rows.as_array().unwrap() {
        assert!(row["body"].as_str().unwrap().contains("def settle"));
        assert_eq!(row["not_shown"], 1, "{out}");
    }
    let (_, out) = rq(&db, &dir, &["--show", "settle,FakeCart", "-J"]);
    let rows: Vec<_> = out.lines().map(json).collect();
    let asked: Vec<_> = rows.iter().map(|r| r["query"].as_str().unwrap()).collect();
    assert_eq!(asked, ["settle", "settle", "FakeCart"], "{out}");

    // in the tests asked about, theirs is the match
    let (_, out) = rq(&db, &dir, &["--show", "settle", "spec"]);
    assert!(out.contains(":fake"), "{out}");
}

#[test]
fn show_with_a_limit_prints_that_many_exact_matches() {
    let (dir, db) = scratch("show-limit");
    let long = "    step\n".repeat(120);
    let class = |name: &str, body: &str| {
        format!("class {name}\n  def settle\n    :{name}\n{body}  end\nend\n")
    };
    fs::create_dir_all(dir.join("spec")).unwrap();
    for (file, src) in [
        ("ledger.rb", class("Ledger", &long)),
        ("order.rb", class("Order", "")),
        ("spec/fake.rb", class("FakeOrder", "")),
        (
            "admin.rb",
            "module Admin\n  class Order\n    def order; end\n  end\nend\n".into(),
        ),
        ("near.rb", "class Near\n  def settlement; end\nend\n".into()),
    ] {
        fs::write(dir.join(file), src).unwrap();
    }
    git_init_commit(&dir);
    let bodies = |args: &[&str]| -> Vec<serde_json::Value> {
        let (code, out) = rq(&db, &dir, &[&["--show", "-J"], args].concat());
        assert_eq!(code, 0, "{args:?} {out}");
        out.lines().map(json).collect()
    };
    let read = |rows: &[serde_json::Value]| -> Vec<(String, u64)> {
        rows.iter()
            .map(|r| {
                assert!(r["body"].is_string(), "no body: {r}");
                let left = r.get("not_shown").map_or(0, |n| n.as_u64().unwrap());
                (r["file"].as_str().unwrap().to_string(), left)
            })
            .collect()
    };
    let at = |file: &str, left: u64| (file.to_string(), left);

    // too long together for `--show` alone, and the first is printed anyway
    assert!(bodies(&["settle"])[0].get("body").is_none());
    let one = read(&bodies(&["settle", "-l", "1"]));
    assert_eq!(one.iter().map(|(_, n)| *n).collect::<Vec<_>>(), [2]);
    let two = read(&bodies(&["settle", "-l", "2"]));
    assert_eq!(two.len(), 2);
    assert!(two.iter().all(|(f, n)| *n == 1 && f != "spec/fake.rb"));
    // `0`, or more than there are: every exact match, and no `settlement`
    let all = read(&bodies(&["settle", "-l", "0"]));
    assert_eq!(all.len(), 3);
    assert_eq!(all[2], at("spec/fake.rb", 0));
    assert_eq!(read(&bodies(&["settle", "-l", "9"])), all);

    // a clear winner's runners-up, of the name as typed
    assert_eq!(read(&bodies(&["Order"])), [at("order.rb", 1)]);
    let both = [at("order.rb", 0), at("admin.rb", 0)];
    assert_eq!(read(&bodies(&["Order", "-l", "3"])), both);
    // lower case is either
    assert_eq!(read(&bodies(&["order", "-l", "1"])), [at("order.rb", 2)]);

    // each name gets its own N, and filters still apply
    let rows = bodies(&["settle,Order", "-l", "1"]);
    assert_eq!(read(&rows)[1], at("order.rb", 1));
    assert_eq!((rows.len(), &rows[1]["query"]), (2, &json("\"Order\"")));
    assert_eq!(
        read(&bodies(&["class", "order", "-l", "2"])),
        [at("order.rb", 0), at("admin.rb", 0)]
    );
    assert_eq!(
        read(&bodies(&["settle", "spec", "-l", "2"])),
        [at("spec/fake.rb", 0)]
    );

    // `--json` agrees, one an object and two an array
    let (_, out) = rq(&db, &dir, &["--show", "settle", "-l", "1", "--json"]);
    assert_eq!(json(&out)["not_shown"], 2);
    let (_, out) = rq(&db, &dir, &["--show", "settle", "-l", "2", "--json"]);
    assert_eq!(json(&out).as_array().unwrap().len(), 2);

    let (_, _, err) = rq_full(&db, &dir, &["--show", "settle", "-l", "2"], &[], None);
    assert!(err.contains("1 more") && err.contains("in tests"), "{err}");
    // no exact match: the limit asks for nothing new
    let (_, out, err) = rq_full(&db, &dir, &["--show", "stl", "-l", "2"], &[], None);
    assert!(!out.contains("def settle\n    :"), "{out}");
    assert!(err.contains("no single confident match"), "{err}");
}

#[test]
fn show_prints_no_definition_an_edit_moved_renamed_or_deleted() {
    // no warm between: what's printed is right because it was checked
    let class = |n: usize| format!("class C{n:02}\n  def settle\n    :body{n:02}\n  end\nend\n");
    let file = |n: usize| format!("c{n:02}.rb");
    type Files = std::ops::Range<usize>;
    const NONE: Files = 0..0;
    // (args, deleted, renamed away, moved down, printed, not shown: a rename
    // in a file left out isn't known until the index reads it)
    type Case<'a> = (&'a [&'a str], Files, Files, Files, Files, u64);
    let cases: &[Case] = &[
        (&["-l", "1"], 1..3, NONE, 3..4, 3..4, 11),
        (&["-l", "1"], 1..5, NONE, NONE, 5..6, 9),
        (&["-l", "2"], NONE, 1..6, 6..8, 6..8, 7),
        (&["-l", "2"], 12..15, NONE, NONE, 1..3, 9),
        (&["-l", "0"], 5..7, 1..5, 7..15, 7..15, 0),
        (&[], 1..13, NONE, 13..14, 13..15, 0),
        (&[], NONE, 1..13, 13..14, 13..15, 0),
        (&["class", "C14"], NONE, NONE, 14..15, 14..15, 0),
    ];
    for (i, (args, deleted, renamed, moved, printed, not_shown)) in cases.iter().enumerate() {
        let (dir, db) = scratch("show-stale");
        for n in 1..=14 {
            fs::write(dir.join(file(n)), class(n)).unwrap();
        }
        git_init_commit(&dir);
        rq(&db, &dir, &["--index"]);
        for n in deleted.clone() {
            fs::remove_file(dir.join(file(n))).unwrap();
        }
        for n in renamed.clone() {
            fs::write(dir.join(file(n)), class(n).replace("settle", "other")).unwrap();
        }
        for n in moved.clone() {
            fs::write(dir.join(file(n)), format!("# a\n# b\n# c\n{}", class(n))).unwrap();
        }
        let args = match args.first() {
            Some(&"class") => [&["--show", "-J"], *args].concat(),
            _ => [&["--show", "settle", "-J"], *args].concat(),
        };
        let (code, out, _) = rq_full(&db, &dir, &args, &NO_CHILD, None);
        assert_eq!(code, 0, "case {i}: {out}");
        let rows: Vec<_> = out.lines().map(json).collect();
        let files: Vec<_> = rows.iter().map(|r| r["file"].as_str().unwrap()).collect();
        let want: Vec<_> = printed.clone().map(file).collect();
        assert_eq!(files, want, "case {i}");
        for (row, n) in rows.iter().zip(printed.clone()) {
            let body = row["body"].as_str().unwrap_or_default();
            assert!(body.contains(&format!(":body{n:02}")), "case {i}: {row}");
            assert!(!body.contains('#'), "case {i}: {row}");
            assert_eq!(
                row["not_shown"].as_u64().unwrap_or(0),
                *not_shown,
                "case {i}"
            );
        }
    }
}

#[test]
fn a_list_and_open_check_what_moves_up_too() {
    let class = |n: usize| format!("class C{n:03}\n  def settle\n    1\n  end\nend\n");
    let file = |n: usize| format!("c{n:03}.rb");
    type Files = std::ops::Range<usize>;
    const NONE: Files = 0..0;
    // (limit, of 14, deleted, renamed away, moved down two lines, listed)
    let cases: &[(&str, Files, Files, Files, Files)] = &[
        ("1", 1..5, NONE, 5..6, 5..6),
        ("1", NONE, 1..5, 5..6, 5..6),
        ("2", 1..4, 4..8, 8..9, 8..10),
        ("10", 1..13, NONE, NONE, 13..15),
    ];
    for (limit, deleted, renamed, moved, listed) in cases {
        let (dir, db) = scratch("list-stale");
        for n in 1..=14 {
            fs::write(dir.join(file(n)), class(n)).unwrap();
        }
        git_init_commit(&dir);
        rq(&db, &dir, &["--index"]);
        for n in deleted.clone() {
            fs::remove_file(dir.join(file(n))).unwrap();
        }
        for n in renamed.clone() {
            fs::write(dir.join(file(n)), class(n).replace("settle", "other")).unwrap();
        }
        for n in moved.clone() {
            fs::write(dir.join(file(n)), format!("# a\n# b\n{}", class(n))).unwrap();
        }
        let line = |n: usize| if moved.contains(&n) { 4 } else { 2 };

        // --open first: it leaves the deleted ones in the index for the list
        let run = rq_cmd(&db, &dir)
            .args(["--open", "settle", "-l", limit])
            .env("RQ_OPEN", "echo")
            .output()
            .unwrap();
        let opened = String::from_utf8_lossy(&run.stdout).trim().to_string();
        let top = format!("{}:{}", file(listed.start), line(listed.start));
        assert!(opened.ends_with(&top), "{top}: {opened}");

        let args = ["settle", "-J", "-l", limit];
        let (code, out, err) = rq_full(&db, &dir, &args, &NO_CHILD, None);
        assert_eq!(code, 0, "{err}");
        let rows: Vec<_> = (out.lines().map(json))
            .map(|r| {
                (
                    r["file"].as_str().unwrap().into(),
                    r["line"].as_u64().unwrap(),
                )
            })
            .collect();
        let want: Vec<_> = (listed.clone())
            .map(|n| (file(n), line(n) as u64))
            .collect();
        assert_eq!(rows, want, "{out}");
    }
}

/// A change under the first look has the search look 64 further, and stop once
/// a look finds nothing changed.
#[test]
fn a_change_is_looked_past_and_no_further_than_it_need_be() {
    let (dir, db) = scratch("look-past");
    let file = |n: usize| dir.join(format!("c{n:03}.rb"));
    for n in 1..=100 {
        let src = format!("class C{n:03}\n  def settle; end\nend\n");
        fs::write(file(n), src).unwrap();
    }
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    let total = |args: &[&str]| {
        let args = [&["settle", "-l", "1", "-J"], args].concat();
        let (code, out, err) = rq_full(&db, &dir, &args, &NO_CHILD, None);
        assert_eq!(code, 0, "{err}");
        json(first_line(&out))["total"].as_u64().unwrap()
    };
    let forms = [&[][..], &["--show"]];
    fs::remove_file(file(100)).unwrap();
    assert_eq!(forms.map(total), [100; 2], "nothing under the first look");
    fs::remove_file(file(1)).unwrap();
    assert_eq!(forms.map(total), [99; 2], "nothing in the 64 past it");
    fs::remove_file(file(8)).unwrap();
    assert_eq!(forms.map(total), [97; 2], "which has it look past those");
}

/// Confidence is over the runner-up, so one that's gone can't lower it: a cut
/// to one match says what a reindex would.
#[test]
fn confidence_is_over_a_runner_up_that_is_still_there() {
    let class = |n: usize| format!("class C{n}\n  def settle; end\nend\n");
    // the runner-up went, with or without one to take its place
    for (kept, deleted) in [(1, 2..6), (2, 2..5)] {
        let (dir, db) = scratch("runner-up");
        for n in 1..=5 {
            fs::write(dir.join(format!("c{n}.rb")), class(n)).unwrap();
        }
        git_init_commit(&dir);
        rq(&db, &dir, &["--index"]);
        let ask = |form: &[&str]| {
            let args = [form, &["settle", "-l", "1", "-J", "-v"]].concat();
            let (code, out, err) = rq_full(&db, &dir, &args, &NO_CHILD, None);
            assert_eq!(code, 0, "{err}");
            let row = json(first_line(&out));
            let searches = err.matches("search \"settle\": recall").count();
            ((row["confidence"].clone(), row["total"].clone()), searches)
        };
        let forms = [&[][..], &["--show"]];
        for form in forms {
            assert_eq!(ask(form).1, 1, "nothing changed");
        }
        deleted.for_each(|n| fs::remove_file(dir.join(format!("c{n}.rb"))).unwrap());
        let stale = forms.map(|form| ask(form).0);
        rq(&db, &dir, &["--index"]);
        assert_eq!(stale, forms.map(|form| ask(form).0), "{kept} kept");
    }
}

#[test]
fn a_list_after_many_changes_takes_a_few_searches() {
    let src = |n: usize| format!("class C{n:03}\n  def settle; end\nend\n");
    let gone = |path: &Path, _: String| fs::remove_file(path).unwrap();
    let renamed = |path: &Path, src: String| fs::write(path, src.replace("settle", "x")).unwrap();
    for change in [&gone as &dyn Fn(&Path, String), &renamed] {
        let (dir, db) = scratch("list-many-changed");
        let file = |n: usize| dir.join(format!("c{n:03}.rb"));
        for n in 1..=200 {
            fs::write(file(n), src(n)).unwrap();
        }
        git_init_commit(&dir);
        rq(&db, &dir, &["--index"]);
        let list = || {
            let args = ["settle", "-l", "1", "-v"];
            let (code, out, err) = rq_full(&db, &dir, &args, &NO_CHILD, None);
            assert_eq!(code, 0, "{err}");
            (out, err.matches("search \"settle\": recall").count())
        };
        let (_, searches) = list();
        assert_eq!(searches, 1, "nothing changed");
        for n in 1..200 {
            change(&file(n), src(n));
        }
        let (out, searches) = list();
        assert!(out.starts_with("c200.rb:2"), "{out}");
        assert!(searches <= 5, "{searches}");
    }
}

#[test]
fn show_of_a_name_no_file_holds_any_more_is_no_match_yet() {
    let (dir, db) = scratch("show-all-gone");
    for n in 1..=3 {
        fs::write(dir.join(format!("c{n}.rb")), "def settle\n  1\nend\n").unwrap();
    }
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    for n in 1..=3 {
        fs::remove_file(dir.join(format!("c{n}.rb"))).unwrap();
    }
    let (code, out, err) = rq_full(&db, &dir, &["--show", "settle", "-l", "1"], &NO_CHILD, None);
    assert_eq!((code, out.as_str()), (2, ""), "{err}");
}

#[test]
fn show_leaves_the_index_warmer_for_the_next_ask() {
    let (dir, db) = scratch("show-settles");
    let add = |name: &str| {
        let src = format!("class {name}\n  def settle\n    1\n  end\nend\n");
        fs::write(dir.join(format!("{name}.rb")), src).unwrap();
        git_init_commit(&dir);
    };
    add("Cart");
    rq(&db, &dir, &["--index"]);

    let show = |args: &[&str]| rq(&db, &dir, &[&["--show", "settle", "-J"], args].concat()).1;
    // one body, several, and a given number: each exit hands the commit on
    for (n, (class, args)) in [("Order", &[][..]), ("Refund", &[]), ("Bill", &["-l", "1"])]
        .into_iter()
        .enumerate()
    {
        add(class);
        assert_eq!(json(show(args).lines().next().unwrap())["name"], "settle");
        assert_eq!(show(&["-l", "0"]).lines().count(), n + 2, "{class}");
    }
}

#[test]
fn show_of_a_name_typed_with_a_capital_skips_the_lower_case_ones() {
    let (dir, db) = scratch("show-case");
    let method = |class: &str| format!("class {class}\n  def ok\n    1\n  end\nend\n");
    for (file, src) in [
        ("http.rb", "module Http\n  OK = 200\nend\n".to_string()),
        ("mail.rb", "module Mail\n  OK = 250\nend\n".to_string()),
        ("reply.rb", method("Reply")),
        ("receipt.rb", method("Receipt")),
    ] {
        fs::write(dir.join(file), src).unwrap();
    }
    git_init_commit(&dir);
    for (query, want) in [("OK", &["OK", "OK"][..]), ("ok", &["OK", "OK", "ok", "ok"])] {
        for limit in [&[][..], &["-l", "9"]] {
            let (code, out) = rq(&db, &dir, &[&["--show", query, "-J"], limit].concat());
            assert_eq!(code, 0, "{out}");
            let rows: Vec<_> = out.lines().map(json).collect();
            let mut names: Vec<_> = rows.iter().map(|r| r["name"].as_str().unwrap()).collect();
            names.sort_unstable();
            assert_eq!(names, want, "{query} {limit:?}");
            assert!(rows.iter().all(|r| r["body"].is_string()), "{out}");
            assert!(rows[0].get("not_shown").is_none(), "{out}");
        }
    }
}

/// No pass can say what it would read under a directory it can't list, so an
/// edit there is no proof a match is gone.
#[test]
fn an_edit_in_a_directory_that_cannot_be_listed_is_still_an_answer() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, db) = scratch("unlisted");
    let sub = dir.join("sub");
    fs::create_dir(&sub).unwrap();
    let src = "class Cart\n  def settle\n    1\n  end\nend\n";
    fs::write(sub.join("cart.rb"), src).unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    fs::write(sub.join("cart.rb"), format!("# a\n{src}")).unwrap();
    fs::set_permissions(&sub, fs::Permissions::from_mode(0o311)).unwrap();
    let list = rq_full(&db, &dir, &["settle", "-J"], &NO_CHILD, None);
    let show = rq_full(&db, &dir, &["--show", "settle"], &NO_CHILD, None);
    fs::set_permissions(&sub, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        (list.0, top_file(&list.1)),
        (0, "sub/cart.rb".into()),
        "{}",
        list.2
    );
    // listed, with no body from content the index hasn't read
    assert_eq!(
        (show.0, first_line(&show.1)),
        (0, "sub/cart.rb:2  method settle · Cart")
    );
    assert!(show.2.contains("sub/cart.rb (changed"), "{}", show.2);
}

#[test]
fn show_says_which_match_it_could_not_read() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, db) = scratch("show-unreadable");
    for class in ["Bill", "Cart"] {
        let src = format!("class {class}\n  def settle\n    :{class}\n  end\nend\n");
        fs::write(dir.join(format!("{class}.rb")), src).unwrap();
    }
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    let locked = fs::Permissions::from_mode(0o000);
    fs::set_permissions(dir.join("Bill.rb"), locked).unwrap();

    // the next one stands in for it, with a number or without
    for limit in [&[][..], &["-l", "1"], &["-l", "0"]] {
        let args = [&["--show", "settle"], limit].concat();
        let (code, out, err) = rq_full(&db, &dir, &args, &NO_CHILD, None);
        assert_eq!(code, 0, "{err}");
        assert!(out.contains(":Cart") && !out.contains("Bill"), "{out}");
        assert!(err.contains("Bill.rb (unreadable)"), "{limit:?}: {err}");
        assert!(err.contains("1 more"), "{limit:?}: {err}");
    }
    // alone, it is listed rather than shown
    let (code, out, err) = rq_full(&db, &dir, &["--show", "Bill"], &NO_CHILD, None);
    assert_eq!((code, first_line(&out)), (0, "Bill.rb:1  class Bill"));
    assert!(err.contains("Bill.rb (unreadable)"), "{err}");
    let (_, out) = rq(&db, &dir, &["--show", "Bill", "--json"]);
    assert!(json(&out).is_array(), "the list's shape: {out}");
}

/// What isn't a file any more, or is ignored and changed, holds nothing an
/// index would: it's no answer, wherever it ranks. Ignored alone, it stands.
#[test]
fn a_file_no_index_would_hold_is_no_answer() {
    let settle = |n: usize| format!("class C{n}\n  def settle\n    :body{n}\n  end\nend\n");
    let ignored = |file: &Path, src: String| {
        fs::write(file, format!("# a\n# b\n{src}")).unwrap();
        fs::write(file.with_file_name(".gitignore"), "c*.rb\n").unwrap();
    };
    let linked = |file: &Path, src: String| {
        fs::write(file.with_file_name("other.txt"), src).unwrap();
        fs::remove_file(file).unwrap();
        std::os::unix::fs::symlink("other.txt", file).unwrap();
    };
    let directory = |file: &Path, _: String| {
        fs::remove_file(file).unwrap();
        fs::create_dir(file).unwrap();
    };
    for (how, change) in [
        ("ignored", &ignored as &dyn Fn(&Path, String)),
        ("linked", &linked),
        ("directory", &directory),
    ] {
        // the first look's own, then what moves up past it
        for (deleted, changed) in [(0..0, 1..2), (0..0, 1..5), (1..4, 4..6)] {
            let (dir, db) = scratch("no-file");
            let file = |n: usize| dir.join(format!("c{n}.rb"));
            for n in 1..=6 {
                fs::write(file(n), settle(n)).unwrap();
            }
            git_init_commit(&dir);
            rq(&db, &dir, &["--index"]);
            deleted
                .clone()
                .for_each(|n| fs::remove_file(file(n)).unwrap());
            changed.clone().for_each(|n| change(&file(n), settle(n)));
            let top = format!("c{}.rb", changed.end);

            for args in [&["settle", "-l", "1"][..], &["--show", "settle", "-l", "1"]] {
                let args = [args, &["-J", "-v"]].concat();
                let (code, out, err) = rq_full(&db, &dir, &args, &NO_CHILD, None);
                assert_eq!(
                    (code, top_file(&out)),
                    (0, top.clone()),
                    "{how} {args:?}: {out}"
                );
                let searches = err.matches("search \"settle\": recall").count();
                assert!(searches <= 4, "{how}: {searches}");
            }
            let run = rq_cmd(&db, &dir)
                .args(["--open", "settle"])
                .env("RQ_OPEN", "echo")
                .output()
                .unwrap();
            let opened = String::from_utf8_lossy(&run.stdout);
            assert!(opened.contains(&top), "{how}: {opened}");

            // with a writer holding the index, what isn't a file is still out
            if how != "ignored" {
                let writer = rusqlite::Connection::open(&db).unwrap();
                writer.execute_batch("BEGIN IMMEDIATE").unwrap();
                let args = ["settle", "-l", "1", "-J", "--no-wait"];
                let (_, out, _) = rq_full(&db, &dir, &args, &NO_CHILD, None);
                assert_eq!(top_file(&out), top, "{how}, locked: {out}");
            }

            // alone, it is a miss: for good, if a pass wouldn't read it either
            let settled = how == "ignored" && deleted.is_empty();
            let miss = if settled { 1 } else { 2 };
            let alone = format!("C{}#settle", changed.start);
            for args in [&["--no-wait", &alone][..], &["--no-wait", "--show", &alone]] {
                let (code, out, err) = rq_full(&db, &dir, args, &NO_CHILD, None);
                assert_eq!((code, out.as_str()), (miss, ""), "{how} {args:?}: {err}");
                assert!(!err.contains("c1.rb"), "{how} {args:?}: {err}");
            }
        }
    }

    let (dir, db) = scratch("ignored-only");
    fs::write(dir.join("c1.rb"), settle(1)).unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    fs::write(dir.join(".gitignore"), "c1.rb\n").unwrap();
    let touched = fs::File::options().write(true).open(dir.join("c1.rb"));
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    touched.unwrap().set_modified(later).unwrap();
    let args = ["--show", "settle", "--no-wait"];
    let (code, out, err) = rq_full(&db, &dir, &args, &NO_CHILD, None);
    assert!(code == 0 && out.contains(":body1"), "{out}{err}");
}

/// `tar x`, `rsync -t` and `cp -p` write new content under the old mtime.
#[test]
fn an_edit_that_keeps_the_mtime_is_read_once_its_content_is_seen() {
    let product = "class Account\n  def settle_up\n    :old\n  end\nend\n";
    let helper = "class AccountTest\n  def settle_up\n    :helper\n  end\nend\n";
    for ask in [
        &["--show", "settle_up"][..],
        &["--show", "settle_up", "-l", "1"],
    ] {
        let (dir, db) = scratch("kept-mtime");
        fs::create_dir_all(dir.join("app")).unwrap();
        fs::create_dir_all(dir.join("test")).unwrap();
        let path = dir.join("app/account.rb");
        fs::write(&path, product).unwrap();
        fs::write(dir.join("test/account_test.rb"), helper).unwrap();
        git_init_commit(&dir);
        rq(&db, &dir, &["--index"]);
        let edit = |source: String| {
            let mtime = fs::metadata(&path).unwrap().modified().unwrap();
            fs::write(&path, source).unwrap();
            let file = fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(mtime).unwrap();
        };

        edit(format!("# a\n# b\n{}", product.replace(":old", ":new")));
        let (code, out, err) = rq_full(&db, &dir, ask, &NO_CHILD, None);
        assert_eq!(code, 0, "{err}");
        assert!(out.contains(":new") && !out.contains(":helper"), "{out}");
        assert!(!err.contains("changed since"), "{err}");

        // the list prints no line of the old content, and the next has the new
        edit(product.replace("settle_up", "settle_up(now)"));
        let list = ["settle_up", "-J"];
        rq_full(&db, &dir, &list, &NO_CHILD, None);
        let (_, out, _) = rq_full(&db, &dir, &list, &NO_CHILD, None);
        assert!(out.contains("def settle_up(now)"), "{out}");
    }
}

/// Searching again for an edited file rereads the index, not the live scan.
#[test]
fn show_keeps_a_live_match_when_an_indexed_one_is_searched_for_again() {
    let (dir, db) = scratch("show-live-again");
    let (repo, loose) = (dir.join("repo"), dir.join("loose"));
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&loose).unwrap();
    let settle = |class: &str| format!("class {class}\n  def settle\n    :{class}\n  end\nend\n");
    let indexed = repo.join("cart.rb");
    fs::write(&indexed, settle("Cart")).unwrap();
    git_init_commit(&repo);
    rq(&db, &repo, &["--index"]);
    fs::write(loose.join("order.rb"), settle("Order")).unwrap();

    // under its old mtime, so only reading the body tells it moved
    let mtime = fs::metadata(&indexed).unwrap().modified().unwrap();
    fs::write(&indexed, format!("# a\n# b\n{}", settle("Cart"))).unwrap();
    let file = fs::File::options().write(true).open(&indexed).unwrap();
    file.set_modified(mtime).unwrap();

    let (code, out, err) = rq_full(&db, &loose, &["--show", "settle", "-J"], &NO_CHILD, None);
    assert_eq!(code, 0, "{err}");
    let mut rows: Vec<_> = out.lines().map(json).collect();
    rows.sort_by_key(|r| r["file"].to_string());
    let read: Vec<_> = (rows.iter())
        .map(|r| (r["source"].as_str().unwrap(), r["line"].as_i64().unwrap()))
        .collect();
    assert_eq!(read, [("index", 4), ("live", 2)], "{out}");
    assert!(rows.iter().all(|r| r["total"] == 2), "{out}");
    assert!(rows[0]["body"].as_str().unwrap().contains(":Cart"), "{out}");
}

#[test]
fn a_locked_index_still_leaves_deleted_files_out() {
    let (dir, db) = scratch("locked-refresh");
    for n in 1..=4 {
        let src = format!("class C{n}\n  def settle\n    :body{n}\n  end\nend\n");
        fs::write(dir.join(format!("c{n}.rb")), src).unwrap();
    }
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    let edited = "# a\n# b\nclass C1\n  def settle\n    :body1\n  end\nend\n";
    fs::write(dir.join("c1.rb"), edited).unwrap();
    fs::remove_file(dir.join("c2.rb")).unwrap();
    let writer = rusqlite::Connection::open(&db).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();

    let (_, out, _) = rq_full(&db, &dir, &["settle", "-J", "--no-wait"], &NO_CHILD, None);
    assert!(out.contains("c1.rb") && !out.contains("c2.rb"), "{out}");
    // nor is what moves up in their place given if deleted
    fs::rename(dir.join("c3.rb"), dir.join("c3")).unwrap();
    let args = ["settle", "-J", "--no-wait", "-l", "2"];
    let (_, out, _) = rq_full(&db, &dir, &args, &NO_CHILD, None);
    let files: Vec<_> = out.lines().map(top_file).collect();
    assert_eq!(files, ["c1.rb", "c4.rb"], "{out}");
    fs::rename(dir.join("c3"), dir.join("c3.rb")).unwrap();
    // what changed can't be read in, so it isn't printed by its old lines
    let args = ["--show", "settle", "--no-wait"];
    let (_, out, err) = rq_full(&db, &dir, &args, &NO_CHILD, None);
    assert!(out.contains(":body3") && out.contains(":body4"), "{out}");
    assert!(!out.contains("c1.rb") && !out.contains("c2.rb"), "{out}");
    assert!(err.contains("c1.rb (changed"), "{err}");
}

#[test]
fn a_migration_gives_way_to_its_own_checkout_only() {
    let (dir, db) = scratch("support-across");
    let (mine, theirs) = (dir.join("mine"), dir.join("theirs"));
    fs::create_dir_all(mine.join("db/migrate")).unwrap();
    fs::create_dir_all(theirs.join("lib")).unwrap();
    let src = "class FillCarts\n  def up; end\nend\n";
    fs::write(mine.join("db/migrate/20200102030405_fill_carts.rb"), src).unwrap();
    fs::write(theirs.join("lib/fill_carts.rb"), src).unwrap();
    for repo in [&mine, &theirs] {
        git_init_commit(repo);
        rq(&db, repo, &["--index"]);
    }
    let (_, out) = rq(&db, &mine, &["FillCarts", "-a", "-J"]);
    assert!(top_file(&out).contains("db/migrate"), "{out}");
}

#[test]
fn show_says_how_many_declarations_are_folded_into_one() {
    let (dir, db) = scratch("show-folded");
    for (file, body) in [
        ("a", "  def one; end\n  def two; end\n"),
        ("b", ""),
        ("c", ""),
    ] {
        let src = format!("module Shop\n  class Cart\n{body}  end\nend\n");
        fs::write(dir.join(format!("{file}.rb")), src).unwrap();
    }
    fs::write(dir.join("order.rb"), "class Order\n  def one; end\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);

    for limit in ["0", "1"] {
        let args = ["--show", "Cart", "-l", limit];
        let (_, out, err) = rq_full(&db, &dir, &args, &[], None);
        assert!(out.contains("def two"), "{out}");
        assert!(err.contains("2 more declarations"), "{err}");
        assert!(!err.contains("not shown ("), "{err}");
    }
    let (_, _, err) = rq_full(&db, &dir, &["--show", "Order"], &[], None);
    assert_eq!(err, "");

    // a migration's own copy isn't one of them: it prints, or is left out
    fs::create_dir_all(dir.join("db/migrate")).unwrap();
    let copy = "module Shop\n  class Cart\n    :migrating\n  end\nend\n";
    fs::write(dir.join("db/migrate/20200102030405_fill_carts.rb"), copy).unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    let (_, out, err) = rq_full(&db, &dir, &["--show", "Cart"], &[], None);
    assert!(!out.contains(":migrating"), "{out}");
    assert!(
        err.contains("1 more for") && err.contains("2 more decl"),
        "{err}"
    );
    let (_, out, err) = rq_full(&db, &dir, &["--show", "Cart", "-l", "0"], &[], None);
    assert!(out.contains(":migrating"), "{out}");
    assert!(err.contains("2 more decl"), "{err}");
}

#[test]
fn show_lists_good_matches_too_long_to_print() {
    let (dir, db) = scratch("show-long");
    for class in ["Cart", "Order"] {
        let body = "    step\n".repeat(60);
        let src = format!("class {class}\n  def settle\n{body}  end\nend\n");
        fs::write(dir.join(format!("{class}.rb")), src).unwrap();
    }
    git_init_commit(&dir);

    let (code, out) = rq(&db, &dir, &["--show", "settle", "--json"]);
    assert_eq!(code, 0, "{out}");
    let rows = json(&out);
    assert_eq!(rows.as_array().unwrap().len(), 2, "{out}");
    assert!(!out.contains("\"body\""), "{out}");
    // only their length held them back, which a number typed lifts
    let (_, _, err) = rq_full(&db, &dir, &["--show", "settle"], &[], None);
    assert!(err.contains("-l N"), "{err}");
    let (_, _, err) = rq_full(&db, &dir, &["--show", "stl"], &[], None);
    assert!(err.contains("candidates") && !err.contains("-l N"), "{err}");
    // one clear match prints however long it is
    let (_, out) = rq(&db, &dir, &["--show", "Cart#settle", "--json"]);
    assert!(json(&out)["body"].as_str().unwrap().lines().count() > 60);
}

#[test]
fn show_prints_the_definition_named_in_full_over_nested_namesakes() {
    let (dir, db) = scratch("show-full-name");
    let account = |mark: &str| format!("class Account\n  def open?\n    :{mark}\n  end\nend\n");
    fs::write(dir.join("account.rb"), account("real")).unwrap();
    for outer in ["Admin", "Backfill"] {
        let src = format!("module {outer}\n{}end\n", account("nested"));
        fs::write(dir.join(format!("{outer}.rb")), src).unwrap();
    }
    fs::create_dir_all(dir.join("benchmark")).unwrap();
    fs::write(
        dir.join("benchmark/vec.rb"),
        "class Vec3\n  def bench; end\nend\n",
    )
    .unwrap();
    fs::write(
        dir.join("shapes.rb"),
        "module Shapes\n  class Vec3\n    def library; end\n  end\nend\n",
    )
    .unwrap();
    fs::write(dir.join("mpsc.rs"), "pub struct SendError(u8);\n").unwrap();
    fs::write(
        dir.join("watch.rs"),
        "pub mod error {\n    pub struct SendError(u16);\n}\n",
    )
    .unwrap();
    git_init_commit(&dir);

    for query in ["Account", "Account#open?"] {
        let (code, out, err) = rq_full(&db, &dir, &["--show", query], &[], None);
        assert_eq!(code, 0, "{out}{err}");
        assert!(out.contains(":real") && !out.contains(":nested"), "{out}");
        assert!(
            err.contains("2 more") && err.contains("another scope"),
            "{err}"
        );
    }
    // a scope typed picks its own
    let (_, out) = rq(&db, &dir, &["--show", "Admin::Account"]);
    assert!(out.contains(":nested"), "{out}");

    // a benchmark's top-level class doesn't win over the library's nested one
    let (_, out, err) = rq_full(&db, &dir, &["--show", "Vec3"], &[], None);
    assert!(out.contains("def library"), "{out}");
    assert!(
        !out.contains("def bench") && err.contains("1 more"),
        "{err}"
    );
    // unless that is where the question was asked about
    let (_, out) = rq(&db, &dir, &["--show", "Vec3", "benchmark"]);
    assert!(out.contains("def bench"), "{out}");
    let anchored = ["--show", "Vec3", "--anchor", "benchmark/vec.rb:2"];
    let (_, out) = rq(&db, &dir, &anchored);
    assert!(out.contains("def bench"), "{out}");

    // Rust's file modules aren't recorded, so neither of these is the whole name
    let (_, out) = rq(&db, &dir, &["--show", "SendError"]);
    assert!(out.contains("(u8)") && out.contains("(u16)"), "{out}");
}

#[test]
fn a_migration_ranks_below_product_code_of_the_same_name() {
    let (dir, db) = scratch("migrations");
    let migration = "db/migrate/20200102030405_archive_widget.rb";
    let reopened = "db/migrate/20200102030407_fix_totals.rb";
    let files = [
        (
            migration,
            "class ArchiveWidget\n  class Account\n    def stub; end\n  end\n  def migrate; end\nend\n",
        ),
        (
            "db/migrate/20200102030406_add_color.rb",
            "class AddColor\n  def color; end\nend\n",
        ),
        (
            "app/jobs/widgets.rb",
            "module Jobs::Nightly::Widgets\n  class ArchiveWidget\n    def product; end\n  end\nend\n",
        ),
        (
            "app/jobs/add_color_to_widgets.rb",
            "class AddColorToWidgets\n  def perform\n    1\n  end\nend\n",
        ),
        (
            "app/account.rb",
            "module Billing\n  class Account\n    def product; end\n  end\nend\n",
        ),
        (
            reopened,
            "module Billing\n  class Account\n    def stub; end\n  end\nend\n",
        ),
        (
            "shop/migrations/0001_initial.py",
            "def fill_totals():\n    return 1\n",
        ),
        (
            "shop/totals.py",
            "class Totals:\n    def fill_totals(self): pass\n",
        ),
    ];
    for (file, src) in files {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, src).unwrap();
    }
    git_init_commit(&dir);
    let first = |args: &[&str]| {
        let (_, out) = rq(&db, &dir, &[args, &["-J"]].concat());
        json(out.lines().next().unwrap())["file"]
            .as_str()
            .unwrap()
            .to_string()
    };

    assert_eq!(first(&["ArchiveWidget"]), "app/jobs/widgets.rb");
    assert_eq!(first(&["Account"]), "app/account.rb");
    assert_eq!(first(&["fill_totals"]), "shop/totals.py");
    let (_, out, err) = rq_full(&db, &dir, &["--show", "ArchiveWidget"], &[], None);
    assert!(
        out.contains("def product") && !out.contains("def migrate"),
        "{out}"
    );
    assert!(
        err.contains("1 more") && err.contains("migrations"),
        "{err}"
    );

    // named so that only the migration matches exactly
    assert_eq!(
        first(&["AddColor"]),
        "db/migrate/20200102030406_add_color.rb"
    );
    assert_eq!(first(&["ArchiveWidget::Account"]), migration);
    // asked of the migrations, or from inside one
    assert_eq!(first(&["ArchiveWidget", "db/migrate"]), migration);
    assert_eq!(first(&["Account", reopened]), reopened);
    let sibling = "db/migrate/20200102030406_add_color.rb:2";
    assert_eq!(first(&["ArchiveWidget", "--anchor", sibling]), migration);
}

#[test]
fn show_answers_each_of_several_names() {
    let (dir, db) = scratch("show-several");
    fs::write(
        dir.join("a.rb"),
        "class Widget\n  def go\n    42\n  end\n\n  def stop\n    7\n  end\nend\n",
    )
    .unwrap();
    fs::write(dir.join("b.rb"), "def stop\n  :elsewhere\nend\n").unwrap();
    git_init_commit(&dir);

    // the first question of a cold repo: indexed before any name is answered
    let (code, out, err) = rq_full(&db, &dir, &["--show", "go,nope, stop", "a.rb"], &[], None);
    assert_eq!(code, 0, "{out}{err}");
    let (go, stop) = (out.find("42").unwrap(), out.find("7\n").unwrap());
    assert!(go < stop, "in the order asked: {out}");
    assert!(!out.contains(":elsewhere"), "PATH narrows each: {out}");
    assert!(err.contains("nope"), "a miss is named: {err}");

    // one row per name, each saying which it answers
    let (code, out) = rq(&db, &dir, &["--show", "go,nope,stop", "a.rb", "-J"]);
    assert_eq!(code, 0, "{out}");
    let rows: Vec<_> = out.lines().map(json).collect();
    let asked: Vec<_> = rows.iter().map(|r| r["query"].as_str().unwrap()).collect();
    assert_eq!(asked, ["go", "nope", "stop"], "{out}");
    assert!(rows[0]["body"].as_str().unwrap().contains("42"), "{out}");
    assert_eq!(rows[1]["status"], "no_match", "{out}");
    assert!(rows[2]["body"].as_str().unwrap().contains('7'), "{out}");

    // a leading kind covers every name
    let (_, out) = rq(&db, &dir, &["--show", "class", "Widget,go", "-J"]);
    let rows: Vec<_> = out.lines().map(json).collect();
    assert_eq!(rows[0]["kind"], "class", "{out}");
    assert_eq!(rows[1]["status"], "no_match", "{out}");

    let (code, _) = rq(&db, &dir, &["--show", "nope,nada"]);
    assert_eq!(code, 1, "nothing found");
    // one document can't frame several answers, as for a batch
    let (code, out) = rq(&db, &dir, &["--show", "go,stop", "--json"]);
    assert_eq!((code, json(&out)["kind"].as_str()), (64, Some("usage")));
    assert!(out.contains("--ndjson"), "{out}");
}

#[test]
fn a_leading_kind_keyword_filters_like_dash_k() {
    // `rq class Widget` and `rq method go` scope by kind without needing -k, and
    // without quoting. A same-named symbol of another kind is filtered out.
    let (dir, db) = scratch("kindkw");
    fs::write(
        dir.join("a.rb"),
        "SIZE = 5\nclass Widget\n  def go; end\nend\nmodule Widget\nend\n",
    )
    .unwrap();
    rq(&db, &dir, &["--index"]);

    // unquoted keyword restricts to the class, dropping the module of the same name
    let (code, out) = rq(&db, &dir, &["class", "Widget", "--ndjson"]);
    assert_eq!(code, 0, "keyword search failed: {out}");
    assert!(out.contains("\"kind\":\"class\""), "class kept: {out}");
    assert!(
        !out.contains("\"kind\":\"module\""),
        "module filtered: {out}"
    );

    // the method keyword finds the def; equivalent to -k method
    let (code, out) = rq(&db, &dir, &["method", "go", "--ndjson"]);
    assert_eq!(code, 0, "method keyword failed: {out}");
    assert!(out.contains("\"kind\":\"method\""), "method found: {out}");

    // constants are indexed and reachable via the keyword form too
    let (code, out) = rq(&db, &dir, &["constant", "SIZE", "--ndjson"]);
    assert_eq!(code, 0, "constant keyword failed: {out}");
    assert!(
        out.contains("\"kind\":\"constant\""),
        "constant found: {out}"
    );
}

#[test]
fn any_word_for_a_callable_finds_methods_and_functions() {
    let (dir, db) = scratch("defkw");
    fs::write(
        dir.join("a.py"),
        "class run:\n    pass\n\nclass Widget:\n    def run(self):\n        return 1\n",
    )
    .unwrap();
    fs::write(
        dir.join("b.go"),
        "package b\n\nfunc run() {}\n\nfunc def() {}\n\nfunc (w Widget) Go() {}\n",
    )
    .unwrap();
    fs::create_dir(dir.join("lib")).unwrap();
    fs::write(dir.join("lib/c.py"), "def func():\n    return 2\n").unwrap();
    rq(&db, &dir, &["--index"]);

    let kinds = |args: &[&str]| -> Vec<String> {
        let (code, out) = rq(&db, &dir, &[args, &["-J"]].concat());
        assert_eq!(code, 0, "{args:?}: {out}");
        let mut kinds: Vec<_> = out
            .lines()
            .map(|l| json(l)["kind"].as_str().unwrap().to_string())
            .collect();
        kinds.sort();
        kinds
    };
    for args in [
        &["def", "run"][..],
        &["func", "run"],
        &["fn", "run"],
        &["function", "run"],
        &["method", "run"],
        &["def run"],
        &["run", "-k", "def"],
        &["run", "-k", "enum,func"],
        &["run", "-k", "m"],
        &["run", "-k", "f"],
    ] {
        assert_eq!(kinds(args), ["function", "method"], "{args:?}");
    }
    assert_eq!(kinds(&["def", "run", "a.py"]), ["method"], "PATH narrows");

    // alone, or with a -k, the word is a name; with a word after it, a kind
    for (args, name) in [
        (&["def"][..], "def"),
        (&["func"], "func"),
        (&["func", "lib", "-k", "fn"], "func"),
        (&["func", "-p", "lib"], "func"),
    ] {
        let (code, out) = rq(&db, &dir, &[args, &["-J"]].concat());
        assert_eq!(code, 0, "{args:?}: {out}");
        assert_eq!(json(out.lines().next().unwrap())["name"], name, "{args:?}");
    }
    for word in ["fn", "func"] {
        let (code, out) = rq(&db, &dir, &[word, "lib", "-J"]);
        assert_eq!(code, 1, "no function is named lib: {out}");
    }

    let (code, out) = rq(&db, &dir, &["--show", "def", "Widget.run"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("return 1"), "{out}");
}

#[test]
fn a_search_does_not_leak_another_indexed_repo() {
    // two repos in one index; a query from inside repo A must never surface repo
    // B's definitions — the reported leak. `--all-repos` opts back into both.
    let (dir_a, db) = scratch("repo-a");
    let dir_b = Scratch::new("e2e-repo-b");
    fs::write(dir_a.join("a.rb"), "class Alpha\nend\n").unwrap();
    fs::write(dir_b.join("b.rb"), "class Gadget\nend\n").unwrap();
    rq(&db, &dir_a, &["--index"]);
    rq(&db, &dir_b, &["--index"]);

    // Gadget lives only in repo B; from repo A it's a definitive miss, not B's hit
    let (code, out) = rq(&db, &dir_a, &["Gadget", "--ndjson"]);
    assert_ne!(code, 0, "no Gadget in repo A — should miss");
    assert!(!out.contains("b.rb"), "must not leak repo B: {out}");
    assert!(
        out.contains("\"status\":\"no_match\""),
        "reports no_match: {out}"
    );

    // --all-repos opts into the cross-repo search and finds it
    let (code, out) = rq(&db, &dir_a, &["Gadget", "--all-repos", "--ndjson"]);
    assert_eq!(code, 0, "--all-repos should find Gadget in repo B: {out}");
    assert!(out.contains("b.rb"), "cross-repo hit surfaces: {out}");

    // -a is the short form of the same flag
    let (code, out) = rq(&db, &dir_a, &["Gadget", "-a", "--ndjson"]);
    assert_eq!(code, 0, "-a should find Gadget in repo B: {out}");
    assert!(out.contains("b.rb"), "cross-repo hit surfaces: {out}");
}

#[test]
fn a_repo_with_no_commits_is_a_repo_like_any_other() {
    // An unborn HEAD (`git init`, files not yet committed) must not read as
    // "no repo": its first query is scoped to it, not to every indexed repo,
    // and once indexed it settles like a committed repo instead of reindexing
    // (and calling every miss provisional) on each search.
    let (dir_a, db) = scratch("unborn-a");
    let dir_b = Scratch::new("e2e-unborn-b");
    fs::write(dir_b.join("b.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&dir_b);
    rq(&db, &dir_b, &["--index"]);
    fs::write(dir_a.join("a.rb"), "class Gadget\nend\n").unwrap();
    git_init(&dir_a);

    let (code, out) = rq(&db, &dir_a, &["Widget", "--json"]);
    assert_ne!(code, 0, "no Widget here — the first query must miss: {out}");
    assert!(!out.contains("b.rb"), "must not leak the other repo: {out}");

    let (code, out) = rq(&db, &dir_a, &["Gadget", "--json"]);
    assert_eq!(code, 0, "its own untracked file is indexed: {out}");
    let root = dir_a.canonicalize().unwrap();
    assert!(out.contains(&*root.to_string_lossy()), "{out}");
    assert!(
        !warmed(&db, &dir_a),
        "an indexed, unchanged unborn repo does not re-warm"
    );
}

#[test]
fn structured_results_name_the_checkout_root_their_file_is_relative_to() {
    // Each result carries its own `root`: `--all-repos` spans checkouts, so a
    // caller can't assume the cwd's repo is the one `file` is relative to.
    let (dir_a, db) = scratch("root-a");
    let dir_b = Scratch::new("e2e-root-b");
    fs::create_dir_all(dir_b.join("lib")).unwrap();
    fs::write(dir_a.join("a.rb"), "class Widget\nend\n").unwrap();
    fs::write(dir_b.join("lib/b.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&dir_a);
    git_init_commit(&dir_b);
    rq(&db, &dir_a, &["--index"]);
    rq(&db, &dir_b, &["--index"]);
    let root_of = |d: &Path| d.canonicalize().unwrap().to_string_lossy().into_owned();
    let expect = |file: &str| {
        if file == "a.rb" {
            root_of(&dir_a)
        } else {
            root_of(&dir_b)
        }
    };

    let (code, out) = rq(&db, &dir_a, &["Widget", "--all-repos", "--json"]);
    assert_eq!(code, 0, "hit: {out}");
    let rows: Vec<serde_json::Value> = serde_json::from_str(&out).expect("json array");
    assert_eq!(rows.len(), 2, "both repos: {out}");
    for row in &rows {
        let file = row["file"].as_str().unwrap();
        assert_eq!(row["root"].as_str(), Some(expect(file).as_str()), "{out}");
    }

    // ndjson carries the same field, from a subdirectory of the other repo too
    let (code, out) = rq(&db, &dir_b.join("lib"), &["Widget", "-a", "--ndjson"]);
    assert_eq!(code, 0, "hit: {out}");
    for line in out.lines() {
        let row: serde_json::Value = serde_json::from_str(line).expect("ndjson line");
        let file = row["file"].as_str().unwrap();
        assert_eq!(row["root"].as_str(), Some(expect(file).as_str()), "{out}");
    }

    // an outline names its root as well
    let (code, out) = rq(&db, &dir_b.join("lib"), &["--symbols", "b.rb", "--ndjson"]);
    assert_eq!(code, 0, "outline: {out}");
    let row: serde_json::Value = serde_json::from_str(first_line(&out)).expect("ndjson");
    assert_eq!(row["file"], "lib/b.rb");
    assert_eq!(row["root"].as_str(), Some(root_of(&dir_b).as_str()));
}

#[test]
fn another_repos_exact_match_does_not_hide_a_fuzzy_one_here() {
    // Repo B defines `wdgt` exactly; repo A only has `Widget`, an abbreviation
    // match. Searching from A must still find Widget — B's exact hit is out of
    // scope, so it can't be what lets recall skip the fuzzy layers.
    let (dir_a, db) = scratch("fuzzy-a");
    let dir_b = Scratch::new("e2e-fuzzy-b");
    fs::write(dir_a.join("a.rb"), "class Widget\nend\n").unwrap();
    fs::write(dir_b.join("b.rb"), "def wdgt\nend\n").unwrap();
    rq(&db, &dir_a, &["--index"]);
    rq(&db, &dir_b, &["--index"]);

    let (code, out) = rq(&db, &dir_a, &["wdgt", "--ndjson"]);
    assert_eq!(code, 0, "Widget in repo A should answer `wdgt`: {out}");
    assert!(out.contains("a.rb"), "finds this repo's Widget: {out}");
    assert!(!out.contains("b.rb"), "must not leak repo B: {out}");
}

#[test]
fn a_clean_complete_repo_does_not_re_warm_on_search() {
    // a fully-indexed, clean git repo is provably unchanged (HEAD matches, no
    // dirty files), so a search must skip the background warm entirely rather
    // than re-walk the whole tree per query — at any size
    let (dir, db) = scratch("nowarm");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);

    assert!(!warmed(&db, &dir), "clean complete repo should not re-warm");
}

#[test]
fn a_tracked_edit_warms_but_a_new_untracked_file_does_not() {
    // the dirty check skips the untracked-file scan for speed: a tracked edit
    // still triggers a warm (so the change is picked up), but a brand-new
    // untracked file is the accepted tradeoff — not seen until committed/indexed
    let (dir, db) = scratch("dirty-check");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    fs::write(dir.join("c.rb"), "class Gizmo\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);

    fs::write(dir.join("c.rb"), "class Gizmo\n  def go; end\nend\n").unwrap();
    assert!(warmed(&db, &dir), "tracked edit triggers a warm");

    // restore the tracked file to its committed content (tree clean again) —
    // itself a change the index has to take in — then add an untracked file,
    // which the cheaper check intentionally ignores
    fs::write(dir.join("c.rb"), "class Gizmo\nend\n").unwrap();
    assert!(warmed(&db, &dir), "the restore is reindexed");
    fs::write(dir.join("b.rb"), "class Gadget\nend\n").unwrap();
    assert!(
        !warmed(&db, &dir),
        "a new untracked file does not trigger a warm (accepted tradeoff)"
    );
}

#[test]
fn two_clones_of_one_repo_each_read_their_own_files() {
    // Two checkouts share one identity (same remote), so one set of rows. A
    // search from either must revalidate and read source from *that* checkout
    // — not whichever was recorded first or last.
    let (dir_a, db) = scratch("clone-a");
    let dir_b = Scratch::new("e2e-clone-b");
    for (dir, tag) in [(&dir_a, "a"), (&dir_b, "b")] {
        fs::write(dir.join("w.rb"), format!("class Widget # {tag}\nend\n")).unwrap();
        git_init_commit(dir);
        let _ = git_cmd(dir)
            .args([
                "remote",
                "add",
                "origin",
                "https://github.com/acme/widgets.git",
            ])
            .output();
    }
    rq(&db, &dir_a, &["--index"]);
    rq(&db, &dir_b, &["--index"]);

    for (dir, tag) in [(&dir_a, "a"), (&dir_b, "b"), (&dir_a, "a")] {
        let (code, out) = rq(&db, dir, &["Widget", "--ndjson"]);
        assert_eq!(code, 0, "hit: {out}");
        assert!(
            out.contains(&format!("\"signature\":\"class Widget # {tag}\"")),
            "clone {tag} reads its own source: {out}"
        );
    }
}

#[test]
fn a_hit_leaves_the_worktree_check_to_the_warm_child() {
    // A hit on a complete repo must not wait on `git status`: it hands the
    // check to `rq --warm`, which bows out when nothing moved and sweeps when
    // something did.
    let (dir, db) = scratch("warm-child");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    fs::write(dir.join("c.rb"), "class Gizmo\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);

    let warm = |dir: &Path| {
        let out = rq_cmd(&db, dir)
            .env_remove("RQ_WARM_DETACH")
            .args(["-v", "--warm"])
            .output()
            .expect("run rq --warm");
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let idle = warm(&dir);
    assert!(idle.contains("nothing to do"), "clean: {idle}");
    assert!(
        !idle.contains("(budget"),
        "clean repo must not sweep: {idle}"
    );

    fs::write(dir.join("c.rb"), "class Gizmo\n  def go; end\nend\n").unwrap();
    let busy = warm(&dir);
    assert!(busy.contains("(budget"), "an edit is swept: {busy}");

    // last: the child this hit spawns holds the single-flight lock a while
    let hit = rq_cmd(&db, &dir)
        .env_remove("RQ_WARM_DETACH")
        .args(["Widget", "--profile", "--json"])
        .output()
        .expect("run rq");
    let profile = String::from_utf8_lossy(&hit.stderr);
    assert!(hit.status.success(), "hit: {profile}");
    assert!(
        !profile.contains("worktree changed?") && !profile.contains("staleness"),
        "a hit must not run the check itself: {profile}"
    );
}

/// Run a `-v` hit with detach on (and optional extra env), and report whether
/// it spawned the detached warm child — waiting for the child, so its git
/// calls are done before the test touches the repo again.
fn spawned_warm(db: &Path, cwd: &Path, env: &[(&str, &str)]) -> bool {
    let out = rq_cmd(db, cwd)
        .args(["-v", "Widget"])
        .env("RQ_WARM_DETACH", "wait")
        .envs(env.iter().copied())
        .output()
        .expect("run rq");
    assert!(out.status.success(), "a hit");
    String::from_utf8_lossy(&out.stderr).contains("background warm (detached)")
}

/// A detached warm outlives its search, and may start after the store's
/// directory is removed (a test's temp dir, a cleared cache): it warms the
/// store its search opened, and never lays down a new one.
#[test]
fn a_warm_child_never_recreates_a_removed_store() {
    let (dir, _) = scratch("warm-gone");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    let gone = dir.join("removed");
    let db = gone.join("rq.db");
    let out = rq_cmd(&db, &dir)
        .env_remove("RQ_WARM_DETACH")
        .arg("--warm")
        .output()
        .expect("run rq --warm");
    assert!(!out.status.success(), "nothing to warm");
    assert!(!gone.try_exists().unwrap(), "no new store");
}

/// Run `rq --warm` to completion, as the detached child would.
fn warm_now(db: &Path, cwd: &Path) {
    rq_cmd(db, cwd)
        .env_remove("RQ_WARM_DETACH")
        .arg("--warm")
        .output()
        .expect("run rq --warm");
}

#[test]
fn a_hit_skips_the_warm_spawn_once_a_warm_found_nothing_moved() {
    let (dir, db) = scratch("warm-verified");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);

    warm_now(&db, &dir);
    assert!(!spawned_warm(&db, &dir, &[]), "verified clean: no spawn");
    assert!(!spawned_warm(&db, &dir, &[]), "and again, back to back");

    // last: the child this hit spawns may outlive the test
    assert!(
        spawned_warm(&db, &dir, &[("RQ_WARM_RECHECK_MS", "0")]),
        "an expired verdict spawns"
    );
}

#[test]
fn outside_git_a_miss_that_found_nothing_moved_spares_hits_the_spawn() {
    // every check outside git walks the tree; a fresh verdict is reused
    let (dir, db) = scratch("warm-verified-nongit");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);
    let (code, _) = rq(&db, &dir, &["Nosuch"]);
    assert_eq!(code, 1);
    assert!(
        !spawned_warm(&db, &dir, &[]),
        "verified by the miss: no spawn"
    );
    assert!(
        spawned_warm(&db, &dir, &[("RQ_WARM_RECHECK_MS", "0")]),
        "an expired verdict spawns"
    );
}

#[test]
fn staging_or_committing_voids_the_verdict_but_a_bare_edit_waits() {
    let (dir, db) = scratch("warm-moved");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    fs::write(dir.join("c.rb"), "class Gizmo\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    warm_now(&db, &dir);

    // An unstaged edit touches nothing in .git, so only the window catches it.
    fs::write(dir.join("c.rb"), "class Gizmo\n  def go; end\nend\n").unwrap();
    assert!(
        !spawned_warm(&db, &dir, &[]),
        "a bare edit waits out the recheck window"
    );

    let _ = git_cmd(&dir).args(["add", "c.rb"]).output();
    assert!(spawned_warm(&db, &dir, &[]), "staging spawns");

    git_init_commit(&dir);
    assert!(spawned_warm(&db, &dir, &[]), "a commit spawns");
}

#[test]
fn a_dirty_tree_whose_edits_are_indexed_reads_as_unchanged() {
    // Dirty is not the same as stale: once the edit has been indexed, a search
    // must neither re-warm on every query nor call a miss "still warming".
    let (dir, db) = scratch("dirty-indexed");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    fs::write(dir.join("c.rb"), "class Gizmo\nend\n").unwrap();
    fs::write(dir.join("README.md"), "docs\n").unwrap();
    git_init_commit(&dir);
    fs::write(dir.join("c.rb"), "class Gizmo\n  def go; end\nend\n").unwrap();
    fs::write(dir.join("README.md"), "edited docs\n").unwrap();
    rq(&db, &dir, &["--index"]);

    assert!(
        !warmed(&db, &dir),
        "an indexed edit (and a non-source one) must not re-warm"
    );
    let miss = rq_cmd(&db, &dir)
        .env_remove("RQ_WARM_DETACH")
        .args(["Nonexistent"])
        .output()
        .expect("run rq");
    assert_eq!(
        miss.status.code(),
        Some(1),
        "a definitive miss, not warming"
    );

    // a further edit is still seen
    fs::write(dir.join("c.rb"), "class Gizmo\n  def stop; end\nend\n").unwrap();
    assert!(warmed(&db, &dir), "a new edit still warms");
}

fn git_checkout_file(dir: &Path, file: &str) {
    let _ = git_cmd(dir).args(["checkout", "--", file]).output();
}

/// Symbols the index holds for the repo, per `--status`.
fn indexed_symbols(db: &Path, dir: &Path) -> i64 {
    let (_, out) = rq(db, dir, &["--status", "--json"]);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&out).expect("status json");
    rows[0]["symbols"].as_i64().expect("symbols")
}

#[test]
fn a_discarded_edit_is_reindexed() {
    // `git checkout -- f` leaves the tree clean, so `git status` no longer
    // names f — yet the index still holds the edit. The staleness check has to
    // remember which files it took in as edits, or the edit's symbols linger
    // until something else happens to reindex f.
    let (dir, db) = scratch("discarded-edit");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    fs::write(dir.join("c.rb"), "class Gizmo\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    let clean = indexed_symbols(&db, &dir);

    fs::write(dir.join("c.rb"), "class Gizmo\n  def spin; end\nend\n").unwrap();
    // the query that notices the edit says "retry" and leaves the reindex to
    // the warm child; the retry answers from it
    let (code, out) = rq(&db, &dir, &["spin", "--ndjson"]);
    assert_eq!(code, 2, "the edit is pending: {out}");
    let (code, out) = rq(&db, &dir, &["spin", "--ndjson"]);
    assert_eq!(code, 0, "and found on the retry: {out}");
    assert_eq!(indexed_symbols(&db, &dir), clean + 1);

    git_checkout_file(&dir, "c.rb");
    assert!(warmed(&db, &dir), "the discard is seen as a change");
    assert_eq!(
        indexed_symbols(&db, &dir),
        clean,
        "the edit's symbol is gone"
    );
    let (code, out) = rq(&db, &dir, &["spin", "--ndjson"]);
    assert_ne!(code, 0, "no longer found: {out}");
}

#[test]
fn a_tracked_file_deleted_without_git_rm_is_forgotten() {
    let (dir, db) = scratch("unstaged-delete");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    fs::write(dir.join("doomed.rb"), "class Doomed\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    fs::remove_file(dir.join("doomed.rb")).unwrap();

    let prod = [("RQ_WARM_DETACH", "wait")];
    let (code, out, _) = rq_full(&db, &dir, &["Nosuch", "--json"], &prod, None);
    assert_eq!(code, 2, "the delete is pending work: {out}");
    // the child forgot it: a miss is a miss again, and the file no hit
    for query in ["Nosuch", "Doomed"] {
        let (code, out, _) = rq_full(&db, &dir, &[query, "--json"], &prod, None);
        assert_eq!(code, 1, "{query}: {out}");
    }
}

#[test]
fn a_file_deleted_without_git_rm_on_a_feature_branch_is_forgotten() {
    // `git diff HEAD` names the delete, so it's a branch (active) file too
    let (dir, db) = scratch("unstaged-delete-feature");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    fs::write(dir.join("doomed.rb"), "class Doomed\nend\n").unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    git_init_commit(&dir);
    git(&dir, &["checkout", "-qb", "feature"]);
    fs::write(dir.join("feat.rb"), "class Feat\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    fs::remove_file(dir.join("doomed.rb")).unwrap();

    let prod = [("RQ_WARM_DETACH", "wait")];
    let (code, out, _) = rq_full(&db, &dir, &["Nosuch", "--json"], &prod, None);
    assert_eq!(code, 2, "the delete is pending work: {out}");
    for query in ["Nosuch", "Doomed"] {
        let (code, out, _) = rq_full(&db, &dir, &[query, "--json"], &prod, None);
        assert_eq!(code, 1, "{query}: {out}");
    }
}

#[test]
fn a_file_a_branch_switch_deleted_is_not_a_hit() {
    let (dir, db) = scratch("switched-away");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&dir);
    let git = |args: &[&str]| {
        let out = git_cmd(&dir)
            .args(["-c", "user.email=t@e.st", "-c", "user.name=test"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
    };
    let trunk = String::from_utf8(
        git_cmd(&dir)
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    git(&["checkout", "-qb", "feature"]);
    fs::write(
        dir.join("b.rb"),
        "class Branchy\n  def branch_only; end\nend\n",
    )
    .unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "feature"]);
    rq(&db, &dir, &["--index"]);
    git(&["checkout", "-q", trunk.trim()]);

    let (code, out) = rq(&db, &dir, &["branch_only", "--ndjson"]);
    assert_ne!(code, 0, "b.rb is gone with the branch: {out}");
}

#[test]
fn a_discarded_deletion_is_found_again() {
    // The costly direction: an edit removed a method, the index took that in,
    // and discarding it brings the method back. Until reindexed, a search for
    // it is a confident "no match" (exit 1) for a symbol that is right there.
    let (dir, db) = scratch("discarded-deletion");
    fs::write(dir.join("c.rb"), "class Gizmo\n  def spin; end\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);

    fs::write(dir.join("c.rb"), "class Gizmo\nend\n").unwrap();
    rq(&db, &dir, &["spin"]); // revalidates c.rb: the method is gone
    let (code, _) = rq(&db, &dir, &["spin"]);
    assert_ne!(code, 0, "the deletion is indexed");

    git_checkout_file(&dir, "c.rb");
    rq(&db, &dir, &["spin"]); // notices the discard and reindexes
    let (code, out) = rq(&db, &dir, &["spin", "--ndjson"]);
    assert_eq!(code, 0, "the restored method is found: {out}");
}

/// Three `save`s; unanchored, the tie falls to path order and Gadget's leads.
fn three_saves(label: &str) -> (Scratch, PathBuf) {
    let (dir, db) = scratch(label);
    fs::create_dir_all(dir.join("app/models")).unwrap();
    fs::create_dir_all(dir.join("lib")).unwrap();
    let class = |name: &str, extra: &str| {
        format!("class {name}\n  def save\n  end\n  def persist\n    save{extra}\n  end\nend\n")
    };
    fs::write(dir.join("app/models/widget.rb"), class("Widget", "")).unwrap();
    fs::write(dir.join("app/models/gadget.rb"), class("Gadget", "")).unwrap();
    fs::write(dir.join("lib/aaa.rb"), class("Aaa", "")).unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    (dir, db)
}

fn top_file(ndjson: &str) -> String {
    let row: serde_json::Value = serde_json::from_str(first_line(ndjson)).expect("ndjson");
    row["file"].as_str().unwrap_or_default().to_string()
}

#[test]
fn an_anchor_ranks_definitions_its_language_can_reach_first() {
    let (dir, db) = scratch("anchor-lang");
    for (file, src) in [
        ("crates/core/src/range.rs", "pub fn range() {}\n"),
        ("web/lib/util/range.js", "export function range() {}\n"),
        (
            "web/app/page.tsx",
            "import { range } from '../lib/util/range'\n",
        ),
    ] {
        fs::create_dir_all(dir.join(file).parent().unwrap()).unwrap();
        fs::write(dir.join(file), src).unwrap();
    }
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);

    let (_, plain) = rq(&db, &dir, &["range", "--ndjson"]);
    assert_eq!(top_file(&plain), "crates/core/src/range.rs", "{plain}");
    assert!(!plain.contains("reachable"), "{plain}");

    // a TSX file reaches JavaScript; the Rust one stays in the list
    let (code, out) = rq(
        &db,
        &dir,
        &["range", "--anchor", "web/app/page.tsx:1", "--explain"],
    );
    assert_eq!(code, 0, "{out}");
    assert!(
        first_line(&out).starts_with("web/lib/util/range.js"),
        "{out}"
    );
    assert!(out.contains("reachable 400"), "{out}");
    assert!(out.contains("crates/core/src/range.rs"), "{out}");
}

#[test]
fn an_anchor_ranks_the_definition_its_file_imports_first() {
    let (dir, db) = scratch("anchor-import");
    for (file, src) in [
        ("package.json", r#"{"workspaces": ["packages/*"]}"#),
        (
            "packages/ui/package.json",
            r#"{"name": "@acme/ui", "main": "dist/index.js"}"#,
        ),
        (
            "packages/ui/src/index.ts",
            "export { Widget } from './widget'\n",
        ),
        ("packages/ui/src/widget.ts", "export function Widget() {}\n"),
        ("app/widget.ts", "export function Widget() {}\n"),
        ("app/page.tsx", "import { Widget } from '@acme/ui'\n"),
        ("app/other.tsx", "export const other = 1\n"),
    ] {
        fs::create_dir_all(dir.join(file).parent().unwrap()).unwrap();
        fs::write(dir.join(file), src).unwrap();
    }
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);

    // from a file that imports nothing, the neighbour wins on proximity
    let (_, near) = rq(
        &db,
        &dir,
        &["Widget", "--anchor", "app/other.tsx:1", "--ndjson"],
    );
    assert_eq!(top_file(&near), "app/widget.ts", "{near}");
    assert!(!near.contains("imported"), "{near}");

    // the import, through the package's entry and its barrel, names the other
    let (code, out) = rq(
        &db,
        &dir,
        &["Widget", "--anchor", "app/page.tsx:1", "--explain"],
    );
    assert_eq!(code, 0, "{out}");
    assert!(
        first_line(&out).starts_with("packages/ui/src/widget.ts"),
        "{out}"
    );
    assert!(out.contains("imported 450"), "{out}");
    assert!(
        out.contains("app/widget.ts"),
        "a boost, not a filter: {out}"
    );
}

/// Import shapes whose truth is set by hand, not by the resolver's own probing
/// rules (the anchored recall sets derive theirs that way, so can't see these).
/// Each wrong answer sits beside the anchor, so only a correct resolution wins.
#[test]
fn an_anchor_resolves_imports_by_the_languages_rules() {
    let (dir, db) = scratch("anchor-import-truth");
    let stars: String = (0..40)
        .map(|i| format!("export * from './m{i}'\n"))
        .chain(std::iter::once("export * from './target'\n".to_string()))
        .collect();
    let mut files: Vec<(String, String)> = [
        (
            "package.json",
            r#"{"name": "root", "workspaces": ["packages/*", "!packages/ignored"]}"#,
        ),
        ("pnpm-workspace.yaml", "packages: ['tools/*'] # tools too\n"),
        // a renamed re-export doesn't export the name; the star beside it does
        (
            "ui/index.ts",
            "export { Button as LegacyButton } from './legacy/Button'\n\
             export * from './current/Button'\n",
        ),
        ("ui/legacy/Button.tsx", "export function Button() {}\n"),
        ("ui/current/Button.tsx", "export function Button() {}\n"),
        ("app/page.tsx", "import { Button } from '../ui'\n\nButton()\n"),
        // an alias binds another name; the unaliased import is the one used
        (
            "app/alias.ts",
            "import { Widget as OldWidget } from './legacy/widget'\n\
             import { Widget } from '../modern/widget'\n\n\
             new Widget()\n",
        ),
        ("app/legacy/widget.ts", "export class Widget {}\n"),
        ("modern/widget.ts", "export class Widget {}\n"),
        // a same-name wrapper: the import it wraps isn't the one asked about
        (
            "app/wrap.tsx",
            "import { Card } from '../lib/components/Card'\n\nCard()\n",
        ),
        (
            "lib/components/Card.tsx",
            "import { Card as BaseCard } from '../../app/base/card'\n\n\
             export function Card() { return BaseCard() }\n",
        ),
        ("app/base/card.tsx", "export function Card() {}\n"),
        // a declaration beside its implementation: the implementation first
        (
            "packages/fmt/package.json",
            r#"{"name": "fmt", "main": "index.js", "types": "index.d.ts"}"#,
        ),
        (
            "packages/fmt/index.js",
            "function formatDate() {}\nmodule.exports = { formatDate }\n",
        ),
        (
            "packages/fmt/index.d.ts",
            "export declare function formatDate(): string\n",
        ),
        (
            "app/main.js",
            "const { formatDate } = require('fmt')\n\nformatDate()\n",
        ),
        ("app/legacy.js", "export function formatDate() {}\n"),
        (
            "lib/loader.js",
            "function parseThing() {}\nmodule.exports = { parseThing }\n",
        ),
        (
            "lib/loader.d.ts",
            "export declare function parseThing(): void\n",
        ),
        (
            "app/usejs.js",
            "const { parseThing } = require('../lib/loader')\n\nparseThing()\n",
        ),
        ("app/parse.js", "export function parseThing() {}\n"),
        // `myns.load` doesn't spell `ns.load`
        (
            "app/ns.ts",
            "import * as ns from './nsmod'\nimport * as myns from '../lib/other'\n\nmyns.load()\n",
        ),
        ("app/nsmod.ts", "export function load() {}\n"),
        ("lib/other.ts", "export function load() {}\n"),
        // `exports`: the longest matching pattern wins, and null excludes
        (
            "packages/ui/package.json",
            r#"{"name": "@acme/ui", "exports": {"./*": "./src/flat/*.ts", "./sub/*": "./src/deep/*.ts", "./internal": null}}"#,
        ),
        ("packages/ui/src/deep/btn.ts", "export function Btn() {}\n"),
        ("packages/ui/src/flat/sub/btn.ts", "export function Btn() {}\n"),
        ("app/btn.ts", "import { Btn } from '@acme/ui/sub/btn'\n\nBtn()\n"),
        ("packages/ui/internal.ts", "export function Secret() {}\n"),
        ("app/secret.ts", "export function Secret() {}\n"),
        (
            "app/internal.ts",
            "import { Secret } from '@acme/ui/internal'\n\nSecret()\n",
        ),
        // a workspace's negated pattern, and pnpm's inline list
        ("packages/ignored/package.json", r#"{"name": "ign"}"#),
        ("packages/ignored/index.ts", "export function Ign() {}\n"),
        ("app/ign.ts", "export function Ign() {}\n"),
        ("app/ignored.ts", "import { Ign } from 'ign'\n\nIgn()\n"),
        (
            "tools/cli/package.json",
            r#"{"name": "cli", "main": "src/main.ts"}"#,
        ),
        ("tools/cli/src/main.ts", "export function run() {}\n"),
        ("app/run.ts", "export function run() {}\n"),
        ("app/cli.ts", "import { run } from 'cli'\n\nrun()\n"),
        // a default import follows the default export, not its local name
        ("lib/comp/index.ts", "export { default } from './Panel'\n"),
        ("lib/comp/Panel.ts", "export default function Panel() {}\n"),
        ("app/panel.ts", "export function Panel() {}\n"),
        (
            "app/dflt.ts",
            "import Panel from '../lib/comp'\n\nPanel()\n",
        ),
        ("lib/gbar.ts", "export { Gizmo as default } from './gizmo'\n"),
        ("lib/gizmo.ts", "export function Gizmo() {}\n"),
        ("app/gizmo.ts", "export function Gizmo() {}\n"),
        ("app/gz.ts", "import Gizmo from '../lib/gbar'\n\nGizmo()\n"),
        // `export * as ns` is followed to the member the line spells
        ("lib/nsbar.ts", "export * as tools from './nsx'\n"),
        ("lib/nsx.ts", "export function frob() {}\n"),
        ("app/frob.ts", "export function frob() {}\n"),
        (
            "app/nsre.ts",
            "import { tools } from '../lib/nsbar'\n\ntools.frob()\n",
        ),
        // a barrel of many stars still reaches the one defining the name
        ("lib/stars/target.js", "export function Target() {}\n"),
        ("app/target.js", "export function Target() {}\n"),
        (
            "app/stars.js",
            "import { Target } from '../lib/stars'\n\nTarget()\n",
        ),
    ]
    .into_iter()
    .map(|(f, s)| (f.to_string(), s.to_string()))
    .collect();
    files.push(("lib/stars/index.js".into(), stars));
    // past a large module's first code, a name holding "from" doesn't end the import
    let filler = format!("// {}\n", "x".repeat(76)).repeat(250);
    files.extend([
        (
            "app/late.ts".to_string(),
            format!(
                "export function early() {{}}\n{filler}import {{\n  fromThing,\n  lateTarget,\n}} from '../lib/fr'\n\nlateTarget()\n"
            ),
        ),
        (
            "lib/fr.ts".into(),
            "export function fromThing() {}\nexport function lateTarget() {}\n".into(),
        ),
        (
            "app/lateTarget.ts".into(),
            "export function lateTarget() {}\n".into(),
        ),
    ]);
    // an import the 16 KB header cap cuts in two is read to its end
    let singles: String = (0..480)
        .map(|i| format!("import {{ One{i:03} }} from '../lib/one'\n"))
        .collect();
    let list: String = (0..200).map(|i| format!("  Two{i:03},\n")).collect();
    files.extend([
        (
            "app/straddle.ts".to_string(),
            format!("{singles}import {{\n{list}}} from '../lib/two'\n\nTwo199()\n"),
        ),
        ("lib/two.ts".into(), "export function Two199() {}\n".into()),
        (
            "app/Two199.ts".into(),
            "export function Two199() {}\n".into(),
        ),
    ]);
    // an `import` at column 0 in a large file's template literal is text
    files.extend([
        (
            "app/gen.ts".to_string(),
            format!(
                "import {{ Gadget }} from '../real/gadget'\n\nexport function gen() {{\n  return `\n{filler}import {{ Gadget }} from './gadget'\n`\n}}\n\nGadget()\n"
            ),
        ),
        ("real/gadget.ts".into(), "export function Gadget() {}\n".into()),
        ("app/gadget.ts".into(), "export function Gadget() {}\n".into()),
    ]);
    // a backtick parity can't place, or a header cut inside a template, hides no import
    files.extend([
        (
            "app/rx.ts".to_string(),
            format!(
                "export function f() {{}}\nconst RE = /`/g\n{filler}import {{ Sprocket }} from '../lib/sprocket'\n\nSprocket()\n"
            ),
        ),
        (
            "app/schema.ts".to_string(),
            format!(
                "const typeDefs = gql`\n{}`\nexport function f() {{}}\nimport {{ Cog }} from '../lib/cog'\n\nCog()\n",
                "  type Widget { id: ID }\n".repeat(800)
            ),
        ),
        (
            "lib/sprocket.ts".into(),
            "export function Sprocket() {}\n".into(),
        ),
        (
            "app/Sprocket.ts".into(),
            "export function Sprocket() {}\n".into(),
        ),
        ("lib/cog.ts".into(), "export function Cog() {}\n".into()),
        ("app/Cog.ts".into(), "export function Cog() {}\n".into()),
    ]);
    files.extend((0..40).map(|i| {
        (
            format!("lib/stars/m{i}.js"),
            format!("export const v{i} = {i}\n"),
        )
    }));
    for (file, src) in &files {
        fs::create_dir_all(dir.join(file).parent().unwrap()).unwrap();
        fs::write(dir.join(file), src).unwrap();
    }
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);

    let cases = [
        ("Button", "app/page.tsx:3", "ui/current/Button.tsx"),
        ("Widget", "app/alias.ts:4", "modern/widget.ts"),
        ("Card", "app/wrap.tsx:3", "lib/components/Card.tsx"),
        ("Target", "app/stars.js:3", "lib/stars/target.js"),
        ("Ign", "app/ignored.ts:3", "app/ign.ts"),
        ("run", "app/cli.ts:3", "tools/cli/src/main.ts"),
        ("Btn", "app/btn.ts:3", "packages/ui/src/deep/btn.ts"),
        ("Secret", "app/internal.ts:3", "app/secret.ts"),
        ("formatDate", "app/main.js:3", "packages/fmt/index.js"),
        ("parseThing", "app/usejs.js:3", "lib/loader.js"),
        ("load", "app/ns.ts:4", "lib/other.ts"),
        ("Panel", "app/dflt.ts:3", "lib/comp/Panel.ts"),
        ("Gizmo", "app/gz.ts:3", "lib/gizmo.ts"),
        ("frob", "app/nsre.ts:3", "lib/nsx.ts"),
        ("lateTarget", "app/late.ts:257", "lib/fr.ts"),
        ("Two199", "app/straddle.ts:684", "lib/two.ts"),
        ("Gadget", "app/gen.ts:259", "real/gadget.ts"),
        ("Sprocket", "app/rx.ts:255", "lib/sprocket.ts"),
        ("Cog", "app/schema.ts:806", "lib/cog.ts"),
    ];
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|(query, anchor, want)| {
            let (_, out) = rq(&db, &dir, &[query, "--anchor", anchor, "--ndjson"]);
            let got = top_file(&out);
            (got != *want).then(|| format!("{query} @ {anchor}: want {want}, got {got}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn an_anchor_ranks_the_enclosing_class_first() {
    let (dir, db) = three_saves("anchor");
    let (_, plain) = rq(&db, &dir, &["save", "-k", "method", "--ndjson"]);
    assert_eq!(
        top_file(&plain),
        "app/models/gadget.rb",
        "baseline: {plain}"
    );
    assert!(!plain.contains("enclosing") && !plain.contains("proximity"));

    // line 5 is the `save` call inside Widget#persist
    let at = "app/models/widget.rb:5";
    let (code, out) = rq(
        &db,
        &dir,
        &["save", "-k", "method", "--anchor", at, "--ndjson"],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(top_file(&out), "app/models/widget.rb", "{out}");
    let row: serde_json::Value = serde_json::from_str(first_line(&out)).unwrap();
    let features: Vec<&str> = row["features"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f.as_str())
        .collect();
    assert!(features.contains(&"enclosing") && features.contains(&"proximity"));

    // text + --explain name both features; a column is accepted
    let (_, text) = rq(
        &db,
        &dir,
        &[
            "save",
            "-k",
            "method",
            "--anchor",
            "app/models/widget.rb:5:7",
            "--explain",
        ],
    );
    assert!(
        first_line(&text).starts_with("app/models/widget.rb"),
        "{text}"
    );
    assert!(
        text.contains("enclosing 60") && text.contains("proximity 90"),
        "{text}"
    );

    // FILE resolves against the cwd, here a subdirectory
    let (_, sub) = rq(
        &db,
        &dir.join("app"),
        &[
            "save",
            "-k",
            "method",
            "--anchor",
            "models/widget.rb:5",
            "--json",
        ],
    );
    let rows: Vec<serde_json::Value> = serde_json::from_str(&sub).expect("json");
    assert_eq!(rows[0]["file"], "app/models/widget.rb", "{sub}");

    // every line of a batch is asked from the same place
    let mut child = rq_cmd(&db, &dir)
        .args(["-J", "-k", "method", "--anchor", at])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("spawn rq");
    {
        use std::io::Write;
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(b"save\npersist\n").unwrap();
    }
    let batch = String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap();
    let first_for = |q: &str| {
        batch
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
            .find(|r| r["query"] == q)
            .map(|r| r["file"].as_str().unwrap_or_default().to_string())
    };
    assert_eq!(
        first_for("save").as_deref(),
        Some("app/models/widget.rb"),
        "{batch}"
    );
    assert_eq!(
        first_for("persist").as_deref(),
        Some("app/models/widget.rb"),
        "{batch}"
    );
}

#[test]
fn an_anchor_in_a_test_file_waives_that_files_test_penalty() {
    let (dir, db) = scratch("anchor-test-file");
    fs::create_dir_all(dir.join("lib")).unwrap();
    fs::create_dir_all(dir.join("tests/helpers")).unwrap();
    fs::write(
        dir.join("lib/api.ts"),
        "export class Api {\n  request() {\n    return 1;\n  }\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("tests/helpers/api.ts"),
        "export class FakeApi {\n  request() {\n    return 2;\n  }\n}\n",
    )
    .unwrap();
    rq(&db, &dir, &["--index"]);

    let (_, plain) = rq(&db, &dir, &["request", "--ndjson"]);
    assert_eq!(top_file(&plain), "lib/api.ts", "baseline: {plain}");
    // asked from inside the test helper, its own method is the context
    let (code, out) = rq(
        &db,
        &dir,
        &["request", "--anchor", "tests/helpers/api.ts:3", "--ndjson"],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(top_file(&out), "tests/helpers/api.ts", "{out}");
    assert!(!first_line(&out).contains("test_path"), "{out}");
}

#[test]
fn an_anchor_reaches_an_unexported_sibling_in_its_own_example_package() {
    // Go's unexported names are package-wide, and a package is a directory
    let (dir, db) = scratch("anchor-go-pkg");
    fs::create_dir_all(dir.join("examples/cli")).unwrap();
    fs::create_dir_all(dir.join("pkg")).unwrap();
    fs::write(
        dir.join("examples/cli/main.go"),
        "package main\n\nfunc main() {\n\tparseArgs()\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("examples/cli/args.go"),
        "package main\n\nfunc parseArgs() {\n\tprintln(1)\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("pkg/args.go"),
        "package pkg\n\nfunc parseArgs() {\n}\n",
    )
    .unwrap();
    rq(&db, &dir, &["--index"]);

    let (code, out) = rq(
        &db,
        &dir,
        &[
            "parseArgs",
            "--anchor",
            "examples/cli/main.go:4",
            "--ndjson",
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(top_file(&out), "examples/cli/args.go", "{out}");
}

#[test]
fn an_anchor_file_the_index_has_not_seen_is_read_live() {
    // A file created after indexing, reopening Widget: nothing about it is in
    // the index, so only a live read knows line 3 sits inside Widget.
    let (dir, db) = three_saves("anchor-live");
    fs::write(
        dir.join("app/models/widget_ext.rb"),
        "class Widget\n  def again\n    save\n  end\nend\n",
    )
    .unwrap();
    let at = "app/models/widget_ext.rb:3";
    let (code, out) = rq(
        &db,
        &dir,
        &["save", "-k", "method", "--anchor", at, "--ndjson"],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(top_file(&out), "app/models/widget.rb", "{out}");
}

#[test]
fn two_modes_at_once_are_a_usage_error() {
    let (dir, db) = scratch("two-modes");
    let code = |args: &[&str]| {
        rq_cmd(&db, &dir)
            .args(args)
            .output()
            .expect("run rq")
            .status
            .code()
    };
    for args in [
        &["--usage", "--drop"][..],
        &["--symbols", "a.rb", "--usage"],
        &["--warm", "--usage"],
        &["--status", "--index"],
        &["--completions", "bash", "--status"],
        &["--usage", "--show", "Widget"],
    ] {
        assert_eq!(code(args), Some(64), "{args:?}");
    }
    // a mode still takes the flags that shape it
    for args in [
        &["--status", "--json"][..],
        &["--usage", "--ndjson"],
        &["--index", ".", "--path", "lib", "--json"],
        &["--drop", "--json"],
    ] {
        assert_ne!(code(args), Some(64), "{args:?}");
    }
}

#[test]
fn an_anchor_is_rejected_where_it_means_nothing() {
    let (dir, db) = scratch("anchor-bad");
    for args in [
        &["--status", "--anchor", "a.rb:1"][..],
        &["--symbols", "a.rb", "--anchor", "a.rb:1"],
        &["save", "--anchor", "a.rb"],
        &["save", "--anchor", "a.rb:0"],
    ] {
        let (code, out, err) = rq_both(&db, &dir, args);
        assert_ne!(code, 0, "{args:?} should fail: {out}");
        assert!(err.contains("--anchor"), "{args:?}: {err}");
    }
}

#[test]
fn indexing_a_subdir_scopes_to_it_but_keeps_root_relative_paths() {
    // `rq --index <subdir>` seeds only that subtree in this run, yet stores
    // paths relative to the repo root so a later search still resolves them
    let (dir, db) = scratch("index-subdir");
    fs::create_dir_all(dir.join("sub")).unwrap();
    fs::create_dir_all(dir.join("other")).unwrap();
    fs::write(dir.join("sub/a.rb"), "class InScope\nend\n").unwrap();
    fs::write(dir.join("other/b.rb"), "class OutOfScope\nend\n").unwrap();
    git_init_commit(&dir);

    let (code, out) = rq(&db, &dir, &["--index", "sub"]);
    assert_eq!(code, 0, "scoped index failed: {out}");
    assert!(out.contains("subtree"), "subdir index is a seed: {out}");
    assert!(
        out.contains("1 files"),
        "this run indexed exactly the one in-scope file: {out}"
    );

    // the seeded class is found, at a repo-root-relative path
    let (code, out) = rq(&db, &dir, &["inscope", "--ndjson"]);
    assert_eq!(code, 0, "search failed: {out}");
    assert!(out.contains("InScope"), "in-scope class indexed: {out}");
    assert!(
        out.contains("\"file\":\"sub/a.rb\""),
        "path is root-relative, not subdir-relative: {out}"
    );

    // the seed is not a fence: searching warms the rest of the repo, so the
    // out-of-scope class is found — and persisted
    let (code, out) = rq(&db, &dir, &["outofscope", "--ndjson"]);
    assert_eq!(code, 0, "warming finds the out-of-scope class: {out}");
    assert!(out.contains("\"file\":\"other/b.rb\""), "warm hit: {out}");
    let (_, status) = rq(&db, &dir, &["--status", "--ndjson"]);
    assert!(
        status.contains("\"files\":2"),
        "warming persisted the rest of the repo: {status}"
    );
}

#[test]
fn empty_status_points_at_the_real_index_flag() {
    // the hint must name the actual flag (`rq --index`), not a non-existent
    // `rq index` subcommand
    let (dir, db) = scratch("empty-status");
    let (code, out) = rq(&db, &dir, &["--status"]);
    assert_eq!(code, 0, "status on an empty db should succeed: {out}");
    assert!(out.contains("rq --index"), "hint names the flag: {out}");
}

#[test]
fn index_refuses_a_path_that_is_not_a_directory() {
    let (dir, db) = scratch("index-not-dir");
    let missing = dir.join("nowhere");
    let missing = missing.to_str().unwrap();
    let (code, out) = rq(&db, &dir, &["--index", missing, "--json"]);
    assert_eq!(code, 66, "{out}");
    assert_eq!(json(&out)["kind"], "not_found", "{out}");

    fs::write(dir.join("a.rb"), "class A\nend\n").unwrap();
    let (code, out) = rq(&db, &dir, &["--index", "a.rb", "--json"]);
    assert_eq!(code, 64, "{out}");
    assert_eq!(json(&out)["kind"], "usage", "{out}");
    // and registers nothing
    let (_, out) = rq(&db, &dir, &["--status", "--json"]);
    assert_eq!(json(&out), serde_json::json!([]), "{out}");
}

#[test]
fn index_refuses_a_directory_it_cannot_read() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, db) = scratch("index-unreadable");
    let locked = dir.join("locked");
    fs::create_dir_all(&locked).unwrap();
    fs::write(locked.join("a.rb"), "class A\nend\n").unwrap();
    // unlistable, then listable but not searchable
    for mode in [0o000, 0o600] {
        fs::set_permissions(&locked, fs::Permissions::from_mode(mode)).unwrap();
        let (code, out, err) = rq_both(&db, &dir, &["--index", "locked", "--json"]);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(code, 66, "{mode:o}: {out}");
        assert_eq!(json(&out)["kind"], "not_found", "{out}");
        assert!(err.contains("permission denied"), "{err}");
    }
    let (_, out) = rq(&db, &dir, &["--status", "--json"]);
    assert_eq!(json(&out), serde_json::json!([]), "{out}");
}

#[test]
fn show_prints_a_heredoc_to_its_terminator() {
    let (dir, db) = scratch("show-heredoc");
    let query = "QUERY = <<~SQL.squish.freeze\n  SELECT *\n  FROM widgets\nSQL\n";
    fs::write(dir.join("a.rb"), format!("{query}\nOTHER = 1\n")).unwrap();
    rq(&db, &dir, &["--index"]);
    let (_, out, _) = rq_full(&db, &dir, &["QUERY", "--show", "--json"], &[], None);
    assert_eq!(json(&out)["body"], query.trim_end(), "{out}");
}

#[test]
fn open_launches_the_top_hit() {
    // `rq --open` picks the top hit and execs the launcher. RQ_OPEN drives a
    // harmless command here.
    let (dir, db) = scratch("open");
    fs::write(dir.join("user.rb"), "class User\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);

    // RQ_OPEN runs `true` — exits 0, no editor needed; non-TTY takes the top hit
    let run = rq_cmd(&db, &dir)
        .env_remove("RQ_WARM_DETACH")
        .args(["--open", "user"])
        .env("RQ_OPEN", "true")
        .output()
        .expect("run rq");
    assert!(run.status.success(), "open should exit 0 via the launcher");

    // a launcher with no placeholder is handed path:line as its last argument;
    // one with a placeholder gets exactly what it asked for
    let launched = |template: &str| {
        let run = rq_cmd(&db, &dir)
            .env_remove("RQ_WARM_DETACH")
            .args(["--open", "user"])
            .env("RQ_OPEN", template)
            .output()
            .expect("run rq");
        String::from_utf8_lossy(&run.stdout).trim().to_string()
    };
    let bare = launched("echo --wait");
    assert!(
        bare.starts_with("--wait ") && bare.ends_with("user.rb:1"),
        "{bare}"
    );
    assert_eq!(launched("echo line={line}"), "line=1");

    // with no launcher and no editor, --open prints the resolved path:line
    let run = rq_cmd(&db, &dir)
        .env_remove("RQ_WARM_DETACH")
        .args(["--open", "user"])
        .env_remove("EDITOR")
        .env_remove("VISUAL")
        .output()
        .expect("run rq");
    let printed = String::from_utf8_lossy(&run.stdout);
    assert!(
        printed.trim().ends_with("user.rb:1"),
        "prints resolved path:line: {printed}"
    );
}

#[test]
fn open_runs_the_editor_the_environment_names_at_the_line() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, db) = scratch("open-editor");
    fs::write(dir.join("user.rb"), "\nclass User\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);
    // stand-ins that print what they were handed
    let bin = dir.join("bin");
    fs::create_dir(&bin).unwrap();
    for name in ["code", "vim", "other"] {
        let at = bin.join(name);
        fs::write(&at, format!("#!/bin/sh\necho {name} \"$@\"\n")).unwrap();
        fs::set_permissions(&at, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let opened = |visual: &str, editor: &str| {
        let run = rq_cmd(&db, &dir)
            .args(["--open", "user"])
            .env("PATH", &path)
            .env("VISUAL", visual)
            .env("EDITOR", editor)
            .env_remove("RQ_OPEN")
            .output()
            .expect("run rq");
        let out = String::from_utf8_lossy(&run.stdout).trim().to_string();
        out.replace(&format!("{}/", dir.canonicalize().unwrap().display()), "")
    };
    assert_eq!(opened("vim", "other"), "vim +2 user.rb");
    assert_eq!(opened("", "code --wait"), "code --wait --goto user.rb:2");
    assert_eq!(opened("", "other"), "other user.rb");
    // an editor nobody named isn't guessed at, though `code` is on PATH
    assert_eq!(opened("", ""), "user.rb:2");
}

#[test]
fn a_bounded_search_does_not_outwait_another_writer() {
    let (dir, db) = scratch("wait-locked");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    // the match is edited, so the search has something to write
    fs::write(dir.join("a.rb"), "\n\nclass Widget\nend\n").unwrap();
    let holder = rusqlite::Connection::open(&db).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    // under the 3 s a write waits otherwise
    let soon = std::time::Duration::from_millis(2500);
    for (bound, query) in [
        (&["--no-wait"][..], "Widget"),
        (&["--no-wait"], "Nothing"),
        (&["--wait", "500ms"], "Widget"),
        (&["--wait", "500ms"], "Nothing"),
        (&["--wait", "1500ms", "--show"], "Widget,Nothing"),
    ] {
        let start = std::time::Instant::now();
        // the detached child has its own, longer wait
        let alone = [("RQ_WARM_DETACH", "0")];
        let (_, out, err) = rq_full(&db, &dir, &[&[query], bound].concat(), &alone, None);
        let took = start.elapsed();
        assert!(took < soon, "{query} {bound:?}: {took:?} {out}{err}");
        assert_eq!(out.contains("a.rb"), query != "Nothing", "{out}{err}");
    }
    holder.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn open_resolves_a_hit_against_its_own_checkout() {
    // under --all-repos the top hit can live in another repo; its file is
    // relative to that checkout, not the one rq was run from
    let (dir_a, db) = scratch("open-a");
    let dir_b = Scratch::new("e2e-open-b");
    fs::write(dir_a.join("a.rb"), "class Alpha\nend\n").unwrap();
    fs::write(dir_b.join("b.rb"), "class Gadget\nend\n").unwrap();
    rq(&db, &dir_a, &["--index"]);
    rq(&db, &dir_b, &["--index"]);

    let run = rq_cmd(&db, &dir_a)
        .env_remove("RQ_WARM_DETACH")
        .args(["-a", "--open", "Gadget"])
        .env("RQ_OPEN", "echo {file}")
        .output()
        .expect("run rq");
    let opened = String::from_utf8_lossy(&run.stdout).trim().to_string();
    let expected = dir_b.canonicalize().unwrap().join("b.rb");
    assert_eq!(opened, expected.to_string_lossy());
}

#[test]
fn web_links_the_newest_pushed_commit() {
    let (dir, db) = scratch("web");
    fs::write(dir.join("user.rb"), "\nclass User\nend\n").unwrap();
    git_init_commit(&dir);
    let git = |args: &[&str]| {
        let out = git_cmd(&dir).args(args).output().expect("run git");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    // BROWSER=echo stands in for the browser, so the URL lands on stdout
    let web = || {
        let run = rq_cmd(&db, &dir)
            .args(["-w", "user"])
            .env("BROWSER", "echo")
            .output()
            .expect("run rq");
        (
            run.status.success(),
            String::from_utf8_lossy(&run.stdout).trim().to_string(),
        )
    };

    // no remote → nothing to link to, but say what was picked and how else to
    // reach it
    rq(&db, &dir, &["--index"]);
    assert!(!web().0, "a local-only repo has no URL");
    let (_, _, err) = rq_both(&db, &dir, &["-w", "user"]);
    assert!(err.contains("user.rb:2"), "names the match: {err}");
    assert!(
        err.contains("-o") && err.contains("git remote add"),
        "{err}"
    );

    git(&["remote", "add", "origin", "git@github.com:org/app.git"]);
    rq(&db, &dir, &["--drop"]);
    rq(&db, &dir, &["--index"]);

    // nothing pushed yet: fall back to the host's default branch
    let (ok, url) = web();
    assert!(ok, "web should exit 0 via the launcher");
    assert_eq!(url, "https://github.com/org/app/blob/HEAD/user.rb#L2");

    // pushed, then committed past: link the pushed sha, not the unpushed HEAD
    let pushed = git(&["rev-parse", "HEAD"]);
    git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    git(&[
        "-c",
        "user.email=t@e.st",
        "-c",
        "user.name=test",
        "commit",
        "-qm",
        "local",
        "--allow-empty",
    ]);
    assert_eq!(
        web().1,
        format!("https://github.com/org/app/blob/{pushed}/user.rb#L2")
    );
}

#[test]
fn drop_honors_json_output() {
    // --drop --json/-J report what was removed, so a script can act on it
    let (dir, db) = scratch("drop-json");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);

    let (code, out) = rq(&db, &dir, &["--drop", "--json"]);
    assert_eq!(code, 0, "drop --json failed: {out}");
    assert!(out.trim_start().starts_with('{'), "json object: {out}");
    assert!(out.contains("\"dropped\": true"), "reports dropped: {out}");

    // already gone → compact ndjson, dropped:false, still exit 0 (idempotent)
    let (code, out) = rq(&db, &dir, &["--drop", "--ndjson"]);
    assert_eq!(code, 0, "second drop should not error: {out}");
    let line = out.lines().next().unwrap_or("");
    assert!(
        line.starts_with('{') && line.contains("\"dropped\":false"),
        "ndjson dropped:false: {out}"
    );
}

#[test]
fn drop_removes_a_repos_index() {
    // --drop is the inverse of --index: the repo disappears from coverage, and
    // dropping again is idempotent (a clear message, no error)
    let (dir, db) = scratch("drop");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);

    let (_, before) = rq(&db, &dir, &["--status"]);
    assert!(before.contains("symbol"), "indexed before drop: {before}");

    let (code, out) = rq(&db, &dir, &["--drop"]);
    assert_eq!(code, 0, "drop failed: {out}");
    assert!(out.contains("dropped"), "drop confirms: {out}");

    let (code, after) = rq(&db, &dir, &["--status"]);
    assert_eq!(code, 0, "status after drop: {after}");
    assert!(
        !after.contains("symbol"),
        "coverage gone after drop: {after}"
    );

    // idempotent: nothing left to drop, but not an error
    let (code, again) = rq(&db, &dir, &["--drop"]);
    assert_eq!(code, 0, "second drop should not error: {again}");
    assert!(again.contains("not indexed"), "idempotent message: {again}");
}

#[test]
fn drop_refuses_while_another_process_indexes_the_checkout() {
    // A drop under a live pass would pull the checkout out from under its
    // writes; it refuses instead, naming who holds it. A dead pid's leftover
    // mark doesn't count.
    let (dir, db) = scratch("drop-busy");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    let root = dir.canonicalize().unwrap();
    let identity = format!("local:{}", root.display());
    let dead = {
        let mut gone = std::process::Command::new("true").spawn().unwrap();
        gone.wait().unwrap();
        gone.id()
    };
    let live = std::process::id();
    // a pass mark (a first index, a refresh) and a background warm's lock
    let holds = [
        (format!("pass:{}:{{pid}}", root.display()), "{now}"),
        (format!("warm_lock:{}", root.display()), "{pid}:{now}"),
    ];
    for (key, value) in &holds {
        let hold = |pid: u32| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let fill = |s: &str| {
                s.replace("{pid}", &pid.to_string())
                    .replace("{now}", &now.to_string())
            };
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute(
                "DELETE FROM meta WHERE key LIKE 'pass:%' OR key LIKE 'warm_lock:%'",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)",
                [fill(key), fill(value)],
            )
            .unwrap();
        };

        rq(&db, &dir, &["--index"]);
        hold(dead);
        let (code, out) = rq(&db, &dir, &["--drop", "--json"]);
        assert_eq!(code, 0, "{key}: a dead pid doesn't block: {out}");
        assert_eq!(json(&out)["dropped"], true, "{key}: {out}");

        rq(&db, &dir, &["--index"]);
        hold(live);
        for target in [None, Some(identity.as_str())] {
            let mut args = vec!["--drop"];
            args.extend(target);
            let (code, out, err) = rq_both(&db, &dir, &args);
            assert_eq!(code, 75, "{key} {target:?}: refuses as busy: {out}{err}");
            assert!(out.is_empty(), "{key} {target:?}: {out}");
            assert!(
                err.contains(&format!("pid {live}")),
                "{key}: names the pid: {err}"
            );
            assert!(
                err.contains(&root.display().to_string()),
                "{key}: names the checkout: {err}"
            );

            args.push("--json");
            let (code, out, _) = rq_both(&db, &dir, &args);
            let obj = json(&out);
            assert_eq!(
                (code, &obj["kind"], &obj["code"]),
                (75, &"busy".into(), &75.into()),
                "{key}: {out}"
            );
        }
        let (_, status) = rq(&db, &dir, &["--status", "--json"]);
        assert_eq!(
            json(&status)[0]["symbols"],
            1,
            "{key}: nothing dropped: {status}"
        );

        // the holder finishes: the drop goes through
        hold(dead);
        let (code, out) = rq(&db, &dir, &["--drop", "--json"]);
        assert_eq!(code, 0, "{key}: drops once it's done: {out}");
        assert_eq!(json(&out)["dropped"], true, "{key}: {out}");
    }
}

#[test]
fn drop_refuses_while_another_process_indexes_a_non_ascii_checkout() {
    let (dir, db) = scratch("drop-busy-café");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    let root = dir.canonicalize().unwrap();
    rq(&db, &dir, &["--index"]);
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, strftime('%s', 'now'))",
        [format!("pass:{}:{}", root.display(), std::process::id())],
    )
    .unwrap();
    let (code, out) = rq(&db, &dir, &["--drop", "--json"]);
    assert_eq!(code, 75, "refuses as busy: {out}");
}

#[test]
fn status_reads_a_first_index_in_progress_as_warming() {
    // A first pass commits files long before it writes coverage; until then
    // the repo is partially indexed, not "never" indexed.
    let (dir, db) = scratch("status-first-pass");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute("DELETE FROM coverage", [])
        .unwrap();

    let (code, out) = rq(&db, &dir, &["--status", "--ndjson"]);
    assert_eq!(code, 0, "status failed: {out}");
    assert!(out.contains("\"status\":\"warming\""), "mid-pass: {out}");
    assert!(out.contains("\"symbols\":1"), "keeps its totals: {out}");
}

#[test]
fn record_is_a_searchable_word_not_a_subcommand() {
    let (dir, db) = scratch("disambig");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);

    // `rq record` searches for the symbol "record" (no hook, no match here)
    let (code, out) = rq(&db, &dir, &["record"]);
    assert_ne!(code, 0, "no-match search should exit non-zero");
    assert!(out.is_empty(), "expected no result lines, got: {out}");
}

#[test]
fn status_and_index_honor_json_output() {
    let (dir, db) = scratch("ops-json");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();

    // --index --json: a single object with this-run and total counts
    let (code, out) = rq(&db, &dir, &["--index", "--json"]);
    assert_eq!(code, 0, "index --json failed: {out}");
    assert!(
        out.trim_start().starts_with('{'),
        "index json object: {out}"
    );
    assert!(out.contains("\"files_added\""), "index run counts: {out}");
    assert!(out.contains("\"repo\""), "index repo field: {out}");

    // --status --json: an array of coverage rows
    let (code, out) = rq(&db, &dir, &["--status", "--json"]);
    assert_eq!(code, 0, "status --json failed: {out}");
    assert!(
        out.trim_start().starts_with('['),
        "status json array: {out}"
    );
    assert!(
        out.contains("\"status\": \"complete\""),
        "status field: {out}"
    );

    // --status -J: one compact object per line
    let (code, out) = rq(&db, &dir, &["--status", "--ndjson"]);
    assert_eq!(code, 0, "status -J failed: {out}");
    let line = out.lines().next().unwrap_or("");
    assert!(
        line.starts_with('{') && line.ends_with('}') && line.contains("\"repo\""),
        "ndjson object per line: {out}"
    );

    // with nothing indexed, --status --json is still well-formed (an empty array)
    rq(&db, &dir, &["--drop"]);
    let (code, out) = rq(&db, &dir, &["--status", "--json"]);
    assert!(
        code == 0 && out.trim() == "[]",
        "empty status json is []: {out}"
    );
}

#[test]
fn json_and_ndjson_output() {
    let (dir, db) = scratch("json");
    fs::write(dir.join("alpha.rb"), "class HandlerA\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);

    // --json: a pretty array with named fields
    let (code, out) = rq(&db, &dir, &["handler", "--json"]);
    assert_eq!(code, 0, "json search failed: {out}");
    assert!(
        out.trim_start().starts_with('['),
        "expected a JSON array: {out}"
    );
    assert!(out.contains("\"name\": \"HandlerA\""), "name field: {out}");
    assert!(out.contains("\"file\": \"alpha.rb\""), "file field: {out}");
    assert!(out.contains("\"repo\":"), "repo field: {out}");
    assert!(
        out.contains("\"signature\": \"class HandlerA\""),
        "signature: {out}"
    );

    // --ndjson: one compact object per line
    let (code, out) = rq(&db, &dir, &["handler", "--ndjson"]);
    assert_eq!(code, 0, "ndjson search failed: {out}");
    let first = out.lines().next().unwrap_or("");
    assert!(
        first.starts_with('{') && first.ends_with('}'),
        "object per line: {out}"
    );
    assert!(
        first.contains("\"name\":\"HandlerA\""),
        "compact name: {out}"
    );
}

#[test]
fn path_filter_restricts_results() {
    let (dir, db) = scratch("path");
    fs::create_dir_all(dir.join("app/services")).unwrap();
    fs::create_dir_all(dir.join("app/models")).unwrap();
    fs::write(
        dir.join("app/services/widget.rb"),
        "class WidgetService\nend\n",
    )
    .unwrap();
    fs::write(dir.join("app/models/widget.rb"), "class Widget\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);

    // unfiltered: both files match "widget"
    let (_, out) = rq(&db, &dir, &["widget", "--ndjson"]);
    assert!(
        out.contains("app/models/widget.rb"),
        "expected models hit: {out}"
    );
    assert!(
        out.contains("app/services/widget.rb"),
        "expected services hit: {out}"
    );

    // --path app/services: only the services result survives
    let (code, out) = rq(&db, &dir, &["widget", "--path", "app/services", "--ndjson"]);
    assert_eq!(code, 0, "path search failed: {out}");
    assert!(
        out.contains("app/services/widget.rb"),
        "services hit kept: {out}"
    );
    assert!(
        !out.contains("app/models/widget.rb"),
        "models hit filtered out: {out}"
    );
}

/// More rows of the name than a search reads don't hide it either.
#[test]
fn a_filter_finds_its_match_among_thousands_of_one_name() {
    let (dir, db) = scratch("filter-many");
    fs::create_dir(dir.join("app")).unwrap();
    fs::create_dir(dir.join("lib")).unwrap();
    let many: String = (0..8100)
        .map(|n| format!("class C{n}\n  def go; end\nend\n"))
        .collect();
    fs::write(dir.join("app/many.rb"), many).unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    fs::write(dir.join("lib/z.rb"), "class Z\n  def go; end\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);
    for query in ["go", "g"] {
        let (code, out) = rq(&db, &dir, &[query, "lib", "-J"]);
        assert_eq!(
            (code, top_file(&out)),
            (0, "lib/z.rb".into()),
            "{query}: {out}"
        );
    }
}

/// Two declarations of one class are one match, but a filter that keeps only
/// the lesser one still answers with it.
#[test]
fn a_filter_keeps_a_match_by_whichever_declaration_it_holds() {
    let (dir, db) = scratch("filter-folded");
    fs::create_dir(dir.join("app")).unwrap();
    fs::create_dir(dir.join("lib")).unwrap();
    let class = |body: &str| format!("module Shop\n  class Cart\n{body}  end\nend\n");
    fs::write(
        dir.join("lib/cart.rb"),
        class("    def a; end\n".repeat(9).as_str()),
    )
    .unwrap();
    fs::write(dir.join("app/patch.rb"), class("")).unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    let row = |args: &[&str]| {
        let (_, out) = rq(&db, &dir, &[&["Cart", "-J"], args].concat());
        let row = json(first_line(&out));
        assert_eq!(
            (&row["total"], &row["declarations"]),
            (&1.into(), &2.into()),
            "{out}"
        );
        (
            top_file(&out),
            row["also_in"][0].as_str().unwrap().to_string(),
        )
    };
    let lib = ("lib/cart.rb".into(), "app/patch.rb:2".into());
    assert_eq!(row(&[]), lib);
    assert_eq!(row(&["lib"]), lib);
    // the rest of the match is told of, wherever it is
    assert_eq!(
        row(&["app"]),
        ("app/patch.rb".into(), "lib/cart.rb:2".into())
    );
}

/// An edit to a file no window reaches is read in all the same when a filter
/// asks: here it's what makes the miss definitive.
#[test]
fn a_filtered_miss_reads_an_edit_ranked_below_the_window() {
    let (dir, db) = scratch("filter-edit");
    for n in 1..=50 {
        let src = format!("class C{n:02}\n  def go; end\nend\n");
        fs::write(dir.join(format!("c{n:02}.rb")), src).unwrap();
    }
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    let edited = "# a\nclass C40\n  def go; end\nend\n";
    fs::write(dir.join("c40.rb"), edited).unwrap();
    let args = ["go", "-k", "class", "-J", "--no-wait"];
    let (code, out, _) = rq_full(&db, &dir, &args, &NO_CHILD, None);
    assert_eq!(code, 1, "{out}");
}

/// 299 better-ranked matches elsewhere don't hide the one the filter keeps,
/// and finding it takes a look at no more files than any other search.
#[test]
fn a_filter_finds_the_match_it_keeps_however_low_it_ranks() {
    let (dir, db) = scratch("filter-deep");
    let put = |file: &str, src: &str| {
        fs::create_dir_all(dir.join(file).parent().unwrap()).unwrap();
        fs::write(dir.join(file), src).unwrap();
    };
    let go = |n: usize| format!("class C{n}\n  def go; end\nend\n");
    for n in 1..=299 {
        put(&format!("app/f{n:03}.rb"), &go(n));
    }
    put(
        "lib/deep/z.py",
        "class Z:\n    def go(self):\n        pass\n",
    );
    put("lib/deep/go_go.rb", "class GoGo\nend\n");
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    // an unread edit in a file ranked low: a look at it would read this in
    put("app/f250.rb", &format!("{}def looked_at; end\n", go(250)));

    for (args, file, total) in [
        (&["go", "lib"][..], "lib/deep/z.py", 2),
        (&["go", "-x", "py"], "lib/deep/z.py", 1),
        (&["class", "go"], "lib/deep/go_go.rb", 1),
        (&["--show", "go", "lib"], "lib/deep/z.py", 2),
        (&["go", "app", "-l", "1"], "app/f001.rb", 299),
    ] {
        let args = [args, &["-J", "-v"]].concat();
        let (code, out, err) = rq_full(&db, &dir, &args, &NO_CHILD, None);
        assert_eq!(
            (code, top_file(first_line(&out))),
            (0, file.into()),
            "{args:?}: {out}"
        );
        assert_eq!(json(first_line(&out))["total"], total, "{args:?}");
        assert_eq!(err.matches(": recall").count(), 1, "{args:?}: {err}");
    }
    let args = ["looked_at", "-J", "--no-wait"];
    let (code, out, _) = rq_full(&db, &dir, &args, &NO_CHILD, None);
    assert_eq!(code, 2, "read a file it had no need to: {out}");
    // which reads the edit in first
    let (_, out, _) = rq_full(&db, &dir, &["-J", "-x", "py"], &NO_CHILD, Some("go\n"));
    assert_eq!(top_file(&out), "lib/deep/z.py", "a batch's line");

    // the live scan of a directory rq doesn't track, too
    let loose = dir.join("lib");
    fs::remove_dir_all(dir.join(".git")).unwrap();
    for n in 1..=299 {
        put(&format!("lib/app/f{n:03}.rb"), &go(n));
    }
    let db = dir.join("other.db");
    let (code, out, err) = rq_full(&db, &loose, &["go", "-x", "py", "-J"], &NO_CHILD, None);
    assert_eq!(
        (code, top_file(first_line(&out))),
        (0, "deep/z.py".into()),
        "{out}{err}"
    );
}

#[test]
fn path_filter_accepts_absolute_and_relative_paths() {
    let (dir, db) = scratch("path-abs");
    fs::create_dir_all(dir.join("app/services")).unwrap();
    fs::create_dir_all(dir.join("app/models")).unwrap();
    fs::write(
        dir.join("app/services/widget.rb"),
        "class WidgetService\nend\n",
    )
    .unwrap();
    fs::write(dir.join("app/models/widget.rb"), "class Widget\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);

    // absolute, ./-relative, and bare repo-relative all normalize to the same
    // filter and keep only the services hit.
    let abs = dir.join("app/services");
    let abs = abs.to_str().unwrap();
    for spec in [abs, "./app/services", "app/services"] {
        let (code, out) = rq(&db, &dir, &["widget", "--path", spec, "--ndjson"]);
        assert_eq!(code, 0, "path search failed for {spec:?}: {out}");
        assert!(
            out.contains("app/services/widget.rb"),
            "services kept for {spec:?}: {out}"
        );
        assert!(
            !out.contains("app/models/widget.rb"),
            "models filtered for {spec:?}: {out}"
        );
    }

    // a path that isn't there names no tree to search: fix the path (66)
    let (code, out) = rq(
        &db,
        &dir,
        &["widget", "--path", "/nonexistent/elsewhere", "--ndjson"],
    );
    assert_eq!(code, 66, "missing path is an error: {out}");
    assert!(
        !out.contains("\"file\":"),
        "outside path yields no hits: {out}"
    );
}

#[test]
fn a_path_in_another_checkout_searches_that_checkout() {
    // `rq NAME /other/repo` is `cd /other/repo && rq NAME`: the PATH, not the
    // cwd, picks the checkout, which a cold search indexes as it would there.
    let (dir_a, db) = scratch("elsewhere-a");
    let dir_b = Scratch::new("e2e-elsewhere-b");
    fs::create_dir_all(dir_b.join("lib")).unwrap();
    fs::write(dir_a.join("a.rb"), "class Gadget\nend\n").unwrap();
    fs::write(dir_b.join("lib/b.rb"), "class Widget\nend\n").unwrap();
    fs::write(dir_b.join("c.rb"), "class WidgetHelper\nend\n").unwrap();
    git_init_commit(&dir_a);
    git_init_commit(&dir_b);
    rq(&db, &dir_a, &["--index"]);
    let root_b = dir_b.canonicalize().unwrap().to_string_lossy().into_owned();

    let (code, out) = rq(&db, &dir_a, &["Widget", dir_b.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0, "finds the other checkout's Widget: {out}");
    let rows: Vec<serde_json::Value> = serde_json::from_str(&out).expect("json array");
    assert_eq!(rows[0]["file"], "lib/b.rb", "{out}");
    assert_eq!(rows[0]["root"].as_str(), Some(root_b.as_str()), "{out}");

    // a subdirectory of it filters within it, as from inside it
    let lib = dir_b.join("lib");
    let (code, out) = rq(
        &db,
        &dir_a,
        &["Widget", "-p", lib.to_str().unwrap(), "--ndjson"],
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("lib/b.rb") && !out.contains("c.rb"), "{out}");

    // from a dir that's no checkout, too
    let plain = Scratch::new("e2e-elsewhere-plain");
    let (code, out) = rq(&db, &plain, &["Widget", dir_b.to_str().unwrap(), "-J"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("lib/b.rb"), "{out}");

    // and the cwd's own checkout isn't searched
    let (code, out) = rq(
        &db,
        &dir_a,
        &["Gadget", dir_b.to_str().unwrap(), "--ndjson"],
    );
    assert_eq!(code, 1, "Gadget is only in the cwd's checkout: {out}");
}

#[test]
fn a_path_in_an_untracked_dir_searches_only_that_dir() {
    // A non-git dir rq doesn't track is live-scanned, never indexed. Named as
    // a PATH, it is the whole search: another checkout's exact match can't
    // stand in for it, nor hide the live scan's answer.
    let (dir_a, db) = scratch("untracked-a");
    let dir_b = Scratch::new("e2e-untracked-b");
    let plain = Scratch::new("e2e-untracked-plain");
    fs::create_dir_all(plain.join("src")).unwrap();
    fs::write(dir_a.join("a.rb"), "class Gadget\nend\n").unwrap();
    fs::write(
        dir_b.join("b.rb"),
        "class XmlVersion\nend\ndef gizmo\nend\n",
    )
    .unwrap();
    fs::write(plain.join("src/v.rb"), "class XmlVersion\nend\n").unwrap();
    git_init_commit(&dir_a);
    git_init_commit(&dir_b);
    rq(&db, &dir_b, &["--index"]);
    let src = plain.join("src");
    let src = src.to_str().unwrap();

    let (code, out) = rq(&db, &dir_a, &["XmlVersion", src, "--ndjson"]);
    assert_eq!(code, 0, "live-scans the named dir: {out}");
    assert!(out.contains("v.rb"), "{out}");
    assert!(
        !out.contains("b.rb"),
        "must not leak an indexed checkout: {out}"
    );

    let (code, out) = rq(&db, &dir_a, &["gizmo", src, "--ndjson"]);
    assert_eq!(code, 1, "nothing in the named dir answers it: {out}");
    assert!(
        !out.contains("b.rb"),
        "must not leak an indexed checkout: {out}"
    );
}

#[test]
fn an_untracked_dirs_own_definition_ranks_first() {
    // Outside a checkout rq searches every indexed repo plus a live scan of
    // the dir; another checkout's exact match must not skip that scan.
    let (repo, db) = scratch("untracked-cwd-repo");
    let plain = Scratch::new("e2e-untracked-cwd");
    fs::create_dir_all(repo.join("lib")).unwrap();
    fs::write(repo.join("lib/b.rb"), "class Widget\nend\n").unwrap();
    fs::write(plain.join("z.rb"), "class Gadget\nend\nclass Widget\nend\n").unwrap();
    git_init_commit(&repo);
    rq(&db, &repo, &["--index"]);

    for args in [&["Widget", "--ndjson"][..], &["Widget", "-a", "--ndjson"]] {
        let (code, out) = rq(&db, &plain, args);
        assert_eq!(code, 0, "{args:?}: {out}");
        assert_eq!(top_file(&out), "z.rb", "{args:?}: {out}");
        assert!(out.contains("b.rb"), "{args:?}: {out}");
    }
    let (code, out, _) = rq_full(&db, &plain, &["-J"], &NO_CHILD, Some("Widget\n"));
    assert_eq!(code, 0, "{out}");
    assert_eq!(top_file(&out), "z.rb", "batch: {out}");

    // a non-git subdir of a checkout is that checkout
    let (code, out) = rq(&db, &repo.join("lib"), &["Widget", "--ndjson"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("b.rb") && !out.contains("z.rb"), "{out}");
}

#[test]
fn an_untracked_parent_of_checkouts_finds_their_definitions() {
    let (parent, db) = scratch("untracked-parent");
    let repo = parent.join("repo");
    let seeded = parent.join("seeded");
    fs::create_dir_all(repo.join("lib")).unwrap();
    fs::create_dir_all(seeded.join("a")).unwrap();
    fs::create_dir_all(seeded.join("b")).unwrap();
    fs::create_dir_all(parent.join("sub")).unwrap();
    fs::write(
        repo.join("lib/b.rb"),
        "class Widget\nend\nclass Gizmo\nend\n",
    )
    .unwrap();
    fs::write(parent.join("sub/loose.rb"), "class Widget\nend\n").unwrap();
    fs::write(seeded.join("a/x.rb"), "class Alpha\nend\n").unwrap();
    fs::write(seeded.join("b/y.rb"), "class Beta\nend\n").unwrap();
    git_init_commit(&repo);
    git_init_commit(&seeded);
    rq(&db, &repo, &["--index"]);
    // half indexed: its first index is still to read `b/`
    rq_full(&db, &seeded, &["--index", "--path", "a"], &NO_CHILD, None);
    let no_time = [("RQ_FALLBACK_BUDGET_MS", "0"), NO_CHILD[0]];

    // the index answers even when the live scan reads nothing
    let (code, out, _) = rq_full(&db, &parent, &["Gizmo", "--ndjson"], &no_time, None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(top_file(&out), "lib/b.rb", "{out}");

    // a scan cut short can't vouch for a miss
    let (code, out, _) = rq_full(&db, &parent, &["Nosuch", "--json"], &no_time, None);
    assert_eq!(code, 2, "{out}");
    assert_eq!(json(&out)["status"], "warming", "{out}");

    // what the index hasn't read yet, the live scan finds
    let (code, out, _) = rq_full(&db, &parent, &["Beta", "--ndjson"], &NO_CHILD, None);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("y.rb"), "{out}");

    // a definition the index and the scan both reach is listed once
    let (code, out) = rq(&db, &parent, &["Widget", "--ndjson"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out.matches("b.rb").count(), 1, "{out}");
    assert!(out.contains("loose.rb"), "{out}");

    // PATHs whose shared dir is the parent search it, checkouts inside included
    let (code, out) = rq(&db, &parent, &["Widget", "repo/lib", "sub", "--ndjson"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("b.rb") && out.contains("loose.rb"), "{out}");
}

#[test]
fn a_search_from_a_deleted_directory_searches_the_index() {
    let (dir, db) = scratch("deleted-cwd");
    let repo = dir.join("repo");
    let gone = dir.join("gone");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&gone).unwrap();
    fs::write(repo.join("w.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&repo);
    rq(&db, &repo, &["--index"]);
    let rq_cmd = rq_cmd(&db, &dir);
    let mut sh = std::process::Command::new("sh");
    for (k, v) in rq_cmd.get_envs() {
        match v {
            Some(v) => sh.env(k, v),
            None => sh.env_remove(k),
        };
    }
    let rq_bin = rq_cmd.get_program().to_str().unwrap().to_owned();
    let out = sh
        .current_dir(&gone)
        .args(["-c", "rmdir \"$PWD\" && exec \"$0\" Widget", &rq_bin])
        .output()
        .expect("run sh");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    assert!(stdout.contains("w.rb"), "{stdout}");
}

#[test]
fn limit_caps_the_number_of_results() {
    let (dir, db) = scratch("limit");
    // more definitions than the default cap, so `--limit 0` is distinguishable
    // from the default rather than just fitting under it
    let body: String = (0..12)
        .map(|i| format!("class Handler{i}\nend\n"))
        .collect();
    fs::write(dir.join("a.rb"), body).unwrap();
    rq(&db, &dir, &["--index"]);

    let (code, out) = rq(&db, &dir, &["handler", "--limit", "1", "--ndjson"]);
    assert_eq!(code, 0, "limited search failed: {out}");
    assert_eq!(out.lines().count(), 1, "expected exactly one result: {out}");

    let (code, out) = rq(&db, &dir, &["handler", "--ndjson"]);
    assert_eq!(code, 0, "default search failed: {out}");
    assert_eq!(out.lines().count(), 10, "default caps at 10: {out}");

    // 0 lifts the cap rather than asking for nothing
    let (code, out) = rq(&db, &dir, &["handler", "--limit", "0", "--ndjson"]);
    assert_eq!(code, 0, "unlimited search failed: {out}");
    assert_eq!(out.lines().count(), 12, "expected every match: {out}");
}

#[test]
fn a_scope_that_matches_nothing_is_a_miss_not_the_top_hit() {
    let (dir, db) = scratch("scope");
    // one globally-unique method under a real owner — the condition under which
    // a wrong owner used to be silently discarded
    fs::write(
        dir.join("a.rb"),
        "module Shop\n  class Cart\n    def recalculate_totals\n      1\n    end\n  end\nend\n",
    )
    .unwrap();
    rq(&db, &dir, &["--index"]);

    // the real owner resolves
    let (code, out) = rq(&db, &dir, &["Cart#recalculate_totals", "--ndjson"]);
    assert_eq!(code, 0, "real owner should resolve: {out}");
    assert!(out.contains("recalculate_totals"), "found it: {out}");

    // a made-up owner must not return that same definition. It used to, at
    // confidence 1.0 — the strongest signal available, on the one query whose
    // constraint had been thrown away.
    let (code, out) = rq(&db, &dir, &["NoSuchClass#recalculate_totals", "--ndjson"]);
    assert_ne!(code, 0, "a bogus owner must not succeed: {out}");
    assert!(
        !out.contains("\"confidence\":1.0"),
        "and never at full confidence: {out}"
    );
    // and it's distinguishable from a name that simply isn't there, since
    // "wrong owner" is the more useful answer of the two
    assert!(
        out.contains("scope_not_found"),
        "reports the scope miss: {out}"
    );
    assert!(out.contains("Shop::Cart"), "says where it does live: {out}");

    let (_, out) = rq(&db, &dir, &["Cart#no_such_method_at_all", "--ndjson"]);
    assert!(
        out.contains("no_match"),
        "an absent name is still a plain miss: {out}"
    );
}

#[test]
fn a_class_is_reachable_by_the_name_of_its_file() {
    let (dir, db) = scratch("pathrecall");
    // the class isn't named after the file, so only path recall can reach it
    fs::write(
        dir.join("billing.rb"),
        "class Invoicer\n  def run\n  end\nend\n",
    )
    .unwrap();
    rq(&db, &dir, &["--index"]);

    let (code, out) = rq(&db, &dir, &["billing", "--ndjson"]);
    assert_eq!(code, 0, "path recall should find it: {out}");
    assert!(out.contains("Invoicer"), "the class in billing.rb: {out}");
}

#[test]
fn a_short_abbreviation_still_reaches_a_longer_name() {
    let (dir, db) = scratch("abbrev");
    fs::write(
        dir.join("a.rb"),
        "class UserAccount\n  def run\n  end\nend\n",
    )
    .unwrap();
    rq(&db, &dir, &["--index"]);

    // `usr` skips letters, so neither an exact nor a prefix match reaches it —
    // this is what the first-character anchor pass exists for
    let (code, out) = rq(&db, &dir, &["usr", "--ndjson"]);
    assert_eq!(code, 0, "short abbreviation should resolve: {out}");
    assert!(
        out.contains("UserAccount"),
        "reached the longer name: {out}"
    );
}

#[test]
fn one_name_declared_in_several_files_is_one_result() {
    let (dir, db) = scratch("reopen");
    // a module reopened across files, the Ruby (and Rust `impl`) reality —
    // four rows for one answer is the opposite of what ranking is for
    fs::write(dir.join("a.rb"), "module Shop\n  module Cart\n  end\nend\n").unwrap();
    fs::write(
        dir.join("b.rb"),
        "module Shop\n  module Cart\n    def add\n      1\n    end\n  end\nend\n",
    )
    .unwrap();
    fs::write(dir.join("c.rb"), "module Shop\n  module Cart\n  end\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);

    let (code, out) = rq(&db, &dir, &["Cart", "--ndjson"]);
    assert_eq!(code, 0, "search failed: {out}");
    assert_eq!(out.lines().count(), 1, "one result for one name: {out}");
    // and the fold is lossless — the other declarations are still reported
    assert!(
        out.contains("\"declarations\":3"),
        "counts the declarations: {out}"
    );
    assert!(out.contains("also_in"), "names where the others are: {out}");
}

#[test]
fn a_non_ascii_name_is_an_exact_match_however_it_is_cased() {
    // the index folds names with Unicode lowercasing; the query must fold the
    // same way, or `über` misses `Über` (and `ÜBER` misses both)
    let (dir, db) = scratch("unicode");
    fs::write(dir.join("a.py"), "class Über:\n    pass\n").unwrap();
    rq(&db, &dir, &["--index"]);
    for query in ["Über", "über", "ÜBER", "übe"] {
        let (code, out) = rq(&db, &dir, &[query, "--ndjson"]);
        assert_eq!(code, 0, "{query}: {out}");
        let row: serde_json::Value = serde_json::from_str(first_line(&out)).expect("ndjson");
        assert_eq!(row["name"], "Über", "{query}: {out}");
        let features = row["features"].to_string();
        assert!(
            features.contains("\"exact\"") || features.contains("\"prefix\""),
            "{query} is a literal match: {out}"
        );
    }
}

#[test]
fn a_typo_still_finds_the_definition() {
    let (dir, db) = scratch("typo");
    fs::write(
        dir.join("a.rb"),
        "class ConnectionPool\n  def checkout\n  end\nend\n",
    )
    .unwrap();
    rq(&db, &dir, &["--index"]);

    // swapped letters and a doubled one both used to be hard misses: every
    // query character has to appear in order for a subsequence match
    for typo in ["connectoin_pool", "connection_poool"] {
        let (code, out) = rq(&db, &dir, &[typo, "--ndjson"]);
        assert_eq!(code, 0, "{typo} should find something: {out}");
        assert!(out.contains("ConnectionPool"), "{typo} finds it: {out}");
    }
    // a real word that simply isn't there is still a definitive miss
    let (code, _) = rq(&db, &dir, &["WidgetFactory", "--ndjson"]);
    assert_ne!(code, 0, "an absent symbol is still a miss");
}

#[test]
fn confidence_and_total_do_not_depend_on_the_limit() {
    let (dir, db) = scratch("confidence");
    let body: String = (0..6).map(|i| format!("class Widget{i}\nend\n")).collect();
    fs::write(dir.join("a.rb"), body).unwrap();
    rq(&db, &dir, &["--index"]);

    // confidence is a comparison against the runner-up, so measuring it over
    // the returned window made `-l 1` unconditionally certain — and that
    // reading is what gates --show
    let conf = |n: &str| {
        let (_, out) = rq(&db, &dir, &["Widget", "--ndjson", "-l", n]);
        out.lines().next().unwrap_or_default().to_string()
    };
    let one = conf("1");
    assert!(
        !one.contains("\"confidence\":1.0"),
        "-l 1 isn't automatically certain: {one}"
    );
    // and the caller can tell how big the set it saw ten of actually was
    assert!(
        one.contains("\"total\":6"),
        "total reports the full match count: {one}"
    );

    // a filter narrows what total counts, but the limit still doesn't cut it
    fs::write(dir.join("b.rb"), "def widget_helper\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);
    for args in [&["class", "Widget"][..], &["Widget", "-k", "class"][..]] {
        let (_, out) = rq(&db, &dir, &[args, &["--ndjson", "-l", "1"]].concat());
        assert!(out.contains("\"total\":6"), "{args:?}: {out}");
    }

    // --explain reaches structured output instead of being silently dropped
    let (_, out) = rq(&db, &dir, &["Widget", "--ndjson", "-e", "-l", "1"]);
    assert!(
        out.contains("\"explain\""),
        "explain is carried in JSON: {out}"
    );
    // in whole points, as the text shows them — not the float the sum is made of
    let row: serde_json::Value = serde_json::from_str(first_line(&out)).expect("ndjson");
    let explain = row["explain"].as_object().expect("explain map");
    assert!(
        explain.contains_key("extent"),
        "a fractional feature: {out}"
    );
    let (_, text) = rq(&db, &dir, &["Widget", "-e", "-l", "1"]);
    for (name, value) in explain {
        let v = value.as_f64().unwrap();
        assert_eq!(v, v.round(), "{name} is whole: {out}");
        assert!(text.contains(&format!("{name} {v}")), "{name} {v}: {text}");
    }
}

#[test]
fn an_unknown_kind_or_lang_is_an_error_not_a_miss() {
    let (dir, db) = scratch("badflag");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);

    // a typo used to come back as a definitive no_match — the one exit code a
    // script is supposed to trust as "this symbol does not exist"
    let (code, out) = rq(&db, &dir, &["Widget", "-k", "banana"]);
    assert_ne!(code, 0, "unknown kind should fail: {out}");
    assert!(
        !out.contains("no_match"),
        "reported as an error, not a miss: {out}"
    );
    let (code, out) = rq(&db, &dir, &["Widget", "-x", "cobol"]);
    assert_ne!(code, 0, "unknown lang should fail: {out}");
    assert!(
        !out.contains("no_match"),
        "reported as an error, not a miss: {out}"
    );
    // an empty one is a prefix of every language, and selects none of them
    for lang in ["", "ruby,"] {
        let (code, _) = rq(&db, &dir, &["Widget", "-x", lang]);
        assert_eq!(code, 64, "-x {lang:?}");
    }
    // a real one still works
    let (code, out) = rq(&db, &dir, &["Widget", "-k", "class"]);
    assert_eq!(code, 0, "known kind still searches: {out}");
}

#[test]
fn usage_counts_searches_by_caller_and_flags() {
    let (dir, db) = scratch("usage");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();

    // nothing recorded yet is an answer, as an empty --status is, and says
    // so on stderr: stdout stays data
    let (code, out, err) = rq_both(&db, &dir, &["--usage"]);
    assert_eq!(
        (code, out.as_str(), err.trim()),
        (0, "", "no usage recorded yet")
    );
    rq(&db, &dir, &["--index"]);

    rq(&db, &dir, &["Widget", "--ndjson"]);
    rq(&db, &dir, &["Widget", "--json", "--all-repos"]);
    rq(&db, &dir, &["NoSuchThing", "--ndjson"]);

    let (code, out) = rq(&db, &dir, &["--usage", "--ndjson"]);
    assert_eq!(code, 0, "usage failed: {out}");
    // the flag set is recorded, so agentic calls are separable from bare ones
    assert!(
        out.contains("\"flags\":\"ndjson\""),
        "bare ndjson row: {out}"
    );
    assert!(
        out.contains("\"flags\":\"json,all-repos\""),
        "flag set recorded in order: {out}"
    );
    // the miss is counted as a search that found nothing, not dropped: the two
    // bare `--ndjson` calls share a row, and one of them found nothing
    assert!(
        out.contains("\"searches\":2") && out.contains("\"misses\":1"),
        "the miss is counted, not dropped: {out}"
    );
    // a definitive miss against a ready index is not a warming one — rq
    // separates them in its exit codes, so the counts must too
    assert!(
        out.contains("\"warming\":0"),
        "an indexed repo's miss isn't counted as warming: {out}"
    );
    assert!(
        out.contains("\"on_complete\":2"),
        "queries against a complete index are counted: {out}"
    );

    // --show counts once whether it prints the body or falls through to the
    // list, which counts on its own exit
    fs::write(dir.join("b.rb"), "class Widgetry\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);
    let (_, shown) = rq(&db, &dir, &["Widget", "--show", "--ndjson"]);
    assert!(shown.contains("\"body\""), "confident --show: {shown}");
    let (_, fell) = rq(&db, &dir, &["Widg", "--show", "--ndjson"]);
    assert!(!fell.contains("\"body\""), "--show fell through: {fell}");
    let (_, out) = rq(&db, &dir, &["--usage", "--ndjson"]);
    let show_row = out
        .lines()
        .find(|l| l.contains("\"flags\":\"ndjson,show\""))
        .unwrap_or_else(|| panic!("no --show row: {out}"));
    assert!(show_row.contains("\"searches\":2"), "{show_row}");

    // a tool that names itself is its own caller, whoever runs it
    let named = [("RQ_CALLER", "Widget-Tool")];
    rq_full(&db, &dir, &["Widget", "--ndjson"], &named, None);
    let (_, out) = rq(&db, &dir, &["--usage", "--ndjson"]);
    assert!(out.contains("\"source\":\"widget-tool\""), "{out}");

    // the caller column fits its longest label, so the counts stay under
    // their headings
    let long = [("RQ_CALLER", "a-caller-name-of-24-char")];
    rq_full(&db, &dir, &["Widget"], &long, None);
    let (_, text) = rq(&db, &dir, &["--usage"]);
    let header = text.lines().next().unwrap();
    let row = text.lines().find(|l| l.contains(long[0].1)).unwrap();
    // where the third column (`found`) ends
    let found_ends = |line: &str| {
        let word = line.split_whitespace().nth(2).unwrap();
        let start = line
            .match_indices(word)
            .map(|(i, _)| i)
            .find(|&i| line[..i].split_whitespace().count() == 2);
        start.unwrap() + word.len()
    };
    assert_eq!(found_ends(row), found_ends(header), "{text}");
}

#[test]
fn usage_counts_each_command_and_the_query_shape() {
    let (dir, db) = scratch("usage-modes");
    fs::write(dir.join("a.rb"), "class Widget\n  def size; end\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    rq(&db, &dir, &["--symbols", "a.rb", "-k", "method", "-J"]);
    rq(&db, &dir, &["--status", "--json"]);
    rq(&db, &dir, &["--completions", "bash"]);
    rq(&db, &dir, &["Widget#size", "--wait", "1s"]);
    rq(&db, &dir, &["Widget.new"]);
    rq(&db, &dir, &["Wid*"]);
    rq(&db, &dir, &["class", "Widget"]);
    rq_stdin(&db, &dir, &["-J"], "Widget\n");

    let (_, out) = rq(&db, &dir, &["--usage", "--ndjson"]);
    let flags: Vec<String> = out
        .lines()
        .map(|l| json(l)["flags"].as_str().unwrap_or_default().to_string())
        .collect();
    for want in [
        "index",
        "symbols,ndjson,kind",
        "status,json",
        "completions",
        "wait,scoped",
        "scoped,new",
        "glob",
        "kind,kind-keyword",
        // a batch warms between its lines; its queries didn't ask --no-wait
        "ndjson,batch",
    ] {
        assert!(
            flags.iter().any(|f| f == want),
            "no {want:?} row: {flags:?}"
        );
    }

    // an outline that found nothing, or no file, is a miss, as a search's is
    let (hit, _) = rq(&db, &dir, &["--symbols", "a.rb"]);
    let (none, _) = rq(&db, &dir, &["--symbols", "a.rb", "-k", "struct"]);
    let (absent, _) = rq(&db, &dir, &["--symbols", "nosuch.rb"]);
    // a usage error is neither: not counted, as a search's isn't
    fs::create_dir(dir.join("sub")).unwrap();
    let (wrong, _) = rq(&db, &dir, &["--symbols", "sub"]);
    assert_eq!((hit, none, absent, wrong), (0, 1, 66, 64));
    let (_, out) = rq(&db, &dir, &["--usage", "--ndjson"]);
    let row = |flags: &str| {
        out.lines()
            .map(json)
            .find(|r| r["flags"] == flags)
            .unwrap_or_else(|| panic!("no {flags:?} row: {out}"))
    };
    assert_eq!(
        (&row("symbols")["searches"], &row("symbols")["misses"]),
        (&2.into(), &1.into()),
        "{out}"
    );
    assert_eq!(row("symbols,kind")["misses"], 1, "{out}");
}

#[test]
fn index_a_subset_of_a_repo() {
    let (dir, db) = scratch("subset");
    fs::create_dir_all(dir.join("app/services")).unwrap();
    fs::create_dir_all(dir.join("app/models")).unwrap();
    fs::write(dir.join("app/services/charge.rb"), "class Charge\nend\n").unwrap();
    fs::write(dir.join("app/models/account.rb"), "class Account\nend\n").unwrap();
    // a git repo, so a search won't live-scan the whole tree (defeating the point)
    git_init(&dir);

    // seed only the services subtree: this run indexes just that, and
    // coverage stays warming (a seed, not a fence)
    let (code, out) = rq(&db, &dir, &["--index", "--path", "app/services", "-J"]);
    assert_eq!(code, 0, "subset index failed: {out}");
    assert!(out.contains("\"scope\":\"subtree\""), "seed marker: {out}");
    assert!(out.contains("\"files\":1"), "seeded one file: {out}");
    let (_, status) = rq(&db, &dir, &["--status", "--ndjson"]);
    assert!(
        status.contains("\"status\":\"warming\""),
        "a seed leaves coverage warming: {status}"
    );

    // the seeded subtree is searchable, with a repo-relative path
    let (code, out) = rq(&db, &dir, &["charge", "--ndjson"]);
    assert_eq!(code, 0, "charge search failed: {out}");
    assert!(
        out.contains("\"file\":\"app/services/charge.rb\""),
        "subset hit: {out}"
    );

    // a symbol outside the seed: warming continues over the rest of the repo,
    // finds it, and persists it
    let (code, out) = rq(&db, &dir, &["account", "--ndjson"]);
    assert_eq!(code, 0, "warming finds the unseeded symbol: {out}");
    assert!(
        out.contains("\"file\":\"app/models/account.rb\""),
        "warm hit: {out}"
    );
    let (_, status) = rq(&db, &dir, &["--status", "--ndjson"]);
    assert!(
        status.contains("\"files\":2"),
        "warming persisted the rest: {status}"
    );
}

#[test]
fn positional_paths_filter_like_rg() {
    let (dir, db) = scratch("pospath");
    fs::create_dir_all(dir.join("app/services")).unwrap();
    fs::create_dir_all(dir.join("app/models")).unwrap();
    fs::write(
        dir.join("app/services/widget.rb"),
        "class WidgetService\nend\n",
    )
    .unwrap();
    fs::write(dir.join("app/models/widget.rb"), "class Widget\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);

    // path given positionally after the query, rg-style
    let (code, out) = rq(&db, &dir, &["widget", "app/services", "--ndjson"]);
    assert_eq!(code, 0, "positional-path search failed: {out}");
    assert!(
        out.contains("app/services/widget.rb"),
        "services hit kept: {out}"
    );
    assert!(
        !out.contains("app/models/widget.rb"),
        "models hit filtered out: {out}"
    );
}

#[test]
fn kind_filter_scopes_by_symbol_kind() {
    let (dir, db) = scratch("kind");
    fs::write(dir.join("a.rb"), "class Charge\n  def charge\n  end\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);

    // both a class and a method match "charge"
    let (_, out) = rq(&db, &dir, &["charge", "--ndjson"]);
    assert!(out.contains("\"kind\":\"class\""), "class present: {out}");
    assert!(out.contains("\"kind\":\"method\""), "method present: {out}");

    // -k m (shortcut for method) keeps only the method
    let (code, out) = rq(&db, &dir, &["charge", "-k", "m", "--ndjson"]);
    assert_eq!(code, 0, "kind search failed: {out}");
    assert!(out.contains("\"kind\":\"method\""), "method kept: {out}");
    assert!(
        !out.contains("\"kind\":\"class\""),
        "class filtered out: {out}"
    );
}

#[test]
fn kind_type_means_any_named_type() {
    let (dir, db) = scratch("kind-type");
    fs::write(
        dir.join("a.rs"),
        "pub struct Gizmo;
pub type GizmoRef = Gizmo;
pub enum Mode { Gizmos }
fn gizmo() {}
",
    )
    .unwrap();
    rq(&db, &dir, &["--index"]);

    // `type` is an alias or a struct; `alias` only the alias
    let (code, out) = rq(&db, &dir, &["giz", "-k", "type", "--ndjson"]);
    assert_eq!(code, 0, "kind search failed: {out}");
    assert!(out.contains("\"name\":\"GizmoRef\""), "alias kept: {out}");
    assert!(out.contains("\"name\":\"Gizmo\""), "struct kept: {out}");
    assert!(!out.contains("\"kind\":\"function\""), "fn dropped: {out}");
    let (_, out) = rq(&db, &dir, &["giz", "-k", "alias", "--ndjson"]);
    assert!(!out.contains("\"name\":\"Gizmo\""), "struct dropped: {out}");
    let (_, out) = rq(&db, &dir, &["Gizmos", "-k", "member", "--ndjson"]);
    assert!(out.contains("\"kind\":\"variant\""), "variant found: {out}");
}

#[test]
fn kind_constant_selects_constants_across_languages() {
    let (dir, db) = scratch("kind-const");
    fs::write(
        dir.join("limits.go"),
        "package limits\n\nconst MaxRetries = 3\n\nfunc MaxRetriesFor() int { return MaxRetries }\n",
    )
    .unwrap();
    fs::write(
        dir.join("limits.py"),
        "MAX_RETRIES = 3\n\ndef max_retries_for():\n    return MAX_RETRIES\n",
    )
    .unwrap();
    fs::write(
        dir.join("limits.ts"),
        "export const retryLimit = 3;\n\nexport function retryLimitFor() {\n  return retryLimit;\n}\n",
    )
    .unwrap();
    rq(&db, &dir, &["--index"]);

    for (query, lang) in [
        ("MaxRetries", "go"),
        ("MAX_RETRIES", "python"),
        ("retryLimit", "typescript"),
    ] {
        let (code, out) = rq(&db, &dir, &[query, "-k", "constant", "--ndjson"]);
        assert_eq!(code, 0, "{lang} constant search failed: {out}");
        assert!(
            out.contains(&format!("\"kind\":\"constant\",\"language\":\"{lang}\"")),
            "{lang} constant kept: {out}"
        );
        assert!(
            !out.contains("\"kind\":\"function\""),
            "{lang} function filtered: {out}"
        );
    }
}

#[test]
fn generated_code_ranks_below_hand_written_code() {
    let (dir, db) = scratch("generated");
    // the generated file's name even matches the query, as stringer's do
    fs::write(
        dir.join("kind_string.go"),
        "// Code generated by \"stringer -type=Kind\"; DO NOT EDIT.\n\npackage shop\n\nfunc (i Kind) String() string {\n\treturn \"\"\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("widget.go"),
        "package shop\n\ntype Widget struct{}\n\nfunc (w Widget) String() string {\n\treturn \"\"\n}\n",
    )
    .unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    let first = |db: &Path| first_line(&rq(db, &dir, &["String", "--ndjson"]).1).to_string();
    assert!(first(&db).contains("widget.go"), "{}", first(&db));

    // An index from before v19 never read the header. Upgrading queues every
    // file for re-extraction (the store's migration tests cover the ladder);
    // this is that queued state, and the next pass picks the marker up.
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "UPDATE files SET generated = 0, content_hash = 'stale:' || content_hash; \
             UPDATE checkout_files SET mtime = NULL;",
        )
        .unwrap();
    }
    rq(&db, &dir, &["--index"]);
    assert!(first(&db).contains("widget.go"), "{}", first(&db));
}

#[test]
fn an_index_from_before_constants_gains_them_on_the_next_search() {
    let (dir, db) = scratch("v14");
    fs::write(
        dir.join("limits.go"),
        "package limits\n\nconst MaxRetries = 3\n\nfunc Build() {}\n",
    )
    .unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);

    // what a v13 binary left behind, as v14 queued it (the store's migration
    // tests cover the ladder): the same file, no constant, stamps forgotten
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "DELETE FROM symbols WHERE kind = 'constant'; \
             UPDATE files SET content_hash = 'stale:' || content_hash; \
             UPDATE checkout_files SET mtime = NULL; \
             UPDATE coverage SET status = 'warming';",
        )
        .unwrap();
    }

    // The repo is warming. A search that the old rows can't answer then holds
    // for the in-process warm (detach is off here), which re-parses the file
    // the migration un-stamped.
    let (code, out) = rq(&db, &dir, &["MaxRetries", "--ndjson"]);
    assert_eq!(code, 0, "constant found after the upgrade: {out}");
    assert!(
        first_line(&out).contains("\"kind\":\"constant\""),
        "constant ranks first: {out}"
    );
    let (_, status) = rq(&db, &dir, &["--status", "--json"]);
    assert!(
        status.contains("\"status\": \"complete\""),
        "the sweep completed: {status}"
    );
}

#[test]
fn first_query_warms_the_index_without_an_explicit_reindex() {
    // A git repo that was never explicitly indexed: the first query opportunistically
    // warms the index (time-bounded) and still answers.
    let (dir, db) = scratch("warm");
    git_init(&dir);
    fs::write(dir.join("widget.rb"), "class Widget\nend\n").unwrap();

    let (code, out) = rq(&db, &dir, &["widget", "--ndjson"]);
    assert_eq!(code, 0, "cold search failed: {out}");
    assert!(out.contains("\"name\":\"Widget\""), "result present: {out}");
}

#[test]
fn explicitly_indexes_and_recognizes_a_non_git_directory() {
    // A non-git directory (no git_init): you can still index it explicitly, and
    // a later search recognizes it as the current repo and self-heals.
    let (dir, db) = scratch("nongit");
    fs::write(dir.join("widget.rb"), "class Widget\nend\n").unwrap();

    let (code, out) = rq(&db, &dir, &["--index"]);
    assert_eq!(code, 0, "index of a non-git dir failed: {out}");

    let (code, out) = rq(&db, &dir, &["widget", "--ndjson"]);
    assert_eq!(code, 0, "search failed: {out}");
    assert!(out.contains("\"name\":\"Widget\""), "result present: {out}");
    // recognized as the current repo → the current-repo boost applies
    assert!(
        out.contains("current_repo"),
        "current-repo boost applied: {out}"
    );
}

#[test]
fn lang_filter_scopes_by_language() {
    let (dir, db) = scratch("lang");
    fs::write(dir.join("widget.rb"), "class Widget\nend\n").unwrap();
    fs::write(dir.join("widget.rs"), "pub struct Widget {}\n").unwrap();
    rq(&db, &dir, &["--index"]);

    // both languages match "widget"
    let (_, out) = rq(&db, &dir, &["widget", "--ndjson"]);
    assert!(out.contains("\"language\":\"ruby\""), "ruby present: {out}");
    assert!(out.contains("\"language\":\"rust\""), "rust present: {out}");

    // -x rs keeps only rust
    let (code, out) = rq(&db, &dir, &["widget", "-x", "rs", "--ndjson"]);
    assert_eq!(code, 0, "lang search failed: {out}");
    assert!(out.contains("\"language\":\"rust\""), "rust kept: {out}");
    assert!(
        !out.contains("\"language\":\"ruby\""),
        "ruby filtered: {out}"
    );

    // -x r matches ruby + rust (prefix match) — both kept
    let (_, out) = rq(&db, &dir, &["widget", "-x", "r", "--ndjson"]);
    assert!(
        out.contains("\"language\":\"ruby\"") && out.contains("\"language\":\"rust\""),
        "both kept for -x r: {out}"
    );

    // spelled out keeps only that language
    let (_, out) = rq(&db, &dir, &["widget", "-x", "ruby", "--ndjson"]);
    assert!(out.contains("\"language\":\"ruby\""), "ruby kept: {out}");
    assert!(
        !out.contains("\"language\":\"rust\""),
        "rust filtered: {out}"
    );

    // -x py matches neither → no results
    let (code, out) = rq(&db, &dir, &["widget", "-x", "py", "--ndjson"]);
    assert_ne!(code, 0, "no python here, should exit non-zero");
    assert!(
        out.contains("\"status\":\"no_match\""),
        "a definitive miss reports no_match: {out}"
    );
}

#[test]
fn searching_from_a_subdirectory_uses_the_repo_root() {
    // Regression: warming/indexing must key off the repo root, not the cwd. A
    // search run from a subdirectory previously re-keyed the same repo under
    // subdir-relative paths and a fresh checkout root, so the reconcile and
    // staleness revalidation forgot everything indexed from the root.
    let (dir, db) = scratch("subdir");
    git_init(&dir);
    let sub = dir.join("nested");
    fs::create_dir_all(&sub).unwrap();
    fs::write(dir.join("top.rb"), "class TopWidget\nend\n").unwrap();
    fs::write(sub.join("deep.rb"), "class DeepWidget\nend\n").unwrap();

    // index the whole repo from its root — paths are repo-root-relative
    let (code, _) = rq(&db, &dir, &["--index"]);
    assert_eq!(code, 0);
    let (_, out) = rq(&db, &dir, &["DeepWidget"]);
    assert!(out.contains("nested/deep.rb"), "root-relative path: {out}");

    // searching from the subdirectory must reuse the same repo, not fork a new
    // one keyed at the subdir — the top-level symbol stays found, and there's
    // still exactly one repository with both files.
    let (_, out) = rq(&db, &sub, &["TopWidget"]);
    assert!(
        out.contains("TopWidget"),
        "top symbol found from subdir: {out}"
    );
    let (_, status) = rq(&db, &dir, &["--status"]);
    assert_eq!(
        status.lines().filter(|l| !l.starts_with("index:")).count(),
        1,
        "one repo, not re-keyed: {status}"
    );
    assert!(status.contains("2 files"), "both files retained: {status}");
}

#[test]
fn warming_a_committed_repo_indexes_tracked_source() {
    // A committed git repo enumerates candidates from `git ls-files` (reading
    // git's index) instead of walking the filesystem — the path that keeps a huge
    // repo from burning its warm budget on a non-source tree. The tracked source
    // is found on the first search; a non-source file is ignored.
    let (dir, db) = scratch("gitwarm");
    fs::create_dir_all(dir.join("lib")).unwrap();
    fs::write(dir.join("lib/widget.rb"), "class Widget\nend\n").unwrap();
    fs::write(dir.join("README.md"), "# docs, not source\n").unwrap();
    git_init_commit(&dir);

    let (code, out) = rq(&db, &dir, &["Widget"]);
    assert_eq!(code, 0, "warmed search failed: {out}");
    assert!(
        out.contains("lib/widget.rb"),
        "tracked source warmed: {out}"
    );
}

#[test]
fn a_cold_repo_blocks_to_an_answer_instead_of_a_false_miss() {
    // The core fix: a query against an unindexed repo would otherwise hit the
    // bounded budget and see a *false* "no matches" while the symbol sits
    // unindexed. With a tiny answer budget the old bounded path gives up first;
    // now the query blocks and keeps indexing until the answer appears. This is
    // the *programmatic* (--json, non-TTY) path — correctness for agents/scripts,
    // no progress UI.
    let (dir, db) = scratch("block-json");
    fs::write(dir.join("widget.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&dir);

    let run = rq_cmd(&db, &dir)
        .env_remove("RQ_WARM_DETACH")
        .args(["Widget", "--json"])
        .env("RQ_ANSWER_BUDGET_MS", "1") // bounded path would give up immediately
        .output()
        .expect("run rq");
    let out = String::from_utf8_lossy(&run.stdout);
    assert!(
        run.status.success(),
        "a programmatic query should block until it finds the symbol; \
         stdout={out:?} stderr={:?}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(out.contains("widget.rb"), "found in the right file: {out}");
}

#[test]
fn an_interactive_cold_repo_shows_progress_and_finds_the_answer() {
    // The human path: forcing interactive turns on the stderr heads-up + Ctrl-C
    // handling, but the blocking-until-answered behavior is the same as --json.
    let (dir, db) = scratch("block-tty");
    fs::write(dir.join("widget.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&dir);

    let run = rq_cmd(&db, &dir)
        .env_remove("RQ_WARM_DETACH")
        .args(["Widget"])
        .env("RQ_ANSWER_BUDGET_MS", "1")
        .env("RQ_ASSUME_INTERACTIVE", "1") // pretend a TTY
        .output()
        .expect("run rq");
    let out = String::from_utf8_lossy(&run.stdout);
    assert!(run.status.success(), "should find the symbol: {out:?}");
    assert!(out.contains("widget.rb"), "found in the right file: {out}");
}

#[test]
fn an_incomplete_index_reports_an_indeterminate_miss_not_a_definitive_one() {
    // A miss while the index is still warming is "not yet", not "absent". Capping
    // the pass below the repo size keeps coverage "warming", so a query for a
    // symbol that isn't in the indexed slice must exit 2 (indeterminate) — letting
    // an agent retry rather than conclude the symbol doesn't exist.
    let (dir, db) = scratch("indeterminate");
    for i in 0..20 {
        fs::write(
            dir.join(format!("m{i:02}.rb")),
            format!("class Widget{i}\nend\n"),
        )
        .unwrap();
    }
    git_init_commit(&dir);

    let run = rq_cmd(&db, &dir)
        .env_remove("RQ_WARM_DETACH")
        .args(["Nonexistent", "--json"])
        .env("RQ_COLLECT_CAP", "5") // one pass can't finish → stays "warming"
        .output()
        .expect("run rq");
    let out = String::from_utf8_lossy(&run.stdout);
    assert!(
        out.contains("\"status\": \"warming\""),
        "an incomplete-index miss reports warming in JSON: {out:?}"
    );
    assert_eq!(
        run.status.code(),
        Some(2),
        "an incomplete-index miss is indeterminate (exit 2), not definitive"
    );
}

#[test]
fn a_cold_search_finds_a_symbol_beyond_what_one_pass_parses() {
    // The file naming the query is indexed ahead of walk order, so the first
    // search answers even when the pass is capped short of it — by a method
    // whose name is nowhere in its path.
    let (dir, db) = scratch("demand");
    for i in 0..20 {
        fs::write(
            dir.join(format!("m{i:02}.rb")),
            format!("class M{i}\nend\n"),
        )
        .unwrap();
    }
    fs::write(
        dir.join("m19.rb"),
        "class M19\n  def render_totals\n  end\nend\n",
    )
    .unwrap();
    git_init_commit(&dir);

    let run = rq_cmd(&db, &dir)
        .args(["M19#render_totals", "--json"])
        .env("RQ_COLLECT_CAP", "2")
        .output()
        .expect("run rq");
    let out = String::from_utf8_lossy(&run.stdout);
    assert_eq!(
        run.status.code(),
        Some(0),
        "answered on the first search: {out}"
    );
    assert!(out.contains("m19.rb"), "found in the right file: {out}");
}

#[test]
fn no_wait_returns_without_blocking_on_a_rebuild() {
    // `--no-wait` is the agent/script escape hatch: a query issued while the index
    // is (re)building must answer from the committed index *now*, never
    // block-until-answered on the writer. A default programmatic miss on an
    // incomplete index blocks up to the wait budget before giving up (see
    // `an_incomplete_index_reports_an_indeterminate_miss_not_a_definitive_one`);
    // here the wait budget is 10 minutes, so if --no-wait blocked at all this test
    // would hang. It returns at once instead — an honest `warming` miss (exit 2,
    // "retry"), not a multi-minute hang and not a false definitive absence.
    let (dir, db) = scratch("no-wait");
    fs::write(dir.join("widget.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&dir);

    // Both spellings must return at once (not block): the bare flag and its
    // duration form `--wait 0`. RQ_WAIT_BUDGET_MS is 10 minutes throughout, so a
    // block on either would hang the test.
    for flags in [["--no-wait"].as_slice(), ["--wait", "0"].as_slice()] {
        let mut args = vec!["Nonexistent", "--json"];
        args.extend_from_slice(flags);
        let run = rq_cmd(&db, &dir)
            .args(&args)
            .envs(NO_CHILD) // the index stays incomplete across both runs
            .env("RQ_WAIT_BUDGET_MS", "600000") // a block, if it happened, would hang the test
            .output()
            .expect("run rq");
        let out = String::from_utf8_lossy(&run.stdout);
        assert!(
            out.contains("\"status\": \"warming\""),
            "{flags:?} miss on a not-yet-complete index reports warming (retry), \
             not a block or a false absence: {out:?}"
        );
        assert_eq!(
            run.status.code(),
            Some(2),
            "{flags:?} miss on an incomplete index is indeterminate (exit 2)"
        );
    }
}

#[test]
fn symbols_outlines_a_file_in_line_order() {
    let (dir, db) = scratch("symbols");
    fs::write(
        dir.join("widget.rb"),
        "class Widget\n  def build\n  end\n  def render\n  end\nend\n",
    )
    .unwrap();
    fs::write(dir.join("other.rb"), "class Other\nend\n").unwrap();
    git_init_commit(&dir);

    // ndjson outline: the file's symbols, in line order, with kind/parent/signature.
    let (code, out) = rq(&db, &dir, &["--symbols", "widget.rb", "--ndjson"]);
    assert_eq!(code, 0, "symbols failed: {out}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 3, "class + two methods: {out}");
    assert!(
        first_line(&out).contains("\"name\":\"Widget\""),
        "class first: {out}"
    );
    assert!(out.contains("\"name\":\"build\""), "build present: {out}");
    assert!(
        out.contains("\"parent\":\"Widget\""),
        "method nests under class: {out}"
    );
    assert!(
        out.contains("\"signature\":\"def build\""),
        "signature read: {out}"
    );
    // scoped to the named file only
    assert!(!out.contains("Other"), "other file excluded: {out}");

    // --kind filters the outline to just methods (drops the class).
    let (code, out) = rq(
        &db,
        &dir,
        &["--symbols", "widget.rb", "-k", "method", "--ndjson"],
    );
    assert_eq!(code, 0, "filtered symbols failed: {out}");
    assert_eq!(out.lines().count(), 2, "two methods only: {out}");
    assert!(
        !out.contains("\"name\":\"Widget\""),
        "class filtered out: {out}"
    );

    // a file that defines nothing (of that kind) is a miss, as a search's is
    let (code, out) = rq(
        &db,
        &dir,
        &["--symbols", "other.rb", "-k", "method", "--json"],
    );
    assert!(
        code != 0 && out.contains("\"status\": \"no_match\""),
        "{out}"
    );
}

#[test]
fn a_class_method_says_it_is_one_everywhere_a_result_is_printed() {
    let (dir, db) = scratch("singleton");
    fs::create_dir_all(dir.join("lib")).unwrap();
    fs::write(
        dir.join("lib/widget.rb"),
        "class Widget\n  def self.clock\n    Clock.new\n  end\n  class << self\n    private\n    def register(name)\n      name\n    end\n  end\n  def size\n  end\n  def self.hidden_build\n  end\n  private_class_method :hidden_build\nend\n",
    )
    .unwrap();
    git_init_commit(&dir);

    // --symbols: true on the class's own methods, omitted (never false or
    // null) on everything else
    let (code, out) = rq(&db, &dir, &["--symbols", "lib/widget.rb", "--ndjson"]);
    assert_eq!(code, 0, "{out}");
    let rows: Vec<serde_json::Value> = out
        .lines()
        .map(|l| serde_json::from_str(l).expect("ndjson line"))
        .collect();
    let row = |name: &str| rows.iter().find(|r| r["name"] == name).unwrap().clone();
    assert_eq!(row("clock")["singleton"], true, "{out}");
    assert_eq!(row("register")["singleton"], true, "{out}");
    assert_eq!(row("register")["visibility"], "private", "{out}");
    assert!(row("size").get("singleton").is_none(), "{out}");
    assert!(row("Widget").get("singleton").is_none(), "{out}");
    // `private_class_method` hides a class method after its def
    assert_eq!(row("hidden_build")["singleton"], true, "{out}");
    assert_eq!(row("hidden_build")["visibility"], "private", "{out}");

    // a search hit, --json and batch alike
    let (code, out) = rq(&db, &dir, &["register", "--json"]);
    assert_eq!(code, 0, "{out}");
    let hits: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(hits[0]["singleton"], true, "{out}");
    let (code, out) = rq_stdin(&db, &dir, &["-J", "-l", "1"], "clock\nsize\n");
    assert_eq!(code, 0, "{out}");
    let rows: Vec<serde_json::Value> = out
        .lines()
        .map(|l| serde_json::from_str(l).expect("ndjson line"))
        .collect();
    let answer = |q: &str| rows.iter().find(|r| r["query"] == q).unwrap().clone();
    assert_eq!(answer("clock")["singleton"], true, "{out}");
    assert!(answer("size").get("singleton").is_none(), "{out}");

    // text says so where it names the kind
    let (code, out) = rq(&db, &dir, &["--symbols", "lib/widget.rb"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("singleton method clock · Widget"), "{out}");
    assert!(out.contains("  method size · Widget"), "{out}");
}

#[test]
fn symbols_reflects_the_file_as_it_is_on_disk_now() {
    // On a complete index the outline must track the file itself — an edit, a
    // brand-new untracked file, a deletion — without a repo-wide re-index.
    let (dir, db) = scratch("symbols-fresh");
    fs::write(dir.join("widget.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);

    fs::write(
        dir.join("widget.rb"),
        "class Widget\n  def added\n  end\nend\n",
    )
    .unwrap();
    let (code, out) = rq(&db, &dir, &["--symbols", "widget.rb", "--ndjson"]);
    assert!(
        code == 0 && out.contains("\"name\":\"added\""),
        "edit shows: {out}"
    );

    fs::write(dir.join("fresh.rb"), "class Fresh\nend\n").unwrap();
    let (code, out) = rq(&db, &dir, &["--symbols", "fresh.rb", "--ndjson"]);
    assert!(
        code == 0 && out.contains("\"name\":\"Fresh\""),
        "new file shows: {out}"
    );

    fs::remove_file(dir.join("widget.rb")).unwrap();
    let (code, out) = rq(&db, &dir, &["--symbols", "widget.rb", "--ndjson"]);
    assert_ne!(code, 0, "a deleted file has no outline: {out}");
    assert!(!out.contains("Widget"), "no stale rows: {out}");

    let (code, out) = rq(&db, &dir, &["--symbols", "notes.txt", "--ndjson"]);
    assert_ne!(code, 0, "an unsupported file has no outline: {out}");
}

#[test]
fn symbols_outlines_its_file_on_a_cold_repo_too_big_for_one_pass() {
    // The named file is indexed first however far the pass gets — including a
    // short name that looks nothing like its own path.
    let (dir, db) = scratch("symbols-cold");
    for i in 0..20 {
        fs::write(
            dir.join(format!("m{i:02}.rb")),
            format!("class M{i}\nend\n"),
        )
        .unwrap();
    }
    git_init_commit(&dir);

    let out = rq_cmd(&db, &dir)
        .args(["--symbols", "m19.rb", "--ndjson"])
        .env("RQ_COLLECT_CAP", "2")
        .output()
        .expect("run rq");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && text.contains("\"name\":\"M19\""),
        "the file is outlined: {text}"
    );
}

#[test]
fn a_batch_with_no_queries_prints_nothing_and_matches_nothing() {
    // Piped stdin is a batch, whose stdout a program parses as NDJSON: help
    // there would be the one line that isn't JSON. (`rq` at a terminal shows it.)
    let (dir, db) = scratch("help");
    for stdin in [None, Some(""), Some("\n  \n\n")] {
        let (code, out, err) = rq_full(&db, &dir, &[], &[], stdin);
        assert_eq!((code, out.as_str()), (1, ""), "{stdin:?}");
        assert!(err.contains("--help"), "stderr points at help: {err}");
    }
}

#[test]
fn detached_warm_finishes_coverage_in_the_background() {
    let (dir, db) = scratch("detach");
    for i in 0..30 {
        fs::write(
            dir.join(format!("f{i:02}.rb")),
            format!("class K{i:02}\nend\n"),
        )
        .unwrap();
    }
    git_init_commit(&dir);

    // Cap each in-process pass tiny so the answering query can't finish the
    // sweep itself; detached warming (on) must pick up the remainder. The
    // child inherits the cap, so it needs several passes — exercising its
    // sweep-until-complete loop too.
    let out = rq_cmd(&db, &dir)
        .args(["K00"])
        .env("RQ_WARM_DETACH", "1")
        .env("RQ_COLLECT_CAP", "5")
        .output()
        .expect("run rq");
    assert!(
        out.status.success(),
        "search failed: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    // the detached child completes the sweep with no further queries
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let (_, status) = rq(&db, &dir, &["--status", "--ndjson"]);
        if status.contains("\"status\":\"complete\"") && status.contains("\"files\":30") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "detached warm never completed: {status}"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

/// Run the binary with queries piped on stdin, returning stdout.
fn rq_stdin(db: &Path, cwd: &Path, args: &[&str], stdin: &str) -> (i32, String) {
    use std::io::Write;
    let mut child = rq_cmd(db, cwd)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("run rq");
    child
        .stdin
        .take()
        .expect("stdin piped")
        .write_all(stdin.as_bytes())
        .expect("write queries");
    let out = child.wait_with_output().expect("rq exits");
    (
        common::code(&out),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[test]
fn batch_answers_every_piped_query_and_says_which_is_which() {
    // One process, many questions: each row has to name the query it answers,
    // or a caller can't tell whose results are whose.
    let (dir, db) = scratch("batch");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    fs::write(dir.join("b.rb"), "class Gadget\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);

    let (code, out) = rq_stdin(
        &db,
        &dir,
        &["-J", "-l", "1"],
        "widget\ngadget\nnosuchthing\n",
    );
    assert_eq!(code, 0, "a batch that found something exits 0: {out}");

    let rows: Vec<serde_json::Value> = out
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("ndjson line"))
        .collect();
    let for_query = |q: &str| {
        rows.iter()
            .find(|r| r["query"] == q)
            .unwrap_or_else(|| panic!("no row for {q}: {out}"))
            .clone()
    };
    assert_eq!(for_query("widget")["name"], "Widget");
    assert_eq!(for_query("gadget")["name"], "Gadget");
    // a miss is reported, not silently dropped — otherwise it's
    // indistinguishable from a query that never ran
    assert_eq!(for_query("nosuchthing")["status"], "no_match");
}

#[test]
fn a_miss_in_an_indexed_tree_outside_git_is_definitive() {
    // No git to ask whether the tree moved: rq compares it with the index.
    // Unchanged, a miss is absent (1), every time; it used to say `warming`
    // (2) forever, with nothing pending.
    let (dir, db) = scratch("nongit-miss");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);
    let prod = [("RQ_WARM_DETACH", "wait")];
    for _ in 0..2 {
        let (code, out, _) = rq_full(&db, &dir, &["Nosuch", "--json"], &prod, None);
        assert_eq!(
            (code, json(&out)["status"].as_str()),
            (1, Some("no_match")),
            "{out}"
        );
    }
    // an edit is pending work: the miss says retry, and the retry finds it
    fs::write(dir.join("b.rb"), "class Nosuch\nend\n").unwrap();
    let (code, out, _) = rq_full(&db, &dir, &["Gadget", "--json"], &prod, None);
    assert_eq!(
        (code, json(&out)["status"].as_str()),
        (2, Some("warming")),
        "{out}"
    );
    let (code, out, _) = rq_full(&db, &dir, &["Nosuch", "--json"], &prod, None);
    assert_eq!(code, 0, "{out}");
}

#[test]
fn reach_is_decided_once_over_indexed_and_live_scanned_matches() {
    // An indexed repo holding Ruby and TS, and an untracked dir scanned live:
    // the anchor's reach must lift the TS beside it as much as the indexed TS.
    let (dir, db) = scratch("reach-live");
    let (mix, loose) = (dir.join("mix"), dir.join("loose"));
    fs::create_dir_all(&mix).unwrap();
    fs::create_dir_all(&loose).unwrap();
    fs::write(
        mix.join("a.rb"),
        "class Gizmo\n  def widget_parsing\n  end\nend\n",
    )
    .unwrap();
    fs::write(mix.join("b.ts"), "export function widgetParsing() {}\n").unwrap();
    git_init_commit(&mix);
    rq(&db, &mix, &["--index"]);
    fs::write(loose.join("c.ts"), "export function widgetParsingg() {}\n").unwrap();
    fs::write(
        loose.join("d.ts"),
        "import x from \"y\";\nwidgetParsin();\n",
    )
    .unwrap();

    let (code, out) = rq(
        &db,
        &loose,
        &["wdgtParsing", "--anchor", "d.ts:2", "--ndjson"],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(top_file(&out), "c.ts", "{out}");
}

/// The live scan's rows are kept when an indexed file is searched for again, and
/// with them that the anchor's reach had split the matches.
#[test]
fn searching_again_keeps_the_reach_a_live_scan_split() {
    let (dir, db) = scratch("reach-again");
    let (repo, loose) = (dir.join("repo"), dir.join("loose"));
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&loose).unwrap();
    let settle = |n: u8| format!("export function settle() {{\n  return {n};\n}}\n");
    let indexed = repo.join("b.ts");
    fs::write(&indexed, settle(1)).unwrap();
    git_init_commit(&repo);
    rq(&db, &repo, &["--index"]);
    // only the scan sees a language the anchor can't reach
    fs::write(loose.join("c.ts"), settle(2)).unwrap();
    fs::write(loose.join("c.rb"), "def settle\n  1\nend\n").unwrap();
    fs::write(loose.join("d.ts"), "settle();\n").unwrap();

    let args = ["--show", "settle", "-l", "0", "--anchor", "d.ts:1", "-J"];
    let ranked = || {
        let (code, out, err) = rq_full(&db, &loose, &args, &NO_CHILD, None);
        assert_eq!(code, 0, "{err}");
        let rows: Vec<_> = out.lines().map(json).collect();
        (rows.iter().map(|r| r["file"].as_str().unwrap().to_string())).collect::<Vec<_>>()
    };
    assert_eq!(ranked(), ["c.ts", "b.ts", "c.rb"]);
    // under its old mtime, so it's found changed only when its body is read
    let mtime = fs::metadata(&indexed).unwrap().modified().unwrap();
    fs::write(&indexed, format!("// a\n{}", settle(1))).unwrap();
    let file = fs::File::options().write(true).open(&indexed).unwrap();
    file.set_modified(mtime).unwrap();
    assert_eq!(ranked(), ["c.ts", "b.ts", "c.rb"]);
}

#[test]
fn no_wait_outside_git_and_unindexed_is_a_plain_miss() {
    // nothing indexes a dir rq doesn't track: the live scan is the answer
    let (dir, db) = scratch("nongit-unindexed-nowait");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    for args in [["Nosuch", "--json"], ["Nosuch", "--no-wait"]] {
        let (code, out) = rq(&db, &dir, &args);
        assert_eq!(code, 1, "{args:?}: {out}");
    }
    let (code, out) = rq(&db, &dir, &["Widget", "--no-wait"]);
    assert_eq!(code, 0, "{out}");
}

#[test]
fn symbols_outlines_a_file_in_a_dir_rq_does_not_track() {
    let (dir, db) = scratch("nongit-symbols");
    fs::write(dir.join("a.rb"), "class Widget\n  def size; end\nend\n").unwrap();
    let (code, out) = rq(&db, &dir, &["--symbols", "a.rb", "--ndjson"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("\"size\""), "{out}");
}

#[test]
fn symbols_on_an_ignored_file_outside_git_reads_it_without_indexing_it() {
    let (dir, db) = scratch("nongit-symbols-ignored");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    fs::write(dir.join(".ignore"), "skip.rb\n").unwrap();
    fs::write(dir.join("skip.rb"), "class Skipped\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);

    let (code, out) = rq(&db, &dir, &["--symbols", "skip.rb", "--ndjson"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("\"Skipped\""), "{out}");
    // stored, the walk that skips it would read the tree as moved
    let prod = [("RQ_WARM_DETACH", "wait")];
    for query in ["Nosuch", "Skipped"] {
        let (code, out, _) = rq_full(&db, &dir, &[query, "--json"], &prod, None);
        assert_eq!(code, 1, "{query}: {out}");
    }
}

#[test]
fn a_file_rq_cannot_decode_or_open_does_not_keep_a_tree_warming() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, db) = scratch("nongit-unreadable");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    fs::write(dir.join("latin.rb"), b"# \xe9 latin-1\nclass Gadget\nend\n").unwrap();
    let locked = dir.join("locked.rb");
    fs::write(&locked, "class Locked\nend\n").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    rq(&db, &dir, &["--index"]);
    let prod = [("RQ_WARM_DETACH", "wait")];

    let (code, out, _) = rq_full(&db, &dir, &["Gadget", "--json"], &prod, None);
    assert_eq!(code, 0, "a non-UTF-8 file is still read: {out}");
    for _ in 0..2 {
        let (code, out, _) = rq_full(&db, &dir, &["Nosuch", "--json"], &prod, None);
        assert_eq!(code, 1, "{out}");
    }
    // readable again is a change, and the retry reads it
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();
    let (code, out, _) = rq_full(&db, &dir, &["Locked", "--json"], &prod, None);
    assert_eq!(code, 2, "{out}");
    let (code, out, _) = rq_full(&db, &dir, &["Locked", "--json"], &prod, None);
    assert_eq!(code, 0, "{out}");
}

#[test]
fn a_binary_file_with_a_source_extension_is_held_but_not_parsed() {
    // an MPEG-TS video named `.ts`: parsed, it costs seconds and yields junk
    let binary = b"G\0\x11\0\nexport class Hidden {}\n";
    let prod = [("RQ_WARM_DETACH", "wait")];

    let (live, live_db) = scratch("binary-live");
    fs::write(live.join("widget.ts"), "export class Widget {}\n").unwrap();
    fs::write(live.join("clip.ts"), binary).unwrap();
    let (code, out) = rq(&live_db, &live, &["Hidden", "--json"]);
    assert_eq!(code, 1, "the live scan skips it: {out}");
    let (code, out) = rq(&live_db, &live, &["--symbols", "clip.ts", "--json"]);
    assert_eq!(code, 1, "nothing to outline: {out}");

    let (dir, db) = scratch("binary-indexed");
    fs::write(dir.join("widget.ts"), "export class Widget {}\n").unwrap();
    fs::write(dir.join("clip.ts"), binary).unwrap();
    rq(&db, &dir, &["--index"]);
    // held with no symbols, so the tree reads as unchanged: a miss settles
    for query in ["Hidden", "Nosuch"] {
        let (code, out, _) = rq_full(&db, &dir, &[query, "--json"], &prod, None);
        assert_eq!(code, 1, "{query}: {out}");
    }
}

#[test]
fn an_outline_of_a_file_over_the_size_cap_says_so() {
    // it's held unparsed, so "no symbols" would be a confident wrong answer
    let (dir, db) = scratch("oversized");
    let huge = dir.join("huge.rb");
    fs::write(&huge, "class Huge\nend\n").unwrap();
    // sparse: no disk to fill
    let file = fs::OpenOptions::new().write(true).open(&huge).unwrap();
    file.set_len(65 * 1024 * 1024).unwrap();
    let (code, out, err) = rq_full(&db, &dir, &["--symbols", "huge.rb", "--json"], &[], None);
    assert_eq!(code, 64, "{out}");
    let obj: serde_json::Value = serde_json::from_str(out.trim()).expect("error json");
    assert_eq!(obj["kind"], "usage");
    assert!(err.contains("size cap"), "{err}");
}

#[test]
fn an_outline_of_a_directory_asks_for_a_file() {
    let (dir, db) = scratch("outline-dir");
    fs::create_dir_all(dir.join("lib")).unwrap();
    fs::write(dir.join("lib/w.rb"), "class Widget\nend\n").unwrap();
    let (code, out, err) = rq_full(&db, &dir, &["--symbols", "lib", "--json"], &[], None);
    assert_eq!(code, 64, "the path exists, so not 66: {out}");
    let obj: serde_json::Value = serde_json::from_str(out.trim()).expect("error json");
    assert_eq!(obj["kind"], "usage");
    assert!(err.contains("is a directory"), "{err}");
    let (code, _, err) = rq_full(&db, &dir, &["--symbols", "nope.rb"], &[], None);
    assert_eq!(code, 66, "{err}");
}

#[test]
fn an_outline_of_a_minified_file_says_it_was_held() {
    let (dir, db) = scratch("minified-outline");
    let bundle = format!("function a(n){{return n}}{}\n", "var b=a(1);".repeat(2_000));
    fs::write(dir.join("bundle.js"), bundle).unwrap();
    fs::write(dir.join("empty.js"), "// nothing here\n").unwrap();
    // read live outside git, from the index inside it
    for indexed in [false, true] {
        if indexed {
            git_init_commit(&dir);
            rq(&db, &dir, &["--index"]);
        }
        let (code, out, _) = rq_full(&db, &dir, &["--symbols", "bundle.js", "--json"], &[], None);
        assert_eq!(code, 1, "indexed={indexed}: {out}");
        let obj: serde_json::Value = serde_json::from_str(out.trim()).expect("json");
        assert_eq!(obj["status"], "no_match");
        assert_eq!(obj["reason"], "minified", "indexed={indexed}");
    }
    let (_, _, err) = rq_full(&db, &dir, &["--symbols", "bundle.js"], &[], None);
    assert!(err.contains("minified"), "{err}");
    // a file that's merely empty of definitions gives no reason
    let (code, out, _) = rq_full(&db, &dir, &["--symbols", "empty.js", "--json"], &[], None);
    assert_eq!(code, 1, "{out}");
    let obj: serde_json::Value = serde_json::from_str(out.trim()).expect("json");
    assert!(obj.get("reason").is_none(), "{obj}");
}

#[test]
fn a_bad_rq_jobs_warns_and_indexes_anyway() {
    let (dir, db) = scratch("bad-rq-jobs");
    fs::write(dir.join("w.rb"), "class Widget\nend\n").unwrap();
    for value in ["abc", "-1", "100000"] {
        let (code, out, err) = rq_full(&db, &dir, &["--index"], &[("RQ_JOBS", value)], None);
        assert_eq!(code, 0, "RQ_JOBS={value}: {out}{err}");
        assert_eq!(err.matches("RQ_JOBS").count(), 1, "warned once: {err}");
    }
    let (code, _, err) = rq_full(&db, &dir, &["--index"], &[("RQ_JOBS", "2")], None);
    assert_eq!(code, 0);
    assert!(!err.contains("RQ_JOBS"), "{err}");
}

#[test]
fn a_file_rq_cannot_stat_is_not_forgotten() {
    // EACCES on its dir isn't a delete: a pass must keep what it can't see
    use std::os::unix::fs::PermissionsExt;
    let (dir, db) = scratch("unstattable-file");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    fs::create_dir_all(dir.join("sub")).unwrap();
    fs::write(dir.join("sub/b.rb"), "class Gadget\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    let held = indexed_symbols(&db, &dir);

    fs::set_permissions(dir.join("sub"), fs::Permissions::from_mode(0o000)).unwrap();
    fs::write(dir.join("a.rb"), "class Widget\n  def added; end\nend\n").unwrap();
    let warmed = warmed(&db, &dir);
    fs::set_permissions(dir.join("sub"), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(warmed, "the edit is taken in");
    assert_eq!(
        indexed_symbols(&db, &dir),
        held + 1,
        "and nothing forgotten"
    );
}

#[test]
fn an_explicit_index_keeps_what_it_cannot_walk_into() {
    // the filesystem walk `--index` takes (and a non-git root's) hits EACCES
    // on the dir: that's not a delete either
    use std::os::unix::fs::PermissionsExt;
    for git in [true, false] {
        let (dir, db) = scratch(&format!("unwalkable-{git}"));
        fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/b.rb"), "class Gadget\nend\n").unwrap();
        if git {
            git_init_commit(&dir);
        }
        rq(&db, &dir, &["--index"]);
        let held = indexed_symbols(&db, &dir);

        fs::set_permissions(dir.join("sub"), fs::Permissions::from_mode(0o000)).unwrap();
        let (code, out) = rq(&db, &dir, &["--index"]);
        fs::set_permissions(dir.join("sub"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(code, 0, "git={git}: {out}");
        assert_eq!(
            indexed_symbols(&db, &dir),
            held,
            "git={git}: nothing forgotten"
        );
        let (code, out) = rq(&db, &dir, &["Gadget", "--json"]);
        assert_eq!(code, 0, "git={git}: {out}");
    }
}

#[test]
fn a_symlinked_source_file_is_held_by_no_pass() {
    // the walk an explicit index takes doesn't follow it, so a warm mustn't
    // either, or its definitions come and go with whichever ran last
    let (dir, db) = scratch("symlink");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    std::os::unix::fs::symlink("a.rb", dir.join("link.rb")).unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    fs::write(dir.join("a.rb"), "class Widget\n  def added; end\nend\n").unwrap();
    assert!(warmed(&db, &dir), "the edit is taken in");

    let (_, out) = rq(&db, &dir, &["--status", "--json"]);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&out).expect("status json");
    assert_eq!(rows[0]["files"], 1, "{out}");
}

#[test]
fn a_fifo_or_device_at_a_tracked_path_is_not_read() {
    // opening a FIFO for reading blocks until a writer comes; /dev/zero never ends
    let (dir, db) = scratch("fifo");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    fs::write(dir.join("b.rb"), "class Gadget\nend\n").unwrap();
    std::os::unix::fs::symlink("/dev/zero", dir.join("zero.rb")).unwrap();
    git_init_commit(&dir);
    fs::remove_file(dir.join("a.rb")).unwrap();
    let _fifo = common::Fifo::new(dir.join("a.rb"));

    let limit = std::time::Duration::from_secs(30);
    let run = |args: &[&str]| common::rq_bounded(&db, &dir, args, &[], None, limit);
    let (code, out) = run(&["Gadget", "--json"]).expect("a search finishes");
    assert_eq!(code, 0, "{out}");
    let (code, out) = run(&["--index"]).expect("--index finishes");
    assert_eq!(code, 0, "{out}");
    let (code, out) = run(&["Nosuch", "--json"]).expect("a miss finishes");
    assert_eq!(code, 1, "{out}");
}

#[cfg(target_os = "linux")] // APFS refuses a non-UTF-8 name
#[test]
fn a_non_utf8_file_name_does_not_keep_a_tree_warming() {
    use std::os::unix::ffi::OsStrExt;
    let (dir, db) = scratch("nongit-non-utf8-name");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    let name = std::ffi::OsStr::from_bytes(b"caf\xe9.rb");
    fs::write(dir.join(name), "class Cafe\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);
    let prod = [("RQ_WARM_DETACH", "wait")];
    let (code, out, _) = rq_full(&db, &dir, &["Nosuch", "--json"], &prod, None);
    assert_eq!(code, 1, "{out}");
}

#[test]
fn an_edit_in_a_repo_with_no_commits_is_noticed() {
    // git tracks nothing yet, so it can't say what moved: the tree is compared
    let (dir, db) = scratch("unborn-edit");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    git_init(&dir);
    rq(&db, &dir, &["--index"]);
    let prod = [("RQ_WARM_DETACH", "wait")];
    let (code, out, _) = rq_full(&db, &dir, &["Nosuch", "--json"], &prod, None);
    assert_eq!(code, 1, "unchanged: {out}");

    fs::write(dir.join("a.rb"), "class Widget\n  def added; end\nend\n").unwrap();
    let (code, out, _) = rq_full(&db, &dir, &["added", "--json"], &prod, None);
    assert_eq!(code, 2, "{out}");
    let (code, out, _) = rq_full(&db, &dir, &["added", "--json"], &prod, None);
    assert_eq!(code, 0, "{out}");
}

#[test]
fn a_batch_does_not_index_a_dir_rq_does_not_track() {
    // a stray batch outside git is answered live, as a single search is
    let (dir, db) = scratch("batch-untracked");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    let (code, out, _) = rq_full(&db, &dir, &["-J"], &NO_CHILD, Some("Widget\n"));
    assert_eq!(code, 0, "{out}");
    let (_, status) = rq(&db, &dir, &["--status", "--json"]);
    assert!(!status.contains("\"complete\""), "indexed: {status}");
}

#[test]
fn a_batch_notices_an_edit_to_a_complete_repo() {
    let (dir, db) = scratch("batch-edit");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    fs::write(dir.join("a.rb"), "class Widget\n  def added; end\nend\n").unwrap();

    // --no-wait: the miss is provisional, and the child it leaves reads the edit
    let (code, out, _) = rq_full(&db, &dir, &["-J", "--no-wait"], &NO_CHILD, Some("added\n"));
    assert_eq!(
        (code, json(&out)["status"].as_str()),
        (2, Some("warming")),
        "{out}"
    );
    let prod = [("RQ_WARM_DETACH", "wait")];
    let (code, out, _) = rq_full(&db, &dir, &["-J", "--no-wait"], &prod, Some("added\n"));
    assert_eq!(code, 0, "{out}");

    // otherwise a batch takes the edit in before answering
    fs::write(dir.join("a.rb"), "class Widget\n  def later; end\nend\n").unwrap();
    let (code, out, _) = rq_full(&db, &dir, &["-J"], &NO_CHILD, Some("later\n"));
    assert_eq!(code, 0, "{out}");
}

#[test]
fn a_name_added_by_an_edit_is_never_a_definitive_miss() {
    // A detached warm reads the edit while back-to-back searches ask: one that
    // missed before the warm's commit landed called the name absent.
    let (dir, db) = scratch("edit-no-false-miss");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    fs::write(dir.join("b.rb"), "class Gadget\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    fs::write(dir.join("a.rb"), "class Widget\n  def added; end\nend\n").unwrap();

    let detached = [("RQ_WARM_DETACH", "1")];
    let mut codes = Vec::new();
    for _ in 0..40 {
        let (code, out, _) = rq_full(&db, &dir, &["added", "--json"], &detached, None);
        codes.push(code);
        if code == 0 {
            assert_eq!(json(&out)[0]["name"], "added", "{out}");
            break;
        }
    }
    assert!(
        !codes.contains(&1),
        "a name on disk called absent: {codes:?}"
    );
    assert_eq!(codes.last(), Some(&0), "{codes:?}");
}

#[test]
fn a_batch_hands_a_moved_worktree_on_once() {
    let (dir, db) = scratch("batch-warms-once");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    fs::write(dir.join("a.rb"), "class Widget\n  def added; end\nend\n").unwrap();

    let (args, env) = (["-J", "--no-wait", "-v"], [("RQ_WARM_DETACH", "wait")]);
    let (code, _, err) = rq_full(&db, &dir, &args, &env, Some("Widget\nWidget\n"));
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        err.matches("background warm (detached)").count(),
        1,
        "{err}"
    );
}

/// The index can take an edit in while a miss asks whether the worktree moved:
/// "nothing moved" then says the search is out of date, not that it was right.
#[test]
fn a_miss_searches_again_once_told_nothing_moved() {
    use std::os::unix::fs::PermissionsExt;
    for args in [&["added", "-J"][..], &["--show", "added", "-J"]] {
        let (dir, db) = scratch("miss-overtaken");
        let (repo, bin) = (dir.join("repo"), dir.join("bin"));
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&bin).unwrap();
        fs::write(repo.join("a.rb"), "class Widget\nend\n").unwrap();
        git_init_commit(&repo);
        rq(&db, &repo, &["--index"]);
        fs::write(repo.join("a.rb"), "class Widget\n  def added; end\nend\n").unwrap();

        // a `git` that has the edit indexed before it answers
        let path = std::env::var("PATH").unwrap();
        let shim = format!(
            "#!/bin/sh\nPATH='{path}'\n'{}' --index >/dev/null 2>&1\nexec git \"$@\"\n",
            env!("CARGO_BIN_EXE_rq")
        );
        fs::write(bin.join("git"), shim).unwrap();
        fs::set_permissions(bin.join("git"), fs::Permissions::from_mode(0o755)).unwrap();
        let shimmed = format!("{}:{path}", bin.display());
        let env = [("RQ_WARM_DETACH", "0"), ("PATH", shimmed.as_str())];
        let (code, out, err) = rq_full(&db, &repo, args, &env, None);
        assert_eq!(code, 0, "{out}{err}");
        let row = json(&out);
        assert_eq!(row["signature"], "def added; end", "{out}");
        let body = args.contains(&"--show").then_some("  def added; end");
        assert_eq!(row["body"].as_str(), body, "{out}");
    }
}

#[test]
fn a_miss_on_an_edited_complete_repo_says_how_far_its_index_got() {
    let (dir, db) = scratch("edited-miss");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    fs::write(dir.join("b.rb"), "class Gadget\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    fs::write(dir.join("a.rb"), "class Widget\n  def added; end\nend\n").unwrap();

    let (code, out, _) = rq_full(&db, &dir, &["added", "--json"], &NO_CHILD, None);
    assert_eq!(code, 2, "{out}");
    let w = &json(&out)["warming"];
    assert_eq!((&w["read"], &w["of"]), (&2.into(), &2.into()), "{out}");
    assert_eq!(w["interrupted"], true, "nothing is indexing: {out}");
    let hint = w["hint"].as_str().unwrap();
    assert!(
        hint.contains("an edit isn't indexed") && hint.contains("`rq --index` reads it"),
        "{out}"
    );
    // text says an edit is unread, not "2 of 2 read", and not to retry what
    // nothing will change
    let (code, _, err) = rq_full(&db, &dir, &["added"], &NO_CHILD, None);
    assert_eq!(code, 2);
    assert!(err.contains("an edit isn't indexed"), "{err}");
    assert!(
        !err.contains("2 of 2") && !err.contains("run again"),
        "{err}"
    );
}

#[test]
fn a_warming_miss_does_not_guess_where_the_name_lives() {
    // the scope asked for may be in a file not read yet
    let (dir, db) = scratch("warming-found-in");
    fs::create_dir_all(dir.join("app")).unwrap();
    fs::create_dir_all(dir.join("lib")).unwrap();
    fs::write(
        dir.join("app/groups.rb"),
        "class Groups\n  def create; end\nend\n",
    )
    .unwrap();
    fs::write(
        dir.join("lib/post.rb"),
        "class Post\n  def create; end\nend\n",
    )
    .unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index", "app"]);

    let args = ["Post#create", "--json", "--no-wait"];
    let (code, out, _) = rq_full(&db, &dir, &args, &NO_CHILD, None);
    assert_eq!(code, 2, "{out}");
    assert!(json(&out).get("found_in").is_none(), "{out}");
}

#[test]
fn batch_refuses_the_output_and_flags_it_cannot_frame() {
    let (dir, db) = scratch("batch-flags");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);

    // --json would have to frame N result sets as one array; NDJSON is the
    // shape that streams, and the refusal says so in the format asked for
    let (code, out) = rq_stdin(&db, &dir, &["--json"], "widget\n");
    assert_eq!((code, json(&out)["kind"].as_str()), (64, Some("usage")));
    assert!(out.contains("NDJSON"), "{out}");
    // --show/--open act on one result
    let (code, _) = rq_stdin(&db, &dir, &["-J", "--show"], "widget\n");
    assert_ne!(code, 0, "--show is refused for a batch");

    // a bad flag value refuses the whole batch as one NDJSON error row,
    // asked for -J or not
    for args in [&["-k", "banana"][..], &["-x", "cobol"], &["--show"]] {
        let (code, out) = rq_stdin(&db, &dir, args, "widget\n");
        assert_eq!(code, 64, "{args:?}: {out}");
        assert_eq!(out.lines().count(), 1, "{args:?}: {out}");
        assert_eq!(json(&out)["kind"], "usage", "{args:?}: {out}");
        assert!(json(&out).get("query").is_none(), "no line answered: {out}");
    }

    // an index that can't open refuses the batch the same way: one row, no
    // line answered, so none carries a `query`
    let blocked = dir.join("blocked");
    fs::write(&blocked, "").unwrap();
    let unwritable = blocked.join("rq.db");
    let env = [("RQ_DB", unwritable.to_str().unwrap())];
    let (code, out, _) = rq_full(&db, &dir, &[], &env, Some("widget\ngadget\n"));
    assert_eq!((code, out.lines().count()), (74, 1), "{out}");
    assert_eq!(json(&out)["kind"], "database", "{out}");
    assert!(json(&out).get("query").is_none(), "{out}");
}

/// A batch fed raw bytes, with no output flag: exit code, stdout rows, stderr.
fn rq_stdin_bytes(db: &Path, cwd: &Path, stdin: &[u8]) -> (i32, Vec<serde_json::Value>, String) {
    use std::io::Write;
    let mut child = rq_cmd(db, cwd)
        .args(["-l", "1"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("run rq");
    child
        .stdin
        .take()
        .expect("stdin piped")
        .write_all(stdin)
        .expect("write queries");
    let out = child.wait_with_output().expect("rq exits");
    let rows = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).expect("ndjson line"))
        .collect();
    (
        common::code(&out),
        rows,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn a_batch_answers_in_ndjson_unasked_and_a_single_query_stays_text() {
    let (dir, db) = scratch("batch-default");
    fs::write(dir.join("a.rb"), "class Widget\nend\nclass Gadget\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);

    // blank lines are skipped; a bad query is a row like any other
    let (code, rows, _) = rq_stdin_bytes(&db, &dir, b"widget\n\n  \nNoSuch\n-k\n");
    assert_eq!(code, 0, "{rows:?}");
    let queries: Vec<_> = rows.iter().map(|r| r["query"].as_str()).collect();
    assert_eq!(
        queries,
        [Some("widget"), Some("NoSuch"), Some("-k")],
        "{rows:?}"
    );
    assert_eq!(rows[0]["name"], "Widget");
    assert_eq!(rows[1]["status"], "no_match");

    // a query on the command line is no batch, whatever stdin holds or where
    // stdout goes (`rq foo | head`)
    let (code, out) = rq_stdin(&db, &dir, &["Widget"], "Gadget\n");
    assert_eq!(code, 0, "{out}");
    assert!(out.starts_with("a.rb:1"), "text, as at a terminal: {out}");
    assert!(!out.contains("Gadget"), "stdin unread: {out}");
}

#[test]
fn a_batch_line_that_is_not_utf8_is_reported_and_the_rest_answered() {
    let (dir, db) = scratch("batch-bytes");
    fs::write(dir.join("a.rb"), "class Widget\nend\nclass Gadget\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);

    // the bad line used to end the batch silently: Gadget was never asked
    let (code, rows, err) = rq_stdin_bytes(&db, &dir, b"widget\n\xff\r\ngadget\r\n");
    assert_eq!(code, 0, "a batch that found something exits 0: {rows:?}");
    let names: Vec<_> = rows.iter().filter_map(|r| r["name"].as_str()).collect();
    assert_eq!(names, ["Widget", "Gadget"], "{rows:?}");
    assert_eq!(
        rows[1]["kind"], "usage",
        "the bad line gets its row: {rows:?}"
    );
    // keyed as every batch row is, by the line it answers
    assert_eq!(rows[1]["query"], "\u{FFFD}", "{rows:?}");
    assert!(err.contains("line 2"), "stderr names the line: {err}");

    // nothing else to answer: the bad line is the batch's outcome
    let (code, rows, _) = rq_stdin_bytes(&db, &dir, b"\xfe\xff\n");
    assert_eq!((code, rows.len()), (64, 1), "{rows:?}");
}

#[test]
fn a_batch_line_reads_exactly_as_the_same_query_on_the_command_line() {
    let (dir, db) = scratch("batch-parity");
    fs::write(
        dir.join("a.rb"),
        "module Helpers\n  class Base\n    def initialize; end\n    def save; end\n  end\nend\n\
         def test_hook_uses_class_eval_when_base_is_a_module; end\n",
    )
    .unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);

    let rows = |out: &str| -> Vec<serde_json::Value> {
        out.lines()
            .map(|l| {
                let mut row = json(l);
                row.as_object_mut().unwrap().remove("query");
                row
            })
            .collect()
    };
    for (query, flags) in [
        ("Base", &[][..]),
        ("bas", &[]),
        ("Helpers::Base", &[]),
        ("Base#save", &[]),
        ("Base.new", &[]),
        ("Ba*e", &[]),
        ("class Base", &[]),
        ("module Helpers", &[]),
        ("method save", &[]),
        ("fn save", &[]),
        ("class Base", &["-k", "class"]),
        ("save", &["-k", "method"]),
    ] {
        let mut args = vec!["-J", "-l", "3"];
        args.extend(flags);
        let (_, single) = rq(&db, &dir, &[args.as_slice(), &[query]].concat());
        let (_, batch) = rq_stdin(&db, &dir, &args, &format!("{query}\n"));
        assert_eq!(rows(&batch), rows(&single), "{query:?} {flags:?}");
    }
}

#[test]
fn a_batch_row_echoes_the_line_it_answers() {
    // Callers key rows on `query`; a kind keyword stripped from the echo
    // would make `Base` and `class Base` collide.
    let (dir, db) = scratch("batch-echo");
    fs::write(
        dir.join("a.rb"),
        "module Persistence\n  class Base\n  end\nend\n",
    )
    .unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);

    let (_, out) = rq_stdin(
        &db,
        &dir,
        &["-l", "1"],
        "Base\n  class Base  \nmodule Persistence\nclass Nope\n",
    );
    let rows: Vec<(String, String)> = out
        .lines()
        .map(json)
        .map(|r| {
            let answer = r["name"].as_str().or(r["status"].as_str()).unwrap();
            (r["query"].as_str().unwrap().to_string(), answer.to_string())
        })
        .collect();
    let expected = [
        ("Base", "Base"),
        ("class Base", "Base"),
        ("module Persistence", "Persistence"),
        ("class Nope", "no_match"),
    ];
    assert_eq!(rows, expected.map(|(q, a)| (q.to_string(), a.to_string())),);
}

#[test]
fn a_batch_answers_each_line_before_stdin_closes() {
    // `tail -f log | rq -J`, or an agent holding the pipe open for its next
    // question: an answer that waits for EOF never comes.
    use std::io::{BufRead, Write};
    let (dir, db) = scratch("batch-stream");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);

    let mut child = rq_cmd(&db, &dir)
        .args(["-J", "-l", "1"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("run rq");
    let mut stdin = child.stdin.take().expect("stdin piped");
    stdin.write_all(b"widget\n").expect("write a query");
    let stdout = child.stdout.take().expect("stdout piped");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = std::io::BufReader::new(stdout).read_line(&mut line);
        let _ = tx.send(line);
    });
    let first = rx.recv_timeout(std::time::Duration::from_secs(10));
    drop(stdin);
    let _ = child.wait();
    let first = first.expect("an answer while stdin is still open");
    assert_eq!(json(&first)["name"], "Widget", "{first}");
}

/// A batch (`rq -J -l 1`) with stdin held open: send a line, and each answer
/// arrives on the receiver as it's printed.
struct HeldBatch {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    rows: std::sync::mpsc::Receiver<String>,
}

impl HeldBatch {
    fn start(db: &Path, dir: &Path) -> Self {
        use std::io::BufRead;
        let mut child = rq_cmd(db, dir)
            .args(["-J", "-l", "1"])
            .envs(NO_CHILD)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("run rq");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("stdout piped");
        let (tx, rows) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        HeldBatch { child, stdin, rows }
    }

    /// The answer to `query`, while stdin is still open.
    fn ask(&mut self, query: &str) -> serde_json::Value {
        use std::io::Write;
        let stdin = self.stdin.as_mut().expect("stdin open");
        writeln!(stdin, "{query}").expect("write a query");
        let row = self
            .rows
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("an answer while stdin is open");
        json(&row)
    }

    /// The answer to `query` once it finds something, asked after each pause
    /// (ms) in turn. A loaded machine can deliver a line before the batch began
    /// to wait for it, which then reads as no pause at all.
    fn ask_after(&mut self, pauses: &[u64], query: &str) -> serde_json::Value {
        let mut row = serde_json::Value::Null;
        for &ms in pauses {
            std::thread::sleep(std::time::Duration::from_millis(ms));
            row = self.ask(query);
            if !row["name"].is_null() {
                break;
            }
        }
        row
    }
}

impl Drop for HeldBatch {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.wait();
    }
}

#[test]
fn a_held_open_batch_sees_an_edit_made_between_its_lines() {
    // an agent asks, edits, and asks again on the same pipe: the second
    // answer reads the edit, as a fresh `rq` would
    let (dir, db) = scratch("batch-live");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);

    let mut batch = HeldBatch::start(&db, &dir);
    let first = batch.ask("widget");
    assert_eq!(first["name"], "Widget", "{first}");

    fs::write(dir.join("a.rb"), "class Widget\nend\nclass Gizmo\nend\n").unwrap();
    // a pause as long as the last look is what tells rq to look again
    let second = batch.ask_after(&[100, 200, 400, 800, 1600, 3200], "gizmo");
    assert_eq!(second["name"], "Gizmo", "{second}");
}

#[test]
fn a_held_open_batch_that_warmed_sees_an_edit_after_a_short_idle() {
    // the idle that asks again is paced by the worktree check, not by the
    // warm before it, which on a cold repo outlasts the idle
    let (dir, db) = scratch("batch-warmed");
    // a few big files: slow to read, quick to set up
    let body = "  def run; end\n".repeat(2_000);
    for i in 0..20 {
        fs::write(
            dir.join(format!("w{i}.rb")),
            format!("class Widget{i}\n{body}end\n"),
        )
        .unwrap();
    }
    git_init_commit(&dir);

    let mut batch = HeldBatch::start(&db, &dir);
    let first = batch.ask("widget0");
    assert_eq!(first["name"], "Widget0", "{first}");

    fs::write(dir.join("w0.rb"), "class Widget0\nend\nclass Gizmo\nend\n").unwrap();
    // each well under the warm, so a check the warm paced would skip the edit
    let second = batch.ask_after(&[20; 10], "gizmo");
    assert_eq!(second["name"], "Gizmo", "{second}");
}

/// A half-built index nobody is filling: no warm child finishes it between
/// one assert and the next. For tests that stage a partial index.
const NO_CHILD: [(&str, &str); 1] = [("RQ_WARM_DETACH", "0")];

/// Run the binary with extra env and optional piped stdin; hand back the exit
/// code, stdout and stderr.
fn rq_full(
    db: &Path,
    cwd: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    stdin: Option<&str>,
) -> (i32, String, String) {
    use std::io::Write;
    let mut cmd = rq_cmd(db, cwd);
    cmd.args(args)
        .stdin(if stdin.is_some() {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("run rq");
    if let Some(input) = stdin {
        // a refusal can exit before reading stdin, closing the pipe under us
        let _ = child
            .stdin
            .take()
            .expect("stdin piped")
            .write_all(input.as_bytes());
    }
    let out = child.wait_with_output().expect("rq exits");
    (
        out.status.code().expect("exit code"),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn a_structured_caller_gets_its_errors_as_json() {
    let (dir, db) = scratch("json-errors");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    rq(&db, &dir, &["--index"]);
    // a file where the database's directory should be: nothing can be created
    let blocked = dir.join("blocked");
    fs::write(&blocked, "").unwrap();
    // (a corrupt database is rebuilt rather than reported: tests/recovery.rs)
    let unwritable = blocked.join("rq.db");
    let unwritable = unwritable.to_str().unwrap();
    // args, extra env, piped stdin, the error kind expected
    type Case<'a> = (
        &'a [&'a str],
        &'a [(&'a str, &'a str)],
        Option<&'a str>,
        &'a str,
    );
    let cases: &[Case] = &[
        (&["Widget", "-k", "banana", "--json"], &[], None, "usage"),
        (&["Widget", "-x", "cobol", "-J"], &[], None, "usage"),
        (&["  ", "--json"], &[], None, "usage"),
        // clap rejects these before rq has read its own flags
        (&["Widget", "--wait", "soon", "--json"], &[], None, "usage"),
        (&["Widget", "-ej", "--wait", "soon"], &[], None, "usage"),
        (&["-w", "Widget", "-J"], &[], None, "usage"),
        (&["--no-such-flag", "Widget"], &[], None, "usage"),
        (&["--json"], &[], Some("Widget\n"), "usage"),
        (
            &["Widget", "--json"],
            &[("RQ_DB", unwritable)],
            None,
            "database",
        ),
        (
            &["Widget", "-J"],
            &[("RQ_DB", unwritable)],
            None,
            "database",
        ),
        (
            &["--status", "--json"],
            &[("RQ_DB", unwritable)],
            None,
            "database",
        ),
        (&["--symbols", "gone.rb", "--json"], &[], None, "not_found"),
    ];
    // sysexits(3): none shared with a hit (0), a miss (1) or warming (2)
    let exit_code = |kind| match kind {
        "usage" => 64,
        "not_found" => 66,
        "database" => 74,
        other => panic!("no expected exit code for {other}"),
    };
    for &(args, env, stdin, kind) in cases {
        let (code, out, err) = rq_full(&db, &dir, args, env, stdin);
        assert_eq!(code, exit_code(kind), "{args:?}: exit code for {kind}");
        // no structured flag: this case is about the text path's exit code
        if !args.iter().any(|a| matches!(*a, "--json" | "-J" | "-ej")) {
            assert!(out.is_empty(), "{args:?}: nothing on stdout: {out:?}");
            continue;
        }
        let obj: serde_json::Value = serde_json::from_str(out.trim())
            .unwrap_or_else(|e| panic!("{args:?}: one JSON object on stdout ({e}): {out:?}"));
        assert_eq!(obj["kind"], kind, "{args:?}: {obj}");
        assert_eq!(
            obj["code"], code,
            "{args:?}: the object carries the exit code"
        );
        let message = obj["error"].as_str().expect("an error message");
        // the human still reads it on stderr, the same words
        assert!(
            err.contains(message),
            "{args:?}: stderr {err:?} vs {message:?}"
        );

        // without a structured flag nothing lands on stdout, and the exit
        // code is the same (`-w` alone is legal, so it has nothing to compare)
        let plain: Vec<&str> = args
            .iter()
            .copied()
            .filter(|a| !matches!(*a, "--json" | "-J"))
            .map(|a| if a == "-ej" { "-e" } else { a })
            .collect();
        if stdin.is_none() && !args.contains(&"-w") {
            let (plain_code, out, _) = rq_full(&db, &dir, &plain, env, None);
            assert_eq!(plain_code, code, "{plain:?}: same exit code as text");
            assert!(out.is_empty(), "{plain:?}: nothing on stdout: {out:?}");
        }
    }
    // a value that merely contains `j` is not the flag
    let (_, out, _) = rq_full(&db, &dir, &["Widget", "-xj", "-k", "banana"], &[], None);
    assert!(out.is_empty(), "`-xj` is --lang j, not --json: {out:?}");
}

#[test]
fn the_documented_explain_example_is_what_rq_prints() {
    // docs/USAGE.md's --explain block, run against the files it names
    let usage = include_str!("../docs/USAGE.md");
    let block = usage
        .split("```sh\n$ rq Widget --explain -l 2\n")
        .nth(1)
        .and_then(|rest| rest.split("```").next())
        .expect("docs/USAGE.md has the --explain example");
    let (dir, db) = scratch("documented-explain");
    fs::create_dir_all(dir.join("lib")).unwrap();
    fs::write(
        dir.join("lib/widget.rb"),
        "class Widget\n  def render; end\nend\n",
    )
    .unwrap();
    fs::write(
        dir.join("lib/toolbar.rb"),
        "class Toolbar\n  private\n\n  def widget; end\nend\n",
    )
    .unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    let (_, out) = rq(&db, &dir, &["Widget", "--explain", "-l", "2"]);
    assert_eq!(out, block);
}

#[test]
fn help_and_version_are_not_usage_errors() {
    let (dir, db) = scratch("help-version");
    for args in [["--help"], ["-h"], ["--version"], ["-V"]] {
        let (code, out, _) = rq_full(&db, &dir, &args, &[], None);
        assert_eq!(code, 0, "{args:?} succeeds");
        assert!(!out.is_empty(), "{args:?} prints to stdout");
    }
    let (_, help, _) = rq_full(&db, &dir, &["--help"], &[], None);
    assert!(help.contains("EXIT CODES"), "--help lists them: {help}");
    assert!(help.contains("--drop"), "and the commands' own: {help}");
    // --anchor says what it weighs beyond nearness
    assert!(help.contains("can reach"), "{help}");
    assert!(help.contains("test or example tree"), "{help}");
    // parse threads are RQ_JOBS's alone
    assert!(!help.contains("--jobs"), "{help}");
    let (code, _, _) = rq_full(&db, &dir, &["Widget", "--jobs", "2"], &[], None);
    assert_eq!(code, 64, "--jobs is no flag");
}

#[test]
fn commands_with_nothing_to_do_still_succeed() {
    // A command that ran but had nothing to report or remove still succeeded;
    // exit 1 stays a search's "absent".
    let (dir, db) = scratch("nothing-to-do");
    for args in [
        &["--status"][..],
        &["--usage"],
        &["--drop"],
        &["--index"],
        &["--index"],
    ] {
        let (code, out, _) = rq_full(&db, &dir, args, &[], None);
        assert_eq!(code, 0, "{args:?}: {out}");
    }
}

/// `--profile` on an index run reports phases, counters and the slowest files —
/// to stderr, structured when the output mode is, and nothing at all when off.
#[test]
fn index_profile_reports_phases_and_counters() {
    let (dir, db) = scratch("index-profile");
    fs::write(dir.join("alpha.rb"), "class HandlerA\nend\n").unwrap();
    fs::write(dir.join("beta.rb"), "class HandlerB\ndef go\nend\nend\n").unwrap();

    // off: stdout carries the result, stderr stays silent
    let (code, out, err) = rq_both(&db, &dir, &["--index"]);
    assert_eq!(code, 0, "index failed: {out}");
    assert!(
        !err.contains("walk+parse+write"),
        "profile leaked with --profile off: {err}"
    );

    // text: a human-readable table on stderr, stdout untouched
    let (dir2, db2) = scratch("index-profile-text");
    fs::write(dir2.join("alpha.rb"), "class HandlerA\nend\n").unwrap();
    let (code, out, err) = rq_both(&db2, &dir2, &["--index", "--profile"]);
    assert_eq!(code, 0, "index failed: {out}");
    for phase in [
        "index: setup",
        "index: walk+parse+write",
        "index: store writes",
    ] {
        assert!(err.contains(phase), "missing {phase} in profile: {err}");
    }
    for counter in ["files seen", "files parsed", "batches", "parse jobs"] {
        assert!(err.contains(counter), "missing {counter} in profile: {err}");
    }
    assert!(err.contains("slowest"), "missing slowest files: {err}");
    assert!(
        !out.contains("walk+parse+write"),
        "profile must not pollute stdout: {out}"
    );

    // json: one object on stderr with the same phase names; stdout stays parseable
    let (dir3, db3) = scratch("index-profile-json");
    fs::write(dir3.join("alpha.rb"), "class HandlerA\nend\n").unwrap();
    let (code, out, err) = rq_both(&db3, &dir3, &["--index", "--profile", "--json"]);
    assert_eq!(code, 0, "index failed: {out}");
    let stdout_json: serde_json::Value =
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("stdout not json ({e}): {out}"));
    assert_eq!(stdout_json["scope"], "full");
    let profile: serde_json::Value = serde_json::from_str(err.trim())
        .unwrap_or_else(|e| panic!("profile not json ({e}): {err}"));
    assert!(profile["total_ms"].is_number(), "total_ms missing: {err}");
    let names: Vec<&str> = profile["phases"]
        .as_array()
        .expect("phases array")
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert!(
        names.contains(&"index: walk+parse+write"),
        "phases: {names:?}"
    );
    assert_eq!(profile["counters"]["files parsed"], 1);
    assert!(
        profile["counters"]["parse jobs"].as_u64().unwrap_or(0) >= 1,
        "parse jobs: {err}"
    );
    let slowest = profile["slowest"].as_array().expect("slowest array");
    assert_eq!(slowest.len(), 1, "one file parsed → one slowest entry");
    assert_eq!(slowest[0]["file"], "alpha.rb");
}

/// A search's profile covers the whole run: the time to the first answer is
/// marked within `total`, and a miss reports too.
#[test]
fn search_profile_covers_the_whole_run() {
    let (dir, db) = scratch("search-profile");
    fs::write(dir.join("alpha.rb"), "class HandlerA\nend\n").unwrap();
    let (code, out, _) = rq_both(&db, &dir, &["--index"]);
    assert_eq!(code, 0, "index failed: {out}");

    let phases = |args: &[&str]| {
        let (_, _, err) = rq_both(&db, &dir, args);
        let profile: serde_json::Value = serde_json::from_str(err.trim())
            .unwrap_or_else(|e| panic!("profile not json ({e}): {err}"));
        let total = profile["total_ms"].as_f64().expect("total_ms");
        let phases: Vec<(String, f64)> = profile["phases"]
            .as_array()
            .expect("phases array")
            .iter()
            .map(|p| {
                (
                    p["name"].as_str().unwrap_or_default().to_string(),
                    p["ms"].as_f64().unwrap_or(0.0),
                )
            })
            .collect();
        (total, phases)
    };

    let (total, hit) = phases(&["HandlerA", "--profile", "--json"]);
    let answer = hit
        .iter()
        .find(|(n, _)| n == "first answer")
        .unwrap_or_else(|| panic!("no first answer: {hit:?}"));
    assert!(answer.1 <= total, "first answer after total: {hit:?}");
    // the usage write is bookkeeping: it must never hold up the answer
    let at = |name: &str| hit.iter().position(|(n, _)| n == name);
    assert!(
        at("first answer") < at("after: record usage"),
        "usage recorded before the answer: {hit:?}"
    );

    let (_, miss) = phases(&["Nonexistent", "--profile", "--json"]);
    assert!(
        miss.iter().any(|(n, _)| n == "query"),
        "miss unreported: {miss:?}"
    );

    let (_, symbols) = phases(&["--symbols", "alpha.rb", "--profile", "--json"]);
    assert!(
        symbols.iter().any(|(n, _)| n == "symbols: query"),
        "{symbols:?}"
    );
}

#[test]
fn a_ruby_predicate_is_found_by_its_full_name() {
    // `?` ends a Ruby predicate's name; typed in full it must not read as a
    // one-char wildcard that can never match the name's own `?`
    let (dir, db) = scratch("predicate");
    fs::write(
        dir.join("a.rb"),
        "class Widget\n  def empty?; end\n  def save!; end\n  def only_uploads?; end\nend\n",
    )
    .unwrap();
    rq(&db, &dir, &["--index"]);

    for q in ["empty?", "Widget#empty?", "save!", "only_uploads?"] {
        let (code, out) = rq(&db, &dir, &[q]);
        assert!(code == 0 && out.contains("a.rb"), "{q}: {out}");
    }
    // a `?` inside a query is still a wildcard
    let (code, out) = rq(&db, &dir, &["emp?y?"]);
    assert!(code == 0 && out.contains("empty?"), "glob: {out}");
    // and a glob crosses the name's `_` the way it ignores the query's
    let (code, out) = rq(&db, &dir, &["only_up*s"]);
    assert!(
        code == 0 && out.contains("only_uploads?"),
        "glob over _: {out}"
    );
}

#[test]
fn foo_dot_new_finds_the_class_outside_git_too() {
    // an untracked dir answers from a live scan, which must fall back to the
    // class like the index does when the constructor is implicit
    let (dir, db) = scratch("constructor-live");
    fs::write(
        dir.join("account.rb"),
        "module Account\n  class Ledger\n    def self.open\n      new\n    end\n  end\nend\n",
    )
    .unwrap();
    for q in ["Ledger.new", "Account::Ledger.new"] {
        let (code, out) = rq(&db, &dir, &[q, "--ndjson"]);
        assert!(
            code == 0 && out.contains("\"class\"") && out.contains("\"line\":2"),
            "{q}: {out}"
        );
    }
}

#[test]
fn no_wait_on_an_unindexed_repo_answers_from_a_live_scan() {
    // --no-wait won't index before answering, so a git repo with no finished
    // pass — never indexed, or just dropped — is scanned live instead: a hit
    // says `live`, and a miss is `warming` because the index can't vouch yet.
    let (dir, db) = scratch("no-wait-live");
    fs::write(dir.join("widget.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&dir);
    let source = |out: &str| {
        let row: serde_json::Value = serde_json::from_str(first_line(out)).expect("a JSON row");
        row["source"].as_str().unwrap_or_default().to_string()
    };

    // a live scan stands in for an index nobody has read yet: it says so,
    // and nothing read backs its confidence
    let unread = |out: &str| {
        let row: serde_json::Value = serde_json::from_str(first_line(out)).expect("a JSON row");
        let w = &row["warming"];
        (
            w["read"].as_i64(),
            w["of"].as_i64(),
            row["confidence"].as_f64(),
        )
    };
    let (code, out, _) = rq_full(&db, &dir, &["Widget", "-J", "--no-wait"], &NO_CHILD, None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(source(&out), "live", "cold: {out}");
    assert_eq!(unread(&out), (Some(0), Some(1), Some(0.0)), "cold: {out}");
    let (code, _, _) = rq_full(&db, &dir, &["Gizmo", "-J", "--no-wait"], &NO_CHILD, None);
    assert_eq!(code, 2, "a cold miss is warming, not absent");

    rq(&db, &dir, &["--index"]);
    let (_, out, _) = rq_full(&db, &dir, &["Widget", "-J", "--no-wait"], &NO_CHILD, None);
    assert_eq!(source(&out), "index", "indexed: {out}");

    rq(&db, &dir, &["--drop"]);
    let (_, out, _) = rq_full(&db, &dir, &["Widget", "-J", "--no-wait"], &NO_CHILD, None);
    assert_eq!(source(&out), "live", "dropped: {out}");
    assert_eq!(
        unread(&out),
        (Some(0), Some(1), Some(0.0)),
        "dropped: {out}"
    );
}

#[test]
fn a_live_scan_answer_says_so() {
    // never indexed and not a git repo, so the only answer is a live scan
    let (dir, db) = scratch("live-source");
    fs::write(dir.join("widget.rb"), "class Widget\nend\n").unwrap();
    let source = |out: &str| {
        let row: serde_json::Value = serde_json::from_str(first_line(out)).expect("a JSON row");
        row["source"].as_str().unwrap_or_default().to_string()
    };

    // quiet by default: the row says where it came from, stderr says nothing
    let (code, out, err) = rq_full(&db, &dir, &["Widget", "-J"], &[], None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(source(&out), "live", "{out}");
    // nothing indexes a directory rq doesn't track: the scan is the answer
    assert!(!out.contains("\"warming\""), "{out}");
    assert!(!err.contains("live scan"), "no note without -v: {err}");

    // -v names the scan and what it cost; --profile shows its span
    let (_, _, err) = rq_full(&db, &dir, &["Widget", "-J", "-v", "--profile"], &[], None);
    assert!(
        err.contains("answered from a live scan of") && err.contains("1 file in"),
        "-v notes the live answer: {err}"
    );
    assert!(err.contains("live scan: prefiltered"), "profiled: {err}");

    // a miss scans too, but answered nothing
    let (code, _, err) = rq_full(&db, &dir, &["Gizmo", "-J", "-v"], &[], None);
    assert_eq!(code, 1);
    assert!(
        !err.contains("answered from a live scan"),
        "a miss isn't a live answer: {err}"
    );

    // --usage counts the live answers apart
    let (_, usage, _) = rq_full(&db, &dir, &["--usage", "-J"], &[], None);
    let live: i64 = usage
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|row| row["live"].as_i64())
        .sum();
    assert_eq!(live, 2, "two searches answered from a live scan: {usage}");

    // once indexed, the same query answers from the index
    rq(&db, &dir, &["--index"]);
    let (_, out, _) = rq_full(&db, &dir, &["Widget", "-J"], &[], None);
    assert_eq!(source(&out), "index", "{out}");
}

#[test]
fn an_index_pass_whose_writes_fail_exits_instead_of_hanging() {
    // A failed batch write stops the consumer, but the parse workers and the
    // walk keep sending into bounded channels nobody drains: past one channel's
    // worth of files in flight, the pass parks at 0% CPU forever. A lock that
    // outlasts busy_timeout does this for real; a trigger makes it certain.
    let (dir, db) = scratch("sink-error");
    for i in 0..1500 {
        fs::write(
            dir.join(format!("w{i}.rb")),
            format!("def widget_{i}\nend\n"),
        )
        .unwrap();
    }
    git_init_commit(&dir);
    rq(&db, &dir, &["--status"]); // lay down the schema
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail_symbols BEFORE INSERT ON symbols \
             BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        )
        .unwrap();

    let mut child = rq_cmd(&db, &dir)
        .args(["--index", "."])
        .env("RQ_JOBS", "1")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("run rq");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };

    let status = status.expect("rq --index hung after a failed write");
    assert!(!status.success(), "a failed write is an error, not success");
}

#[test]
fn concurrent_first_queries_share_a_fresh_database() {
    // Every opener of a new database used to read user_version 0 and lay down
    // the schema itself, and the WAL switch ran before busy_timeout: some of a
    // burst failed with "table already exists" or "database is locked".
    let (dir, db) = scratch("fresh-burst");
    fs::write(dir.join("widget.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&dir);
    let runs: Vec<_> = (0..16)
        .map(|_| {
            rq_cmd(&db, &dir)
                .args(["--no-wait", "--json", "Widget"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("run rq")
        })
        .collect();
    let failures: Vec<String> = runs
        .into_iter()
        .map(|c| c.wait_with_output().unwrap())
        .filter(|o| o.status.code() == Some(74))
        .map(|o| {
            String::from_utf8_lossy(&o.stderr)
                .lines()
                .next()
                .unwrap_or("")
                .to_string()
        })
        .collect();
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn an_empty_query_points_at_the_outline() {
    let (dir, db) = scratch("empty-query");
    let out = rq_cmd(&db, &dir)
        .env_remove("RQ_WARM_DETACH")
        .args(["", "-k", "interface", "--json"])
        .output()
        .expect("run rq");

    assert_eq!(out.status.code(), Some(64));
    let err: serde_json::Value = serde_json::from_slice(&out.stdout).expect("error json");
    assert_eq!(err["kind"], "usage");
    assert!(
        err["error"].as_str().unwrap().contains("--symbols"),
        "{err}"
    );
}

#[test]
fn a_relative_rq_db_is_a_usage_error() {
    let (dir, _) = scratch("relative-db");
    let out = rq_cmd(Path::new("dbs/rq.db"), &dir)
        .args(["Widget", "--json"])
        .output()
        .expect("run rq");
    let created = dir.join("dbs").try_exists().unwrap();

    assert_eq!(out.status.code(), Some(64));
    let err: serde_json::Value = serde_json::from_slice(&out.stdout).expect("error json");
    assert_eq!(err["kind"], "usage");
    assert!(err["error"].as_str().unwrap().contains("RQ_DB"), "{err}");
    assert!(!created, "nothing is written beside the caller");
}

#[test]
fn an_empty_rq_db_means_the_default_and_a_directory_is_refused() {
    let (dir, _) = scratch("empty-db");
    let run = |db: &str| {
        rq_cmd(Path::new(db), &dir)
            .env_remove("RQ_WARM_DETACH")
            .args(["--status", "--json"])
            .env("HOME", &*dir)
            .output()
            .expect("run rq")
    };
    let empty = run("");
    let default_made = dir.join(".local/share/rq/rq.db").try_exists().unwrap();
    let slash = format!("{}/dbs/", dir.display());
    let trailing = run(&slash);
    let dir_made = dir.join("dbs").try_exists().unwrap();

    assert_eq!(empty.status.code(), Some(0));
    assert!(default_made, "the default path under HOME");
    assert_eq!(trailing.status.code(), Some(64));
    let err: serde_json::Value = serde_json::from_slice(&trailing.stdout).expect("error json");
    assert_eq!(err["kind"], "usage");
    assert!(!dir_made, "nothing is created for a refused path");
}

#[test]
fn kind_field_selects_fields_across_languages() {
    let (dir, db) = scratch("kind-field");
    fs::write(
        dir.join("hit.rs"),
        "pub struct Hit {\n    pub score: f64,\n}\n\nimpl Hit {\n    pub fn score(&self) -> f64 {\n        self.score\n    }\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("item.go"),
        "package item\n\ntype Item struct {\n\tLabel string\n}\n\nfunc Label() string { return \"\" }\n",
    )
    .unwrap();
    fs::write(
        dir.join("item.ts"),
        "export interface Item {\n  weight: number;\n}\n\nexport function weight() {\n  return 1;\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("item.py"),
        "class Item:\n    price: int = 0\n\ndef price():\n    return 0\n",
    )
    .unwrap();
    rq(&db, &dir, &["--index"]);

    for (query, lang, owner) in [
        ("score", "rust", "Hit"),
        ("Label", "go", "Item"),
        ("weight", "typescript", "Item"),
        ("price", "python", "Item"),
    ] {
        // the method or function the field shares a name with ranks first
        let (_, all) = rq(&db, &dir, &[query, "--ndjson"]);
        let first = all.lines().next().unwrap_or_default();
        assert!(!first.contains("\"kind\":\"field\""), "{lang}: {all}");

        for args in [vec![query, "-k", "field"], vec!["field", query]] {
            let (code, out) = rq(&db, &dir, &[&args[..], &["--ndjson"]].concat());
            assert_eq!(code, 0, "{lang} field search failed: {out}");
            assert!(
                out.contains(&format!("\"kind\":\"field\",\"language\":\"{lang}\"")),
                "{lang} field kept: {out}"
            );
            assert!(
                out.contains(&format!("\"parent\":\"{owner}\"")),
                "{lang}: {out}"
            );
            assert_eq!(out.lines().count(), 1, "{lang}: {out}");
        }
    }
}

/// A repo where a prefix match for `User` sits in one directory and the exact
/// definition in another, so seeding one directory leaves a partial index.
fn prefix_and_exact(label: &str) -> (Scratch, PathBuf) {
    let (dir, db) = scratch(label);
    fs::create_dir_all(dir.join("app")).unwrap();
    fs::create_dir_all(dir.join("models")).unwrap();
    fs::write(
        dir.join("app/fields.rb"),
        "class UserFieldsController\nend\n",
    )
    .unwrap();
    fs::write(dir.join("models/user.rb"), "class User\nend\n").unwrap();
    git_init_commit(&dir);
    (dir, db)
}

fn json(out: &str) -> serde_json::Value {
    serde_json::from_str(out).unwrap_or_else(|e| panic!("not JSON ({e}): {out}"))
}

#[test]
fn a_prefix_match_from_a_partial_index_is_provisional_not_an_answer() {
    let (dir, db) = prefix_and_exact("partial-prefix");
    rq(&db, &dir, &["--index", "app"]);

    let (code, out, _) = rq_full(&db, &dir, &["User", "--json", "--no-wait"], &NO_CHILD, None);
    assert_eq!(code, 2, "not an answer yet: {out}");
    let v = json(&out);
    assert_eq!(v["status"], "warming", "{out}");
    assert_eq!(v["provisional"][0]["name"], "UserFieldsController", "{out}");
    assert_eq!(v["warming"]["read"], 1, "{out}");
    assert_eq!(v["warming"]["of"], 2, "{out}");

    // text lists what it has, and says it may change
    let (code, out, err) = rq_full(&db, &dir, &["User", "--no-wait"], &NO_CHILD, None);
    assert_eq!(code, 2);
    assert!(out.contains("UserFieldsController"), "{out}");
    assert!(err.contains("1 of 2 files read"), "{err}");
    assert!(err.contains("nothing is indexing this checkout"), "{err}");

    // --show has nothing settled to show, and says only that
    let (code, _, err) = rq_full(&db, &dir, &["User", "--show", "--no-wait"], &NO_CHILD, None);
    assert_eq!(code, 2);
    assert!(err.contains("no settled match"), "{err}");
    assert!(!err.contains("narrow the query"), "{err}");
}

#[test]
fn an_exact_match_from_a_partial_index_answers_and_says_so() {
    let (dir, db) = prefix_and_exact("partial-exact");
    rq(&db, &dir, &["--index", "models"]);

    let (code, out, err) = rq_full(&db, &dir, &["User", "--json", "--no-wait"], &NO_CHILD, None);
    assert_eq!(code, 0, "{out}");
    let top = &json(&out)[0];
    assert_eq!(top["name"], "User", "{out}");
    let w = &top["warming"];
    assert_eq!((&w["read"], &w["of"]), (&1.into(), &2.into()), "{out}");
    assert_eq!(w["interrupted"], true, "nothing is indexing: {out}");
    assert!(w["hint"].as_str().unwrap().contains("rq --index"), "{out}");
    let partial = top["confidence"].as_f64().unwrap();
    assert!(partial <= 0.5, "scaled by the half read: {out}");
    assert!(
        err.is_empty(),
        "structured output keeps stderr quiet: {err}"
    );

    // nothing continues it here (no detached warm): text says what JSON does
    let (_, _, err) = rq_full(&db, &dir, &["User", "--no-wait"], &NO_CHILD, None);
    assert!(err.contains("nothing is indexing this checkout"), "{err}");
    assert!(!err.contains("still indexing"), "{err}");
    // and --status says it as the hit does
    let (_, out) = rq(&db, &dir, &["--status", "--json"]);
    assert_eq!(json(&out)[0]["interrupted"], true, "{out}");
    let (_, out) = rq(&db, &dir, &["--status"]);
    let row = out.lines().next().unwrap();
    assert!(
        row.contains("nothing is indexing it") && row.contains("rq --index"),
        "{out}"
    );

    // --show judges which definition was meant, as --open does; the share
    // read is disclosed, not a reason to withhold the body
    let (code, out, err) = rq_full(&db, &dir, &["User", "--show", "--no-wait"], &NO_CHILD, None);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("class User"), "{out}");
    assert!(err.contains("1 of 2 files read"), "{err}");
    assert!(!err.contains("narrow the query"), "{err}");
    // ...and --open says the same before handing off
    let (code, _, err) = rq_full(
        &db,
        &dir,
        &["User", "--open", "--no-wait"],
        &[("RQ_OPEN", "true")],
        None,
    );
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("1 of 2 files read"), "{err}");

    // once complete, the same answer carries no disclosure and its own confidence
    rq(&db, &dir, &["--index"]);
    let spans: i64 = rusqlite::Connection::open(&db)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM meta WHERE key LIKE 'span:%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(spans, 0, "a complete checkout keeps no span");
    let (code, out, _) = rq_full(&db, &dir, &["User", "--json"], &NO_CHILD, None);
    assert_eq!(code, 0);
    let top = &json(&out)[0];
    assert!(top.get("warming").is_none(), "{out}");
    assert!(top["confidence"].as_f64().unwrap() > partial, "{out}");
}

#[test]
fn a_cold_search_reads_the_name_spelled_with_separators() {
    // `FetchWidget` is an exact `fetch_widget`. The warm reads every file that
    // could hold the name before a prefix match may answer, so it must read the
    // one spelling it with an underscore, though the capped pass never gets there.
    // Without the prefix match, nothing literal is found until it does, which is
    // when a fuzzy search stops polling for one.
    let env = [NO_CHILD[0], ("RQ_COLLECT_CAP", "1")];
    let cases = [
        ("FetchWidget", true),
        ("fetch-widget", true),
        ("FetchWidget", false),
    ];
    for (i, (q, prefix)) in cases.into_iter().enumerate() {
        let (dir, db) = scratch(&format!("demand-joiners-{i}"));
        if prefix {
            fs::write(
                dir.join("a.rb"),
                "class FetchWidgetWithRetryController\nend\n",
            )
            .unwrap();
        }
        for i in 0..10 {
            fs::write(
                dir.join(format!("m{i:02}.rb")),
                format!("class M{i}\nend\n"),
            )
            .unwrap();
        }
        fs::write(
            dir.join("zz.rb"),
            "module Z\n  def fetch_widget; end\nend\n",
        )
        .unwrap();
        git_init_commit(&dir);

        let (code, out, _) = rq_full(&db, &dir, &[q, "--json"], &env, None);
        assert_eq!(code, 0, "{q}: {out}");
        assert_eq!(json(&out)[0]["name"], "fetch_widget", "{q}: {out}");
    }
}

#[test]
fn a_deeply_nested_file_does_not_take_the_index_down_with_it() {
    // Every parser and walker recurses on nesting; generated code can nest an
    // expression thousands deep without a bracket.
    let (dir, db) = scratch("deep-nesting");
    let deep = format!("{}1", "1 + ".repeat(5_000));
    fs::write(dir.join("deep.go"), format!("package p\nvar x = {deep}\n")).unwrap();
    fs::write(dir.join("deep.rb"), format!("x = {deep}\n")).unwrap();
    fs::write(dir.join("widget.rb"), "class Widget\nend\n").unwrap();

    let (code, _) = rq(&db, &dir, &["--index"]);
    assert_eq!(code, 0);
    let (code, out) = rq(&db, &dir, &["Widget", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(json(&out)[0]["name"], "Widget", "{out}");
    // an outline parses on the caller's thread
    let (code, _) = rq(&db, &dir, &["--symbols", "deep.go"]);
    assert_eq!(code, 1, "nothing to outline, and no crash");
}

#[test]
fn a_partial_index_does_not_answer_a_constructor_call_with_its_class() {
    // the class is one hop from the constructor, which a reopening may hold
    let (dir, db) = scratch("partial-constructor");
    fs::create_dir_all(dir.join("app")).unwrap();
    fs::create_dir_all(dir.join("lib")).unwrap();
    fs::write(dir.join("app/gadget.rb"), "class Gadget\nend\n").unwrap();
    fs::write(
        dir.join("lib/init.rb"),
        "class Gadget\n  def initialize; end\nend\n",
    )
    .unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index", "app"]);

    let (code, out, _) = rq_full(&db, &dir, &["Gadget.new", "--json"], &NO_CHILD, None);
    assert_eq!(code, 0, "{out}");
    let top = &json(&out)[0];
    assert_eq!(
        (&top["name"], &top["file"]),
        (&"initialize".into(), &"lib/init.rb".into()),
        "{out}"
    );
}

#[test]
fn a_cold_constructor_search_reads_the_owners_files() {
    // `Widget.new` runs `initialize`, which a file can define without the
    // text `new`: the warm must read it before another class's answers.
    let (dir, db) = scratch("demand-constructor");
    fs::write(
        dir.join("a.rb"),
        "class Gadget\n  def initialize(x)\n    @x = x.new\n  end\nend\n",
    )
    .unwrap();
    for i in 0..10 {
        fs::write(
            dir.join(format!("m{i:02}.rb")),
            format!("class M{i}\nend\n"),
        )
        .unwrap();
    }
    fs::write(
        dir.join("zz.rb"),
        "class Widget\n  def initialize\n  end\nend\n",
    )
    .unwrap();
    git_init_commit(&dir);

    let env = [NO_CHILD[0], ("RQ_COLLECT_CAP", "1")];
    let (code, out, _) = rq_full(&db, &dir, &["Widget.new", "--json"], &env, None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(json(&out)[0]["file"], "zz.rb", "{out}");
}

#[test]
fn a_search_waits_on_another_process_still_indexing() {
    // Another writer holds the index mid-build: this search's own warm can't
    // write, and ending is not the index being done. It waits, and answers
    // with the definition once the writer lets go.
    let (dir, db) = prefix_and_exact("partial-other");
    rq(&db, &dir, &["--index", "app"]);
    let (conn, mark) = hold_as_another_indexer(&db, &dir);

    let child = rq_cmd(&db, &dir)
        .args(["User", "--json", "--wait", "30s"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("run rq");
    std::thread::sleep(std::time::Duration::from_millis(1500));
    conn.execute_batch("COMMIT").unwrap();
    conn.execute("DELETE FROM meta WHERE key = ?1", rusqlite::params![mark])
        .unwrap();

    let run = child.wait_with_output().unwrap();
    let out = String::from_utf8_lossy(&run.stdout);
    assert_eq!(run.status.code(), Some(0), "{out}");
    assert_eq!(json(&out)[0]["name"], "User", "{out}");
}

/// Hold `db` the way another rq mid-pass does: a live pass mark on the
/// checkout at `dir` (this test's pid) and the write lock, so a search's own
/// warm can neither finish the index nor see it finish.
fn hold_as_another_indexer(db: &Path, dir: &Path) -> (rusqlite::Connection, String) {
    let root = dir.canonicalize().unwrap();
    let mark = format!("pass:{}:{}", root.display(), std::process::id());
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, strftime('%s', 'now'))",
        rusqlite::params![mark],
    )
    .unwrap();
    conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    (conn, mark)
}

#[test]
fn an_explicit_wait_bounds_an_interactive_search_while_another_process_indexes() {
    // Unbounded, an interactive search follows the other indexer until it
    // finishes or stalls (`indexer_stall`, 5s): the test holds its write lock
    // and writes nothing. `--wait 1s` must end the polling well short of that.
    use std::io::{BufRead, Read};
    let (dir, db) = prefix_and_exact("wait-tty");
    rq(&db, &dir, &["--index", "app"]);
    let (conn, mark) = hold_as_another_indexer(&db, &dir);

    let mut child = rq_cmd(&db, &dir)
        .args(["User", "--wait", "1s", "--profile"])
        .env("RQ_ASSUME_INTERACTIVE", "1")
        // a warm child would wait out the held writer too; a detached one
        // does that after the search has exited
        .envs(NO_CHILD)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("run rq");
    let stdout = child.stdout.take().expect("stdout piped");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = std::io::BufReader::new(stdout).read_line(&mut line);
        let _ = tx.send(line);
    });
    let answer = rx.recv_timeout(std::time::Duration::from_secs(30));
    let answered = std::time::Instant::now();
    // held until the run exits: what it writes besides the index is
    // bookkeeping, and its own warm stops at the answer, so neither may wait
    // out the other writer
    let status = child.wait().unwrap();
    let exiting = answered.elapsed();
    conn.execute_batch("COMMIT").unwrap();
    conn.execute("DELETE FROM meta WHERE key = ?1", rusqlite::params![mark])
        .unwrap();
    let mut profile = String::new();
    child
        .stderr
        .take()
        .expect("stderr piped")
        .read_to_string(&mut profile)
        .unwrap();
    let answer = answer.expect("an answer while the other indexer holds the lock");
    assert!(answer.contains("User"), "{answer}");
    assert_eq!(status.code(), Some(2), "{profile}");
    // the polling `--wait` bounds, setup aside
    let polled = profile_ms(&profile, "query");
    assert!(
        polled < 4000.0,
        "polled {polled}ms past a 1s wait: {profile}"
    );
    // a search's busy timeout is 3 s
    assert!(
        exiting < std::time::Duration::from_secs(2),
        "exited {exiting:?} after answering: {profile}"
    );
    for bookkeeping in ["setup: branch files", "after: record usage"] {
        let spent = profile_ms(&profile, bookkeeping);
        assert!(spent < 2000.0, "{bookkeeping} {spent}ms: {profile}");
    }
}

#[test]
fn a_query_behind_a_long_writer_exits_with_its_answer() {
    // an older store's one full rewrite holds the lock for seconds; a search
    // answers from a read, and each of its bookkeeping writes used to wait
    // out its own 100 ms behind it before the process could exit
    use std::io::BufRead;
    let (dir, db) = prefix_and_exact("bookkeeping-busy");
    rq(&db, &dir, &["--index"]);
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch("BEGIN IMMEDIATE").unwrap();

    let mut child = rq_cmd(&db, &dir)
        .args(["User", "--no-wait", "--profile"])
        .envs(NO_CHILD)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("run rq");
    let mut stdout = std::io::BufReader::new(child.stdout.take().expect("stdout piped"));
    let mut first = String::new();
    stdout.read_line(&mut first).unwrap();
    let answered = std::time::Instant::now();
    let out = child.wait_with_output().unwrap();
    let exiting = answered.elapsed();
    conn.execute_batch("COMMIT").unwrap();
    let profile = String::from_utf8_lossy(&out.stderr);

    assert_eq!(out.status.code(), Some(0), "{first}");
    // the one wait goes before the answer; the usage write after it tries
    // without, where a wait is a sleep of at least 100 ms
    let usage = profile_ms(&profile, "after: record usage");
    assert!(usage < 100.0, "the usage write waited {usage}ms: {profile}");
    // a write that waits out the writer takes 3 s
    assert!(
        exiting < std::time::Duration::from_secs(2),
        "exited {exiting:?} after answering: {profile}"
    );
}

/// The milliseconds `--profile` reports for the span named `name`.
fn profile_ms(profile: &str, name: &str) -> f64 {
    profile
        .lines()
        .find_map(|l| l.trim_start().strip_prefix(name)?.strip_prefix(' '))
        .and_then(|rest| rest.trim_start().split("ms").next()?.parse::<f64>().ok())
        .unwrap_or_else(|| panic!("no {name} row: {profile}"))
}

/// A checkout indexed only under `a/`, where a prefix match for `Widget`
/// lives; the exact definition under `z/` is unread.
fn partly_indexed_elsewhere(label: &str) -> (Scratch, PathBuf) {
    let (dir, db) = scratch(label);
    fs::create_dir_all(dir.join("a")).unwrap();
    fs::create_dir_all(dir.join("z")).unwrap();
    fs::write(dir.join("a/widget.rb"), "class WidgetThing\nend\n").unwrap();
    fs::write(dir.join("z/widget.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index", "a"]);
    (dir, db)
}

/// A second repo, committed, sharing `db`'s index.
fn another_repo(label: &str) -> Scratch {
    let (dir, _) = scratch(label);
    fs::write(dir.join("other.rb"), "class Other\nend\n").unwrap();
    git_init_commit(&dir);
    dir
}

#[test]
fn across_checkouts_a_partial_one_nothing_is_indexing_answers_and_says_so() {
    let (r1, db) = partly_indexed_elsewhere("all-idle");
    let r2 = another_repo("all-idle-here");
    rq(&db, &r2, &["--index"]);

    // the warm this search leaves behind is for r2, not r1, and a retry from
    // here reads no more of r1: an answer, disclosed, not a request to retry
    let (code, out, _) = rq_full(
        &db,
        &r2,
        &["-a", "Widget", "--json"],
        &[("RQ_WARM_DETACH", "1")],
        None,
    );
    assert_eq!(code, 0, "{out}");
    let top = &json(&out)[0];
    assert_eq!(top["name"], "WidgetThing", "{out}");
    assert_eq!(top["warming"]["interrupted"], true, "{out}");
    let hint = top["warming"]["hint"].as_str().unwrap();
    let r1_root = r1.canonicalize().unwrap();
    assert!(
        hint.contains(&format!("rq --index {}", r1_root.display())),
        "names the checkout to index: {out}"
    );
}

#[test]
fn across_checkouts_this_ones_demand_walk_does_not_settle_another_still_indexing() {
    let (r1, db) = partly_indexed_elsewhere("all-busy");
    let r3 = another_repo("all-busy-here");
    let root = r1.canonicalize().unwrap();
    let conn = rusqlite::Connection::open(&db).unwrap();
    let mark = format!("pass:{}:{}", root.display(), std::process::id());
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, strftime('%s', 'now'))",
        rusqlite::params![mark],
    )
    .unwrap();

    // r3's own walk reads every file of r3 holding the name; r1's `z/` is
    // still to come from the process indexing it, which the search waits on
    let (code, out, _) = rq_full(
        &db,
        &r3,
        &["-a", "Widget", "--json", "--wait", "2"],
        &[],
        None,
    );
    assert_eq!(code, 2, "{out}");
    assert_eq!(json(&out)["provisional"][0]["name"], "WidgetThing", "{out}");
}

#[test]
fn files_read_and_the_tree_count_the_same_files() {
    // an explicit index reads untracked files too; they belong in `of` as
    // much as in `read`, or the unread tracked files vanish from the count
    let (dir, db) = scratch("span-untracked");
    fs::create_dir_all(dir.join("app")).unwrap();
    fs::create_dir_all(dir.join("models")).unwrap();
    fs::write(
        dir.join("app/fields.rb"),
        "class UserFieldsController\nend\n",
    )
    .unwrap();
    fs::write(dir.join("models/user.rb"), "class User\nend\n").unwrap();
    git_init_commit(&dir);
    for i in 0..3 {
        fs::write(
            dir.join(format!("app/u{i}.rb")),
            format!("class U{i}\nend\n"),
        )
        .unwrap();
    }
    rq(&db, &dir, &["--index", "app"]);

    let (code, out, _) = rq_full(&db, &dir, &["User", "--json", "--no-wait"], &[], None);
    assert_eq!(code, 2, "{out}");
    let w = &json(&out)["warming"];
    assert_eq!((&w["read"], &w["of"]), (&4.into(), &5.into()), "{out}");
}

#[test]
fn a_tree_never_counted_is_counted_when_asked_and_never_null() {
    // an index an older rq left half-built recorded no span
    let (dir, db) = prefix_and_exact("span-missing");
    rq(&db, &dir, &["--index", "models"]);
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute("DELETE FROM meta WHERE key LIKE 'span:%'", [])
        .unwrap();

    // --status counts it as a hit does
    let (_, out) = rq(&db, &dir, &["--status", "--json"]);
    assert_eq!(json(&out)[0]["of"], 2, "{out}");
    conn.execute("DELETE FROM meta WHERE key LIKE 'span:%'", [])
        .unwrap();

    let (code, out, _) = rq_full(&db, &dir, &["User", "--json", "--no-wait"], &NO_CHILD, None);
    assert_eq!(code, 0, "{out}");
    let w = &json(&out)[0]["warming"];
    assert_eq!((&w["read"], &w["of"]), (&1.into(), &2.into()), "{out}");
    // ...once: the count is kept for the next query
    let kept: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM meta WHERE key LIKE 'span:%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kept, 1);
}

#[test]
fn a_tree_that_cannot_be_counted_backs_no_confidence() {
    // outside git nothing counts the tree short of walking it all
    let (dir, db) = scratch("span-non-git");
    fs::create_dir_all(dir.join("app")).unwrap();
    fs::create_dir_all(dir.join("models")).unwrap();
    fs::write(
        dir.join("app/fields.rb"),
        "class UserFieldsController\nend\n",
    )
    .unwrap();
    fs::write(dir.join("models/user.rb"), "class User\nend\n").unwrap();
    rq(&db, &dir, &["--index", ".", "--path", "models"]);

    let (code, out, _) = rq_full(&db, &dir, &["User", "--json", "--no-wait"], &[], None);
    assert_eq!(code, 0, "{out}");
    let top = &json(&out)[0];
    assert!(!out.contains("null"), "omitted, never null: {out}");
    assert!(top["warming"].get("of").is_none(), "{out}");
    assert_eq!(top["confidence"], 0.0, "{out}");
}

#[test]
fn status_reads_a_checkout_a_live_pass_is_filling_as_warming() {
    // a cold pass reads for the name before it writes a file
    let (dir, db) = prefix_and_exact("status-live-pass");
    rq(&db, &dir, &["--index", "app"]);
    let root = dir.canonicalize().unwrap();
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch("DELETE FROM coverage; DELETE FROM checkout_files;")
        .unwrap();
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, strftime('%s', 'now'))",
        rusqlite::params![format!("pass:{}:{}", root.display(), std::process::id())],
    )
    .unwrap();

    let (code, out, _) = rq_full(&db, &dir, &["--status", "--json"], &[], None);
    assert_eq!(code, 0, "{out}");
    let row = &json(&out)[0];
    assert_eq!(row["status"], "warming", "{out}");
    assert_eq!((&row["files"], &row["of"]), (&0.into(), &2.into()), "{out}");
    let (_, out, _) = rq_full(&db, &dir, &["--status"], &[], None);
    assert!(out.contains("0 of 2 files"), "{out}");
}

#[test]
fn a_warming_miss_says_how_far_the_index_got() {
    let (dir, db) = prefix_and_exact("miss-progress");
    rq(&db, &dir, &["--index", "app"]);

    let (code, out, _) = rq_full(
        &db,
        &dir,
        &["Gadget", "--json", "--no-wait"],
        &NO_CHILD,
        None,
    );
    assert_eq!(code, 2, "{out}");
    let v = json(&out);
    assert_eq!(v["status"], "warming", "{out}");
    assert_eq!(
        (&v["warming"]["read"], &v["warming"]["of"]),
        (&1.into(), &2.into()),
        "{out}"
    );

    let (_, _, err) = rq_full(&db, &dir, &["Gadget", "--no-wait"], &NO_CHILD, None);
    assert!(err.contains("1 of 2 files read"), "{err}");

    // keys in the order a result's `warming` lists them, as one -J stream mixes both
    let (_, out, _) = rq_full(
        &db,
        &dir,
        &["Gadget", "--ndjson", "--no-wait"],
        &NO_CHILD,
        None,
    );
    assert!(
        out.contains("\"warming\":{\"read\":1,\"of\":2,\"interrupted\":"),
        "{out}"
    );
}

#[test]
fn a_live_candidate_is_scaled_as_an_indexed_one_is() {
    // Mid first pass (files held, no coverage yet) `--no-wait` blends a live
    // scan into the index's answer: every candidate is on one scale, the
    // share of the tree the index has read, and says so.
    let (dir, db) = scratch("live-scaled");
    fs::create_dir_all(dir.join("app")).unwrap();
    fs::create_dir_all(dir.join("models")).unwrap();
    fs::write(dir.join("app/tool.rb"), "class AdminUserTool\nend\n").unwrap();
    fs::write(dir.join("models/user.rb"), "class User\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index", "app"]);
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute("DELETE FROM coverage", [])
        .unwrap();

    for query in ["User", "Usr"] {
        let (_, out, _) = rq_full(
            &db,
            &dir,
            &[query, "--json", "--no-wait", "-l", "5"],
            &NO_CHILD,
            None,
        );
        let v = json(&out);
        let hits = v.as_array().or(v["provisional"].as_array()).expect("hits");
        assert!(
            hits.iter().any(|h| h["source"] == "live"),
            "{query}: the scan answered: {out}"
        );
        for hit in hits {
            let w = &hit["warming"];
            assert_eq!(
                (&w["read"], &w["of"]),
                (&1.into(), &2.into()),
                "{query}: {out}"
            );
            assert!(hit["confidence"].as_f64().unwrap() <= 0.5, "{query}: {out}");
        }
    }
}

#[test]
fn a_pass_past_its_reads_says_it_is_finishing() {
    // `read` stands still while a pass rebuilds its name index and reads
    // commit times: `phase` says why, wherever `warming` is reported
    let (dir, db) = prefix_and_exact("phase");
    rq(&db, &dir, &["--index", "app"]);
    let root = dir.canonicalize().unwrap();
    let me = std::process::id();
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, strftime('%s', 'now'))",
        [format!("pass:{}:{me}", root.display())],
    )
    .unwrap();

    // a pass that records no phase (an older rq's) has none to report
    let (_, out, _) = rq_full(
        &db,
        &dir,
        &["Gadget", "--json", "--no-wait"],
        &NO_CHILD,
        None,
    );
    assert!(!out.contains("phase"), "{out}");

    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, 'finishing:' || (strftime('%s', 'now') - 7))",
        [format!("phase:{}:{me}", root.display())],
    )
    .unwrap();
    let finishing = |w: &serde_json::Value, what: &str| {
        assert_eq!(w["phase"], "finishing", "{what}: {w}");
        let secs = w["phase_secs"].as_i64().unwrap_or(-1);
        assert!((7..60).contains(&secs), "{what}: {w}");
    };
    let (code, out, _) = rq_full(
        &db,
        &dir,
        &["Gadget", "--json", "--no-wait"],
        &NO_CHILD,
        None,
    );
    assert_eq!(code, 2, "{out}");
    finishing(&json(&out)["warming"], "a miss");
    let (code, out, _) = rq_full(&db, &dir, &["User", "--json", "--no-wait"], &NO_CHILD, None);
    assert_eq!(code, 2, "{out}");
    let v = json(&out);
    finishing(&v["warming"], "provisional");
    finishing(&v["provisional"][0]["warming"], "a provisional hit");
    let (code, out, _) = rq_full(
        &db,
        &dir,
        &["UserFieldsController", "--json", "--no-wait"],
        &NO_CHILD,
        None,
    );
    assert_eq!(code, 0, "{out}");
    finishing(&json(&out)[0]["warming"], "a hit");
    let (_, out, _) = rq_full(&db, &dir, &["--status", "--json"], &NO_CHILD, None);
    finishing(&json(&out)[0], "--status");

    // text says what JSON says
    let (_, _, err) = rq_full(&db, &dir, &["Gadget", "--no-wait"], &NO_CHILD, None);
    assert!(err.contains("1 of 2 files read, finishing"), "{err}");
    let (_, out, _) = rq_full(&db, &dir, &["--status"], &NO_CHILD, None);
    assert!(out.contains("1 of 2 files, finishing"), "{out}");
}

#[test]
fn a_provisional_match_has_a_results_shape() {
    let (dir, db) = prefix_and_exact("provisional-shape");
    rq(&db, &dir, &["--index", "app"]);
    let (_, out, _) = rq_full(&db, &dir, &["User", "--json", "--no-wait"], &[], None);
    rq(&db, &dir, &["--index"]);
    let (_, hit, _) = rq_full(&db, &dir, &["UserFieldsController", "--json"], &[], None);

    // keys in the order a result lists them, not sorted
    let keys = |s: &str| -> Vec<String> {
        s.lines()
            .filter(|l| l.starts_with("      \"") || l.starts_with("    \""))
            .filter_map(|l| l.trim().split('"').nth(1).map(str::to_string))
            .filter(|k| k != "warming" && k != "features")
            .take(5)
            .collect()
    };
    let provisional = out.split("\"provisional\": [").nth(1).unwrap_or_default();
    assert_eq!(keys(provisional), keys(&hit), "{out}\n{hit}");
}

/// A complete repo holding only a prefix match for `Widget`, and another
/// whose exact `class Widget` is unread while a live process (this test)
/// marks a pass over it.
fn complete_here_partial_elsewhere(label: &str) -> (Scratch, Scratch, PathBuf) {
    let (other, db) = scratch(label);
    fs::create_dir_all(other.join("x")).unwrap();
    fs::create_dir_all(other.join("y")).unwrap();
    fs::write(other.join("x/thing.rb"), "class Thing\nend\n").unwrap();
    fs::write(other.join("y/widget.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&other);
    rq(&db, &other, &["--index", "x"]);
    let here = another_repo(&format!("{label}-here"));
    fs::write(here.join("maker.rb"), "def widget_maker\nend\n").unwrap();
    git_init_commit(&here);
    rq(&db, &here, &["--index"]);
    let conn = rusqlite::Connection::open(&db).unwrap();
    let mark = format!(
        "pass:{}:{}",
        other.canonicalize().unwrap().display(),
        std::process::id()
    );
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, strftime('%s', 'now'))",
        rusqlite::params![mark],
    )
    .unwrap();
    (other, here, db)
}

#[test]
fn across_checkouts_a_complete_ones_match_waits_on_another_still_indexing() {
    let (other, here, db) = complete_here_partial_elsewhere("all-complete-here");

    let (code, out, _) = rq_full(
        &db,
        &here,
        &["-a", "widget", "--json", "--no-wait"],
        &[],
        None,
    );
    assert_eq!(code, 2, "{out}");
    let v = json(&out);
    assert_eq!(v["provisional"][0]["name"], "widget_maker", "{out}");
    // the checkout that holds the answer back is the one named
    let root = other.canonicalize().unwrap();
    assert_eq!(v["warming"]["interrupted"], false, "{out}");
    let hint = v["warming"]["hint"].as_str().unwrap();
    assert!(
        hint.contains(&format!("rq --index {}", root.display())),
        "{out}"
    );
    assert!(!hint.contains("this checkout"), "it's another one: {out}");

    let (code, _, err) = rq_full(&db, &here, &["-a", "widget", "--no-wait"], &[], None);
    assert_eq!(code, 2);
    assert!(
        err.contains(&format!("rq --index {}", root.display())),
        "text names it too: {err}"
    );
}

#[test]
fn across_checkouts_a_complete_ones_search_follows_another_indexer() {
    let (other, here, db) = complete_here_partial_elsewhere("all-follow");
    let indexer = {
        let (db, other) = (db.clone(), other.to_path_buf());
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(800));
            rq(&db, &other, &["--index"]);
        })
    };

    let (code, out, _) = rq_full(
        &db,
        &here,
        &["-a", "Widget", "--json", "--wait", "20"],
        &[],
        None,
    );
    indexer.join().unwrap();
    assert_eq!(code, 0, "{out}");
    assert_eq!(json(&out)[0]["name"], "Widget", "{out}");
}

#[test]
fn a_warm_child_keeps_going_past_its_budget_while_it_makes_progress() {
    // one file a pass, and a budget a few passes fill: a child that stopped
    // at its budget would leave the checkout part-read with nobody indexing it
    let (dir, db) = scratch("warm-past-budget");
    for i in 0..60 {
        fs::write(dir.join(format!("w{i}.rb")), format!("class W{i}\nend\n")).unwrap();
    }
    git_init_commit(&dir);
    let root = dir.canonicalize().unwrap();
    let (code, _, _) = rq_full(
        &db,
        &dir,
        &["--warm", root.to_str().unwrap()],
        &[("RQ_WARM_BUDGET_MS", "200"), ("RQ_COLLECT_CAP", "1")],
        None,
    );
    assert_eq!(code, 0);
    let (_, out) = rq(&db, &dir, &["--status", "--json"]);
    let rows = json(&out);
    assert_eq!(rows[0]["status"], "complete", "{out}");
    assert_eq!(rows[0]["files"], 60, "{out}");
}

#[test]
fn a_sparse_checkout_spans_only_the_files_it_has() {
    let (dir, db) = scratch("sparse");
    for d in 0..5 {
        fs::create_dir_all(dir.join(format!("d{d}"))).unwrap();
        for f in 0..2 {
            fs::write(
                dir.join(format!("d{d}/w{f}.rb")),
                format!("class W{d}x{f}\nend\n"),
            )
            .unwrap();
        }
    }
    git_init_commit(&dir);
    let git = |args: &[&str]| {
        let out = git_cmd(&dir).args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["sparse-checkout", "set", "d0"]);
    // skip-worktree on a file still on disk (hiding local edits) keeps it
    git(&["update-index", "--skip-worktree", "d0/w0.rb"]);
    assert!(
        !dir.join("d1").try_exists().unwrap(),
        "the cone leaves d1 out"
    );
    rq(&db, &dir, &["--index", "--path", "d0"]);

    let (code, out, _) = rq_full(&db, &dir, &["W0x", "--json", "--no-wait"], &[], None);
    assert!(code == 0 || code == 2, "{out}");
    let v = json(&out);
    let w = if v.is_array() {
        &v[0]["warming"]
    } else {
        &v["warming"]
    };
    assert_eq!((&w["read"], &w["of"]), (&2.into(), &2.into()), "{out}");
}

#[test]
fn an_untracked_file_an_explicit_index_read_survives_a_warm_completing_the_checkout() {
    let (dir, db) = scratch("untracked-kept");
    fs::create_dir_all(dir.join("a")).unwrap();
    fs::create_dir_all(dir.join("b")).unwrap();
    fs::write(dir.join("a/tracked.rb"), "class Tracked\nend\n").unwrap();
    fs::write(dir.join("b/other.rb"), "class Other\nend\n").unwrap();
    git_init_commit(&dir);
    fs::write(dir.join("a/untracked1.rb"), "class Untracked1\nend\n").unwrap();
    fs::write(dir.join("a/gone.rb"), "class Gone\nend\n").unwrap();
    rq(&db, &dir, &["--index", "--path", "a"]);
    fs::remove_file(dir.join("a/gone.rb")).unwrap();

    // a search's warm reads the rest from git's index and completes the checkout
    let (code, out, _) = rq_full(&db, &dir, &["Other", "--json"], &[], None);
    assert_eq!(code, 0, "{out}");
    let (_, status) = rq(&db, &dir, &["--status", "--json"]);
    assert_eq!(json(&status)[0]["status"], "complete", "{status}");

    let (code, out, _) = rq_full(&db, &dir, &["Untracked1", "--json"], &[], None);
    assert_eq!(code, 0, "still on disk, still indexed: {out}");
    let (code, out, _) = rq_full(&db, &dir, &["Gone", "--json"], &[], None);
    assert_eq!(code, 1, "deleted, forgotten: {out}");
}

#[test]
fn an_explicit_index_waits_out_another_writer_holding_the_lock_a_while() {
    // a cold pass's end rebuilds the name index in one transaction, which on
    // a large repo holds the lock past a search's busy timeout. Only a pass's
    // longer wait says it's waiting.
    let (dir, db) = prefix_and_exact("index-waits");
    rq(&db, &dir, &["--index", "app"]);
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch("BEGIN IMMEDIATE").unwrap();

    let cue = "waiting for another rq";
    let (code, out, err) = rq_at_terminal(&db, &dir, &["--index"], &[], cue, |_| {
        conn.execute_batch("COMMIT").unwrap();
    });
    assert_eq!(code, Some(0), "{out}{err}");
    assert!(err.contains(cue), "{err}");
}

#[test]
fn across_checkouts_a_terminal_search_shows_the_indexer_it_follows_and_leaves_one_that_stalls() {
    // another process marks a pass over `other` and writes nothing more —
    // stopped, or a crashed pass's mark on a reused pid
    let (other, here, db) = complete_here_partial_elsewhere("all-tty-stall");
    let cue = format!("indexing {}", other.file_name().unwrap().display());

    // past the pause a progress line waits for
    let stall = [("RQ_INDEXER_STALL_MS", "1500")];
    let args = ["-a", "widget"];
    let (code, out, err) = rq_at_terminal(&db, &here, &args, &stall, &cue, |_| {});
    assert_eq!(code, Some(2), "{err}");
    assert!(out.contains("widget_maker"), "{out}");
    assert!(err.contains(&cue), "{err}");
}

#[test]
fn across_checkouts_ctrl_c_at_a_terminal_prints_what_is_known() {
    let (_other, here, db) = complete_here_partial_elsewhere("all-tty-int");

    // so only the signal ends it
    let patient = [("RQ_INDEXER_STALL_MS", "600000")];
    let args = ["-a", "widget"];
    let (code, out, err) = rq_at_terminal(&db, &here, &args, &patient, "indexing", |rq| {
        // SAFETY: SIGINT to our own child, not yet waited on.
        unsafe { libc::kill(rq.id() as libc::pid_t, libc::SIGINT) };
    });
    assert_eq!(code, Some(2), "{err}");
    assert!(out.contains("widget_maker"), "{out}");
}

#[test]
fn ctrl_c_ends_a_search_stuck_in_one_statement() {
    let (_other, here, db) = complete_here_partial_elsewhere("all-tty-stuck");
    let conn = rusqlite::Connection::open(&db).unwrap();

    let patient = [("RQ_INDEXER_STALL_MS", "600000")];
    let args = ["-a", "widget"];
    let mut signalled = None;
    let (code, out, err) = rq_at_terminal(&db, &here, &args, &patient, "indexing", |rq| {
        // from now on, a read of any symbol never ends
        conn.execute_batch(
            "ALTER TABLE symbols RENAME TO real_symbols;
             CREATE VIEW symbols AS SELECT real_symbols.* FROM (
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n)
                 SELECT i FROM n WHERE i < 0
             ) CROSS JOIN real_symbols;",
        )
        .unwrap();
        // past the poll in flight, so the next one is stuck
        std::thread::sleep(std::time::Duration::from_millis(500));
        // SAFETY: SIGINT to our own child, not yet waited on.
        unsafe { libc::kill(rq.id() as libc::pid_t, libc::SIGINT) };
        signalled = Some(std::time::Instant::now());
    });
    let took = signalled.expect("rq was signalled").elapsed();
    assert_eq!(code, None, "ended by the signal: {out}{err}");
    // the helper kills a child that never leaves, at 60 s
    assert!(took < std::time::Duration::from_secs(20), "{took:?}");
}

#[test]
fn an_index_blocked_by_another_writer_says_so_and_gives_up_after_one_wait() {
    let (dir, db) = scratch("index-blocked");
    fs::write(dir.join("a.rb"), "class Alpha\nend\n").unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);
    let holder = rusqlite::Connection::open(&db).unwrap();
    holder
        .execute_batch("BEGIN IMMEDIATE; INSERT OR REPLACE INTO meta VALUES ('held', '1');")
        .unwrap();

    let start = std::time::Instant::now();
    let (code, out, err) = rq_full(
        &db,
        &dir,
        &["--index"],
        &[
            ("RQ_ASSUME_INTERACTIVE", "1"),
            ("RQ_WRITER_WAIT_MS", "2000"),
        ],
        None,
    );
    let waited = start.elapsed();
    holder.execute_batch("COMMIT").unwrap();
    assert_eq!(code, 74, "{out}{err}");
    assert!(err.contains("waiting for another rq"), "{err}");
    // one wait, not one per write
    assert!(waited < std::time::Duration::from_secs(4), "{waited:?}");
}

#[test]
fn every_mode_answers_json() {
    // Each mode in clap's exclusive `mode` group (the cli unit test
    // `every_mode_is_run_with_json` keeps this list whole), run with --json:
    // a mode added without structured output fails here, not in a caller's
    // parser.
    let runs: [(&str, &[&str]); 6] = [
        ("index", &["--index"]),
        ("symbols", &["--symbols", "a.rb"]),
        ("status", &["--status"]),
        ("storage", &["--storage"]),
        ("usage", &["--usage"]),
        ("drop", &["--drop"]),
    ];
    let (dir, db) = scratch("mode-json");
    fs::write(dir.join("a.rb"), "class Widget\nend\n").unwrap();
    git_init_commit(&dir);
    for (mode, args) in runs {
        let (_, out, err) = rq_both(&db, &dir, &[args, &["--json"]].concat());
        serde_json::from_str::<serde_json::Value>(&out)
            .unwrap_or_else(|e| panic!("--{mode} --json: {e}: {out:?} {err}"));
    }
}

#[test]
fn rq_open_offers_the_picker_only_result_lines() {
    // A signature line picked in fzf would open the bare repo root.
    let (dir, db) = scratch("rq-open");
    fs::write(
        dir.join("a.rb"),
        "class Base\nend\nmodule Persistence\n  def save; end\nend\n",
    )
    .unwrap();
    git_init_commit(&dir);
    rq(&db, &dir, &["--index"]);

    // stubs: fzf echoes what it's offered on stderr and picks the second
    // line; code prints where it was sent
    let stubs = dir.join("stubs");
    fs::create_dir(&stubs).unwrap();
    for (name, body) in [
        ("fzf", "tee /dev/stderr | sed -n 2p"),
        ("code", "echo \"$3\""),
    ] {
        let path = stubs.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
        fs::set_permissions(&path, perms).unwrap();
    }
    let rq_dir = Path::new(env!("CARGO_BIN_EXE_rq")).parent().unwrap();
    let path = format!(
        "{}:{}:{}",
        stubs.display(),
        rq_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    // the harness's environment, on the script instead of the binary
    let harness = rq_cmd(&db, &dir);
    let mut cmd = std::process::Command::new("bash");
    for (key, value) in harness.get_envs() {
        match value {
            Some(v) => cmd.env(key, v),
            None => cmd.env_remove(key),
        };
    }
    let run = cmd
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("script/rq-open"))
        .arg("e")
        .env("PATH", path)
        .env("VISUAL", "code --wait")
        .current_dir(&dir)
        .output()
        .unwrap();
    let opened = String::from_utf8_lossy(&run.stdout).trim().to_string();

    let offered = String::from_utf8_lossy(&run.stderr);
    assert!(
        offered.lines().count() > 1 && offered.lines().all(|l| l.starts_with("a.rb:")),
        "{offered}"
    );
    let picked = offered.lines().nth(1).unwrap();
    let loc = picked.split_whitespace().next().unwrap();
    assert!(
        opened.ends_with(&format!("/{loc}")),
        "{opened:?} for {picked:?}"
    );
}
