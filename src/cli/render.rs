//! Printing results to a terminal: highlighted rows, `--show`'s bodies, and the progress line.

use super::*;

/// Print the ranked results (JSON array, NDJSON lines, or highlighted text).
/// `unshown`: a `--show` found no match clear enough to print instead.
pub(super) fn render_hits(
    args: &SearchArgs,
    hits: &[crate::search::Hit],
    unshown: bool,
) -> Result<(), Failure> {
    // Time to the first printed result, not to the last: rq streams, and the
    // sub-50 ms budget is about the first answer. A change that speeds the
    // total while delaying this one is a regression.
    let render_span = crate::profile::span("render");
    emit_hits(args, hits)?;
    if args.out != Output::Text {
        return Ok(());
    }
    drop(render_span);
    let color = match_color();
    let c = color.as_deref();
    let query = args.query;
    if unshown {
        // fell through from --show: no single confident match to print
        let total = hits.first().map_or(hits.len(), |h| h.total);
        let or_a_number = if crate::search::first_exact(hits, 1).is_empty() {
            ""
        } else {
            ", or print the first N exact matches with -l N"
        };
        eprintln!(
            "rq: no single confident match for {query:?} — {} of {total} candidates below; narrow the query to --show one{or_a_number}",
            hits.len()
        );
    }
    for hit in hits {
        println!("{}", heading(hit, query, c));
        if let Some(sig) = &hit.signature {
            println!("    {}", hl(sig, query, c));
        }
        if args.explain {
            let parts: Vec<String> = hit
                .features
                .iter()
                .map(|f| format!("{} {}", f.name, f.reported()))
                .collect();
            println!(
                "    confidence {:.2} · score {:.0} = {}",
                hit.confidence,
                hit.score,
                parts.join(" + ")
            );
        }
    }
    Ok(())
}

/// Is a human watching stderr? True for a real terminal; `RQ_ASSUME_INTERACTIVE`
/// forces it on so the progress/Ctrl-C path is exercisable under test (where
/// stderr is a pipe), mirroring the `RQ_*_BUDGET_MS` testing knobs.
pub(super) fn stderr_interactive() -> bool {
    std::io::stderr().is_terminal() || std::env::var_os("RQ_ASSUME_INTERACTIVE").is_some()
}

/// Whether to show the live "indexing…" progress heads-up and handle Ctrl-C
/// gracefully while a cold repo blocks — a human watching a plain-text terminal.
/// Piped / `--json` / `--ndjson` callers block silently instead (no line to draw,
/// no one to interrupt); the *decision to block* is the same for both.
pub(super) fn show_progress(out: Output, interactive: bool) -> bool {
    interactive && matches!(out, Output::Text)
}

/// A short, friendly name for the repo being indexed — its directory name, for
/// the progress line.
pub(super) fn repo_label(root: Option<&std::path::Path>) -> String {
    root.and_then(|r| r.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".into())
}

/// Redraw the in-place "indexing…" progress line on stderr (kept off stdout so
/// piped/`--json` output stays clean). The file count comes from the index the
/// background pass is filling, so it climbs as warming proceeds.
pub(super) fn draw_progress(store: &Store, checkout: Option<Checkout>, label: &str) {
    let files = checkout
        .and_then(|c| store.checkout_totals(c.id).ok())
        .map_or(0, |(f, _)| f);
    eprint!("\r\x1b[Krq: indexing {label}… {files} files");
    let _ = std::io::stderr().flush();
}

/// Erase the progress line so results print to a clean terminal.
pub(super) fn clear_progress() {
    eprint!("\r\x1b[K");
    let _ = std::io::stderr().flush();
}

/// Why a hit's text couldn't be read from its file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NoText {
    /// The file is gone from a checkout that's there.
    Gone,
    Unreadable,
    /// It holds other content than the hit's lines count in.
    Changed,
}

/// Fill each hit's definition line, and with `bodies` its full source, reading
/// each file once: one can hold thousands of the matches. Only ever from the
/// content the hit was read from, whoever has changed the file or the index
/// since. Returns the files, by checkout root and path, that had none to give
/// for some hit.
pub(super) fn read_definitions<'a>(
    hits: impl IntoIterator<Item = &'a mut crate::search::Hit>,
    bodies: bool,
) -> Vec<((String, String), NoText)> {
    let mut by_file: HashMap<(String, String), Vec<&mut crate::search::Hit>> = HashMap::new();
    for hit in hits {
        if let Some(root) = &hit.root {
            let file = (root.clone(), hit.file.clone());
            by_file.entry(file).or_default().push(hit);
        }
    }
    let mut without = Vec::new();
    for (file, hits) in by_file {
        let root = std::path::Path::new(&file.0);
        let source = match crate::index::read_source(&root.join(&file.1)) {
            Ok(source) => source,
            Err(e) => {
                let gone = e.kind() == std::io::ErrorKind::NotFound && root.is_dir();
                let why = if gone {
                    NoText::Gone
                } else {
                    NoText::Unreadable
                };
                without.push((file, why));
                continue;
            }
        };
        let content = Some(crate::index::content_id(&source));
        let lines: Vec<&str> = source.lines().collect();
        let mut changed = false;
        for hit in hits {
            if hit.content != content {
                changed = true;
                continue;
            }
            hit.signature = signature_in(&lines, hit.line);
            if bodies {
                hit.body = span_in(&lines, hit.line, hit.end_line.unwrap_or(hit.line));
            }
        }
        if changed {
            without.push((file, NoText::Changed));
        }
    }
    without
}

/// One stream, many questions: a row tagged with the query it answers, the
/// same way `no_match_code` already tags a miss.
#[derive(serde::Serialize)]
struct Tagged<'a> {
    query: &'a str,
    #[serde(flatten)]
    hit: &'a crate::search::Hit,
}

/// `--show`: print each hit's full source span, already read. JSON has it as
/// `body`: one object for a single match, the list's shape for several.
pub(super) fn show_definitions(
    args: &SearchArgs,
    hits: &mut [crate::search::Hit],
    left_out: &[(usize, &str)],
) -> Result<(), Failure> {
    for hit in hits.iter_mut() {
        hit.not_shown = left_out.iter().map(|(n, _)| n).sum();
    }
    if args.out != Output::Text {
        return match hits {
            [only] if !args.batch => emit_json(args.out, only),
            _ => emit_hits(args, hits),
        };
    }
    let color = match_color();
    let c = color.as_deref();
    for (i, hit) in hits.iter().enumerate() {
        if i > 0 {
            println!();
        }
        println!("{}", heading(hit, args.query, c));
        // end_line unknown (pre-v4 row) → at least the definition line
        if let Some(source) = hit.body.as_ref().or(hit.signature.as_ref()) {
            println!("{source}");
        }
    }
    if !left_out.is_empty() {
        let total: usize = left_out.iter().map(|(n, _)| n).sum();
        let why: Vec<String> = left_out.iter().map(|(n, w)| format!("{n} {w}")).collect();
        eprintln!(
            "rq: {total} more for {:?} not shown ({}); -l N prints the first N, or drop --show to list them",
            args.query,
            why.join(", ")
        );
    }
    let folded: usize = hits.iter().map(|h| h.declarations - 1).sum();
    if folded > 0 {
        let s = if folded == 1 { "" } else { "s" };
        eprintln!(
            "rq: {folded} more declaration{s} folded into what's printed; `also_in` in --json says where"
        );
    }
    Ok(())
}

/// The hits as JSON rows, each tagged with the query it answers in a batch.
fn emit_hits(args: &SearchArgs, hits: &[crate::search::Hit]) -> Result<(), Failure> {
    if !args.batch {
        return emit_rows(args.out, hits);
    }
    let rows: Vec<Tagged> = hits
        .iter()
        .map(|hit| Tagged {
            query: args.echo,
            hit,
        })
        .collect();
    emit_rows(args.out, &rows)
}

/// A result's `file:line  kind name · parent` line, matched chars lit.
fn heading(hit: &crate::search::Hit, query: &str, c: Option<&str>) -> String {
    let name = hl(&hit.name, query, c);
    let qualified = match &hit.parent {
        Some(p) => format!("{name} · {p}"),
        None => name,
    };
    format!(
        "{}:{}  {} {qualified}",
        hl_path(&hit.file, query, c),
        hit.line,
        kind_label(&hit.kind, hit.singleton),
    )
}

/// Lines `start..=end` (1-based, inclusive) of a file split into `lines`,
/// joined — clamped to the file's bounds. `None` if `start` is past the end.
fn span_in(lines: &[&str], start: i64, end: i64) -> Option<String> {
    let s = usize::try_from(start).ok()?.checked_sub(1)?;
    if s >= lines.len() {
        return None;
    }
    let e = usize::try_from(end).ok()?.clamp(s + 1, lines.len());
    Some(lines[s..e].join("\n"))
}

/// The trimmed source line `line` (1-based) of a file already split into
/// `lines`, if non-empty — a symbol's definition line. Takes the split rather
/// than the text so `--symbols` splits once: re-scanning from the top per
/// symbol is quadratic in a large file.
pub(super) fn signature_in(lines: &[&str], line: i64) -> Option<String> {
    let idx = usize::try_from(line).ok()?.checked_sub(1)?;
    let l = lines.get(idx)?.trim();
    (!l.is_empty()).then(|| l.to_string())
}

/// A result's kind as text prints it: a type's own member (a class method, a
/// `static` one) says so, as JSON's `singleton` does.
pub(super) fn kind_label(kind: &str, singleton: bool) -> std::borrow::Cow<'_, str> {
    if singleton {
        format!("singleton {kind}").into()
    } else {
        kind.into()
    }
}

/// The ANSI SGR code for highlighting matches, or `None` to disable color.
/// Off unless stdout is a terminal; honors `NO_COLOR`; takes the match style
/// from `GREP_COLORS` (`mt`/`ms`) when set, else grep's default bold red.
fn match_color() -> Option<String> {
    if std::env::var_os("NO_COLOR").is_some() || !std::io::stdout().is_terminal() {
        return None;
    }
    let style = std::env::var("GREP_COLORS").ok().and_then(|gc| {
        gc.split(':').find_map(|e| {
            e.strip_prefix("mt=")
                .or_else(|| e.strip_prefix("ms="))
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        })
    });
    Some(style.unwrap_or_else(|| "1;31".to_string()))
}

/// Highlight the chars of `text` that `query` matched (no-op when `color` is
/// `None`, e.g. piped output).
fn hl(text: &str, query: &str, color: Option<&str>) -> String {
    match color {
        Some(c) => highlight(text, &crate::search::match_positions(query, text), c),
        None => text.to_string(),
    }
}

/// Like [`hl`], but only over a path's filename — so matched chars light up in
/// `payrolls_controller.rb`, not scattered across the directory parts.
pub(super) fn hl_path(path: &str, query: &str, color: Option<&str>) -> String {
    let Some(c) = color else {
        return path.to_string();
    };
    let base_byte = path.rfind('/').map(|b| b + 1).unwrap_or(0);
    let base_start = path[..base_byte].chars().count();
    // align on the filename *stem* (drop the extension), the same string the
    // scorer matched — so the query can't straggle into `.rb` instead of lighting
    // up the logical name (`employees_controller`)
    let stem = crate::search::path_stem(path);
    let positions: Vec<usize> = crate::search::match_positions(query, stem)
        .into_iter()
        .map(|p| p + base_start)
        .collect();
    highlight(path, &positions, c)
}

/// Wrap the matched character positions of `text` in an ANSI color run.
/// Consecutive matched chars share one escape sequence.
pub(super) fn highlight(text: &str, positions: &[usize], color: &str) -> String {
    if positions.is_empty() {
        return text.to_string();
    }
    let matched: std::collections::HashSet<usize> = positions.iter().copied().collect();
    let mut out = String::new();
    let mut on = false;
    for (i, c) in text.chars().enumerate() {
        match (matched.contains(&i), on) {
            (true, false) => {
                out.push_str("\x1b[");
                out.push_str(color);
                out.push('m');
                on = true;
            }
            (false, true) => {
                out.push_str("\x1b[0m");
                on = false;
            }
            _ => {}
        }
        out.push(c);
    }
    if on {
        out.push_str("\x1b[0m");
    }
    out
}
