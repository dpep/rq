//! Whether what the index says is still true of the disk. Two questions,
//! asked once the search has run:
//!
//! - *Of the files under the hits* ([`Fresh::check_top`],
//!   [`Fresh::check_shown`]): a changed file is read in and the search runs
//!   again, a deleted one is no answer, and text is printed only from the
//!   content its row was read from. `index::refresh_files` compares one file
//!   with its rows.
//! - *Of the worktree under a miss* ([`Fresh::settle_miss`]): a name in no hit
//!   may be in an edit, so the miss stands only if nothing moved. It forks
//!   `git status`, so a hit leaves it to the warm child
//!   ([`Fresh::leave_warm`]), and a batch asks up front ([`freshen`]).

use super::*;
use crate::search::Matches;

/// What one search has learned of the disk since it asked the index.
pub(super) struct Fresh<'a> {
    on_disk: OnDisk,
    /// The HEAD a complete index reflects.
    indexed_head: Option<String>,
    /// The session's memo ([`Session::moved`]).
    moved: &'a mut Option<bool>,
}

impl<'a> Fresh<'a> {
    pub(super) fn new(store: &Store, asked: &Question, moved: &'a mut Option<bool>) -> Fresh<'a> {
        Fresh {
            on_disk: OnDisk::default(),
            indexed_head: (asked.indexed())
                .then(|| indexed_head(store, asked.checkout))
                .flatten(),
            moved,
        }
    }

    /// Check the files behind the top hits, and search again if any changed or
    /// went.
    pub(super) fn check_top(&mut self, store: &mut Store, asked: &Question, found: &mut Matches) {
        let top = found.hits.iter().take(asked.top);
        if self.on_disk.revalidate(store, top) {
            // the index still ranks what is gone, which leaves a window short
            let depth = if self.on_disk.gone.is_empty() {
                asked.depth
            } else {
                usize::MAX
            };
            self.search_again(store, asked, depth, found);
        }
    }

    /// Replace what the index gave `found` with what it holds now, ranked
    /// `depth` deep, less what is known to be gone from the disk, and keeping
    /// what a live scan gave. A search that fails leaves `found` be.
    fn search_again(&self, store: &Store, asked: &Question, depth: usize, found: &mut Matches) {
        if let Ok(again) = asked.search(store, depth) {
            let before = std::mem::replace(found, again);
            let scanned: Vec<_> = (before.hits.into_iter())
                .filter(|h| h.source == crate::search::Source::Live)
                .collect();
            if !scanned.is_empty() {
                asked.blend(found, scanned, before.reach, depth);
            }
        }
        self.on_disk.drop_gone(found);
    }

    /// Whether `hit` isn't known to be in a file that's gone.
    pub(super) fn stands(&self, hit: &crate::search::Hit) -> bool {
        self.on_disk.stands(hit)
    }

    /// Which of `hits` `--show` prints, by index: none, and the list prints.
    pub(super) fn picks(&self, args: &SearchArgs, hits: &[crate::search::Hit]) -> Vec<usize> {
        pick_shown(args, hits, |h| self.on_disk.printable(h))
    }

    /// Check what the first look didn't reach: what moved up in place of a hit
    /// that went is checked in turn, and `--show`'s [`Self::picks`] are read,
    /// where a body counts only when it's from the content the ranking read.
    /// Else the search runs again. Each change found has the next round look
    /// further ahead, so a branch switch under thousands of matches takes a few
    /// searches, not one for each `--limit`, and a round that finds none is the
    /// last.
    pub(super) fn check_shown(&mut self, store: &mut Store, asked: &Question, found: &mut Matches) {
        loop {
            let mut picks = Vec::new();
            if asked.args.show {
                attach_confidence(&mut found.hits);
                picks = self.picks(asked.args, &found.hits);
            }
            // with none picked, the list prints; confidence is over the runner-up
            let listed = if picks.is_empty() { asked.args.want } else { 0 }.max(2);
            let next: Vec<_> = (picks.iter().map(|&i| &found.hits[i]))
                .chain(found.hits.iter().take(listed.max(self.on_disk.ahead)))
                .filter(|h| !self.on_disk.checked(h))
                // a list takes a live scan's rows as they were just read
                .filter(|h| asked.args.show || h.source != crate::search::Source::Live)
                .collect();
            let outdated = if next.is_empty() {
                match self.on_disk.read_bodies(store, &mut found.hits, &picks) {
                    Bodies::Read => return,
                    Bodies::PickOthers => {
                        self.on_disk.look_further();
                        false
                    }
                    Bodies::Outdated => true,
                }
            } else {
                self.on_disk.revalidate(store, next)
            };
            if outdated {
                // the whole ranking, for the next round to look ahead in
                self.search_again(store, asked, usize::MAX, found);
                asked.narrow(&mut found.hits);
            }
        }
    }

    /// Fill in the definition line of each of `hits`, a list's.
    pub(super) fn read_signatures(&mut self, store: &mut Store, hits: &mut [crate::search::Hit]) {
        self.on_disk.distrust(store, read_definitions(hits, false));
    }

    /// Settle a `found` with nothing in it. On a complete index it is
    /// definitive only if the worktree hasn't moved since; returns whether it
    /// has, with the reindex dispatched.
    ///
    /// The question comes before a last search: asked after it, a warm's
    /// commit landing in between read as "nothing moved" and turned a name on
    /// disk into a definitive miss.
    pub(super) fn settle_miss(
        &mut self,
        store: &mut Store,
        asked: &Question,
        found: &mut Matches,
    ) -> bool {
        let Some(root) = asked.root.as_deref().filter(|_| asked.indexed()) else {
            return false;
        };
        if let Some(moved) = *self.moved {
            return moved;
        }
        let moved = worktree_moved(store, root, self.indexed_head.as_deref());
        *self.moved = Some(moved);
        if moved {
            spawn_detached_warm(root);
        } else {
            self.search_again(store, asked, asked.depth, found);
            asked.narrow(&mut found.hits);
            // what this found is as unchecked as what the first search did
            self.check_shown(store, asked, found);
        }
        moved
    }

    /// Hand a detached child whatever the index still lacks: the rest of a
    /// checkout this search found partly indexed, or, on a complete one, the
    /// worktree check a hit didn't wait for. The shell never waits on it.
    pub(super) fn leave_warm(&self, store: &Store, asked: &Question) {
        let Some(root) = asked.root.as_deref() else {
            return;
        };
        if asked.warming() {
            // this search's own warm may have finished the job
            if !asked.complete(store) {
                spawn_detached_warm(root);
            }
        } else if asked.indexed() && self.moved.is_none() {
            if recently_verified(store, root, self.indexed_head.as_deref()) {
                crate::trace!("warm: verified unchanged within the recheck window, not spawning");
            } else {
                spawn_detached_warm(root);
            }
        }
    }

    /// Which files `--show` would have printed from and couldn't, and why.
    pub(super) fn unprintable(&self) -> Option<String> {
        let mut files: Vec<String> = (self.on_disk.unprintable.iter())
            .map(|((_, file), why)| format!("{file} ({why})"))
            .collect();
        files.sort_unstable();
        let named = files[..files.len().min(3)].join(", ");
        match files.len() {
            0 => None,
            1..=3 => Some(named),
            n => Some(format!("{named} and {} more", n - 3)),
        }
    }
}

/// What a search has checked its hits against the disk for.
#[derive(Default)]
struct OnDisk {
    /// The files read, by checkout root and path in it.
    checked: HashSet<(String, String)>,
    /// Those of them the index would no longer hold: deleted, say.
    gone: HashSet<(String, String)>,
    /// Those `--show` would print from and can't, and why.
    unprintable: HashMap<(String, String), &'static str>,
    /// How often each held other content than the index's rows for it.
    outdated: HashMap<(String, String), u8>,
    /// Another writer holds the index: nothing more is refreshed, rather than
    /// wait for it file after file.
    blocked: bool,
    /// How far down the ranking to look, once something there had changed.
    ahead: usize,
}

/// What reading the bodies of the matches picked came to.
enum Bodies {
    Read,
    /// Some file can't be printed from: pick without it.
    PickOthers,
    /// Some file isn't as the ranking has it: search again.
    Outdated,
}

/// How many times `--show` searches again for a file whose content isn't what
/// its rows were read from, before it leaves the file out.
const OUTDATED_TRIES: u8 = 3;

impl OnDisk {
    fn key(hit: &crate::search::Hit) -> Option<(String, String)> {
        Some((hit.root.clone()?, hit.file.clone()))
    }

    /// Whether `hit` stands as the disk has it. One of no checkout does.
    fn checked(&self, hit: &crate::search::Hit) -> bool {
        Self::key(hit).is_none_or(|key| self.checked.contains(&key))
    }

    fn look_further(&mut self) {
        self.ahead = self.ahead.saturating_mul(4).max(64);
    }

    fn stands(&self, hit: &crate::search::Hit) -> bool {
        Self::key(hit).is_none_or(|key| !self.gone.contains(&key))
    }

    /// Whether `--show` may yet print from `hit`'s file.
    fn printable(&self, hit: &crate::search::Hit) -> bool {
        Self::key(hit).is_none_or(|key| !self.unprintable.contains_key(&key))
    }

    /// Revalidate the files behind `hits` against disk — each in the checkout
    /// it was read from, and once — refreshing any that changed, and noting
    /// any gone since. Returns true if any changed or went, so the caller
    /// searches again: the gates may have dropped what a hit now gone outranked.
    fn revalidate<'a>(
        &mut self,
        store: &mut Store,
        hits: impl IntoIterator<Item = &'a crate::search::Hit>,
    ) -> bool {
        let mut changed = false;
        let mut by_root: HashMap<String, Vec<String>> = HashMap::new();
        for (root, file) in hits.into_iter().filter_map(Self::key) {
            if !self.checked.insert((root.clone(), file.clone())) {
                continue;
            }
            if !self.blocked {
                by_root.entry(root).or_default().push(file);
            } else if crate::index::file_gone(std::path::Path::new(&root), &file) {
                self.gone.insert((root, file));
                changed = true;
            }
        }
        for (root, files) in by_root {
            let Some(checkout) = store.checkout(&root).ok().flatten() else {
                continue; // live rows: nothing stored to refresh
            };
            let at = std::path::Path::new(&root);
            let rels: Vec<&str> = files.iter().map(String::as_str).collect();
            let Ok(outcomes) = crate::index::refresh_files(store, checkout, at, &rels) else {
                continue;
            };
            for (file, outcome) in files.into_iter().zip(outcomes) {
                match outcome {
                    crate::index::Refresh::Updated => changed = true,
                    // the other writer may have read it in
                    crate::index::Refresh::Unwritten => {
                        self.blocked = true;
                        changed = true;
                    }
                    crate::index::Refresh::Missing => {
                        changed = true;
                        self.gone.insert((root.clone(), file));
                    }
                    crate::index::Refresh::Unchanged => {}
                }
            }
        }
        if changed {
            self.look_further();
        }
        changed
    }

    /// Fill in the bodies of `picks`, where their files are as the ranking has
    /// them.
    fn read_bodies(
        &mut self,
        store: &mut Store,
        hits: &mut [crate::search::Hit],
        picks: &[usize],
    ) -> Bodies {
        let picked = (hits.iter_mut().enumerate())
            .filter(|(i, _)| picks.binary_search(i).is_ok())
            .map(|(_, h)| h);
        let mut then = Bodies::Read;
        let without = read_definitions(picked, true);
        self.distrust(store, without.iter().cloned());
        for (file, why) in without {
            let why = match why {
                NoText::Unreadable => "unreadable",
                NoText::Gone => {
                    self.gone.insert(file);
                    then = Bodies::Outdated;
                    continue;
                }
                NoText::Changed => {
                    let tries = self.outdated.entry(file.clone()).or_default();
                    *tries += 1;
                    if *tries < OUTDATED_TRIES && !self.blocked {
                        self.checked.remove(&file);
                        then = Bodies::Outdated;
                        continue;
                    }
                    "changed since rq indexed it"
                }
            };
            self.unprintable.insert(file, why);
            if matches!(then, Bodies::Read) {
                then = Bodies::PickOthers;
            }
        }
        then
    }

    /// Have the files found to hold other content than the index's read again
    /// at the next look, even where an edit kept the mtime the index has.
    fn distrust(
        &mut self,
        store: &mut Store,
        without: impl IntoIterator<Item = ((String, String), NoText)>,
    ) {
        let mut by_root: HashMap<String, Vec<String>> = HashMap::new();
        for (file, why) in without {
            if why == NoText::Changed && !self.blocked {
                by_root.entry(file.0).or_default().push(file.1);
            }
        }
        for (root, files) in by_root {
            if let Some(checkout) = store.checkout(&root).ok().flatten()
                && let Err(e) = store.forget_mtimes(checkout.id, files.iter().map(String::as_str))
            {
                crate::trace!("{} mtime(s) not forgotten: {e}", files.len());
                self.blocked = true;
            }
        }
    }

    /// Drop the hits in files found gone (a branch switch), and take them
    /// off the total. Only from this answer: a failed read never forgets a
    /// file, and the warm the switch sets off reconciles the index.
    fn drop_gone(&self, found: &mut Matches) {
        if self.gone.is_empty() {
            return;
        }
        let before = found.hits.len();
        found.hits.retain(|h| self.stands(h));
        found.total = found.total.saturating_sub(before - found.hits.len());
    }
}

/// Why a hit's text couldn't be read from its file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoText {
    /// There's no file, in a checkout that's there.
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
fn read_definitions<'a>(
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
            Err(_) => {
                let why = if crate::index::file_gone(root, &file.1) {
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

/// Bring a batch's index up to its worktree: ask whether the worktree moved
/// since it was indexed, and warm a cold or edited repo to completion before
/// the next answer, so a page of misses never means only "not indexed yet".
/// `--no-wait` leaves the warm to a detached child, and its misses say
/// `warming`. Returns how long the worktree check took, which paces the next.
pub(super) fn freshen(session: &mut Session, cli: &Cli) -> Duration {
    let started = std::time::Instant::now();
    super::query::cap_waits(&session.store, cli.wait, cli.no_wait);
    let Some(here) = session.here.as_mut().filter(|h| h.warms()) else {
        return started.elapsed();
    };
    // a detached warm may have finished the repo since the last line
    here.refresh(&session.store);
    let mut moved = false;
    if here.coverage == Some(Coverage::Complete) {
        let store = &session.store;
        let head = indexed_head(store, here.checkout);
        moved = worktree_moved(store, &here.root, head.as_deref());
        session.moved = Some(moved);
        if moved && cli.no_wait {
            spawn_detached_warm(&here.root);
        }
    }
    // the check's own cost paces the next one; a warm's would hide edits for as long
    let checked = started.elapsed();
    if !cli.no_wait && (here.coverage != Some(Coverage::Complete) || moved) {
        let budget = cli.wait.unwrap_or_else(wait_budget);
        crate::trace!("batch: warming the index before the next answer");
        let active = &session.active_paths;
        let _ = crate::index::index_budgeted(&mut session.store, &here.root, active, budget, None);
        here.refresh(&session.store);
        // the index has just caught up with the worktree
        session.moved = Some(false);
    }
    checked
}

/// The HEAD `checkout`'s index reflects.
pub(super) fn indexed_head(store: &Store, checkout: Option<Checkout>) -> Option<String> {
    checkout.and_then(|c| store.indexed_head(c.id).ok().flatten())
}

/// What git says of the worktree since it was indexed.
enum Worktree {
    /// HEAD moved, or no HEAD was recorded to compare against: everything
    /// counts as changed.
    Moved,
    /// The files `git status` calls dirty, to check against the index.
    Dirty(Vec<String>),
    /// Git can't say (no git, or nothing it tracks): compare the tree itself.
    Untold,
}

/// Whether the worktree has moved since it was indexed — a different HEAD, or
/// uncommitted edits. Split out from the store read so this half can run on its
/// own thread: `dirty_files` forks `git status`, which on a large worktree costs
/// more than the search it was gating (measured: 12.6ms of a 16.8ms query on a
/// 6k-file repo, against 0.1ms on a 54-file one).
fn worktree_edits(cwd: &std::path::Path, indexed_head: Option<&str>) -> Worktree {
    let Some(head) = indexed_head else {
        return if crate::index::is_git_repo(cwd) {
            Worktree::Moved
        } else {
            Worktree::Untold
        };
    };
    let _span = crate::profile::span("git: worktree changed?");
    if crate::index::head_state(cwd).as_deref() != Some(head) {
        Worktree::Moved
    } else if !crate::index::git_speaks_for(cwd, head) {
        Worktree::Untold
    } else {
        Worktree::Dirty(crate::index::dirty_files(cwd))
    }
}

/// Whether the worktree holds anything the index doesn't yet reflect, given
/// what [`worktree_edits`] found.
fn changed_since_index(store: &Store, root: &std::path::Path, edits: Worktree) -> bool {
    let checkout = checkout_at(store, root);
    match edits {
        Worktree::Moved => true,
        Worktree::Untold => {
            checkout.is_none_or(|c| crate::index::untracked_tree_moved(store, c.id, root))
        }
        Worktree::Dirty(dirty) => match checkout {
            Some(c) => crate::index::has_unindexed_changes(store, c.id, root, &dirty),
            None => !dirty.is_empty(),
        },
    }
}

/// Whether the worktree at `root` has moved since it was indexed at `head`,
/// recording a "nothing moved" verdict that spares warm children the same
/// question within the recheck window.
pub(super) fn worktree_moved(store: &Store, root: &std::path::Path, head: Option<&str>) -> bool {
    // The window runs from before `git status`, so an edit made during it
    // still falls inside. The stamp is read after: status may rewrite
    // `.git/index` itself, and a HEAD that moved meanwhile yields none.
    let checked_at = now_unix();
    let moved = changed_since_index(store, root, worktree_edits(root, head));
    if !moved {
        record_verified(store, root, head, checked_at);
    }
    moved
}

/// How long a warm child's "nothing moved" verdict spares later hits the spawn,
/// while git's own state still matches it. Only an unstaged edit to a tracked
/// file can hide inside this window (it touches nothing in `.git`); a miss still
/// checks inline and a top hit's file is revalidated on read, so what's left is
/// a changed file that isn't among the hits, picked up by the first hit after.
fn warm_recheck_window() -> Duration {
    env_budget("RQ_WARM_RECHECK_MS", 10_000)
}

/// Whether a warm child found this worktree unchanged recently enough, with
/// git's state untouched since, that spawning another would find nothing.
fn recently_verified(store: &Store, root: &std::path::Path, indexed_head: Option<&str>) -> bool {
    let _span = crate::profile::span("after: warm recently verified?");
    let Some(stamp) = verified_stamp(root, indexed_head) else {
        return false;
    };
    let Ok(Some((seen, at))) = store.warm_verified(&root_key(root)) else {
        return false;
    };
    let age = now_unix().saturating_sub(at);
    seen == stamp && (0..warm_recheck_window().as_secs() as i64).contains(&age)
}

/// What a "nothing moved" verdict is recorded against: the git state, or
/// outside git (where only the files could say) the root alone, so any change
/// there waits out the window.
fn verified_stamp(root: &std::path::Path, indexed_head: Option<&str>) -> Option<String> {
    match indexed_head {
        Some(head) => crate::index::git_state_stamp(root, head),
        None => (!crate::index::is_git_repo(root)).then(|| root.display().to_string()),
    }
}

/// Record that a check begun at `checked_at` found the worktree unchanged.
fn record_verified(store: &Store, root: &std::path::Path, head: Option<&str>, checked_at: i64) {
    if let Some(stamp) = verified_stamp(root, head) {
        let _ = store.set_warm_verified(&root_key(root), &stamp, checked_at);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Another rq can take a file in between this one's search and its print,
    /// after which nothing about the file says the rows in hand are old.
    #[test]
    fn a_row_prints_only_from_the_content_it_was_read_from() {
        let old = "class Widget\n  def go\n    1\n  end\nend\n";
        let (_, dir) = crate::tests::support::indexed("printed-content", "a.rb", old);
        let db = dir.join("rq.db");
        let mut ours = crate::store::Store::open(&db).unwrap();
        crate::index::index_path(&mut ours, &dir).unwrap();
        let search = |store: &crate::store::Store| {
            let ctx = crate::search::Context::default();
            let found = crate::search::search(store, "go", None, None, &ctx, 5);
            found.unwrap().hits
        };
        let mut held = search(&ours);
        std::fs::write(dir.join("a.rb"), format!("# a\n# b\n{old}")).unwrap();
        let mut theirs = crate::store::Store::open(&db).unwrap();
        crate::index::index_path(&mut theirs, &dir).unwrap();

        // checked before the file moved on: reading it says to search again
        let mut on_disk = OnDisk::default();
        on_disk.checked.extend(OnDisk::key(&held[0]));
        let read = on_disk.read_bodies(&mut ours, &mut held, &[0]);
        assert!(matches!(read, Bodies::Outdated));
        assert!(!on_disk.checked(&held[0]));
        assert_eq!(
            (held[0].line, &held[0].body, &held[0].signature),
            (2, &None, &None)
        );
        let mut fresh = search(&ours);
        read_definitions(&mut fresh, true);
        assert_eq!(fresh[0].body.as_deref(), Some("  def go\n    1\n  end"));
    }
}
