# Using rq

How each part of `rq` behaves. `rq --help` lists every flag;
[OUTPUT.md](OUTPUT.md) is the reference for JSON, exit codes and batch mode, and
[EDITORS.md](EDITORS.md) covers opening results.

- [Commands at a glance](#commands-at-a-glance)
- [Writing a query](#writing-a-query)
- [Reading the source](#reading-the-source)
- [Outlining a file](#outlining-a-file)
- [Opening on the web](#opening-on-the-web)
- [Ranking](#ranking)
- [The index](#the-index)
- [Usage counts](#usage-counts)
- [Shell completions](#shell-completions)
- [Environment variables](#environment-variables)

## Commands at a glance

```sh
rq <query>                  # search definitions; ranked
rq <query> -e/--explain     # show the score behind each result
rq <query> -j/--json        # JSON array (-J/--ndjson for one object per line)
rq <query> [DIR...]         # restrict to directories (rg-style; or -p/--path)
rq <query> -k/--kind KIND   # restrict to kind
rq KIND <query>             # a leading kind keyword is shorthand for -k (rq class Widget)
rq Scope::name              # only the name defined inside Scope (or Scope#method)
rq <query> -x/--lang LANG   # restrict to language
rq <query> -l/--limit N     # cap the number of results (default 10; 0 = every match); with --show, print N
rq <query> -a/--all-repos   # search every indexed checkout (default: just the one you're in)
rq <query> --anchor F:LINE  # rank as if asked from that line (F:LINE[:COL])
rq <query> --show           # print the definition's source
rq --show a,b [DIR...]      # each name's source, in turn
rq <query> -o/--open        # open the best match in your editor
rq <query> -w/--web         # open the best match on GitHub, pinned to a pushed sha
rq < names.txt              # one query per line; NDJSON answers (batch mode)
rq --symbols FILE           # outline a file's definitions, in line order
rq --index [PATH]           # index a repository (incremental; safe to re-run)
rq --index --path DIR       # seed the index with a subtree first (big monorepos)
rq --drop [PATH|IDENTITY]   # remove a checkout's index, or a repo's (opposite of --index)
rq --status                 # indexing coverage per indexed checkout
rq --storage                # the index file's size, and its background cleanup
rq --usage                  # calls per day, by caller, command and flags
rq <query> -v               # trace rq's decisions (root, coverage, warming) to stderr
rq <query> --profile        # time each phase to stderr (JSON with --json)
```

## Writing a query

**Wildcards.** `*` is any run and `?` one character; quote them so the shell
leaves them alone. A pattern matches anywhere in the name.

**Scopes.** A scoped query (`Foo::Bar`, `Foo#bar`, `Foo.bar`) keeps only the
definitions inside that scope.

- `.` and `#` both mean "inside", not class vs instance: `Topic.recover!` can
  answer an instance method. `singleton` in the JSON tells them apart.
- `Foo.new` answers the class's own constructor (`initialize`, `__init__`,
  `constructor`); when the class inherits one, the class itself answers. Another class's constructor (a nested
  `Dev::Foo#initialize`) answers only when no class outside tests is named `Foo`
  in full.
- A package or module scope is read off the file's path, so `hugolib.HugoSites`,
  `models.QuerySet` and `mpsc::Sender` work too.

**Kinds.** `class`, `module`, `method`, `function`, `struct`, `enum`, `trait`,
`constant`, `type`, `macro`, `variant` or `field`, as `-k` or as a leading word.
`method`, `function`, `fn`, `func` and `def` all mean a method or a function.

**Languages.** `-x` takes `ruby`, `rust`, `go`, `python`, `typescript` or
`javascript`. It matches by prefix, so `r` is ruby and rust; `rb`, `rs`, `ts` and
`js` work too.

**Directories.** A trailing path, or `-p/--path`, restricts the search. A path in
another checkout searches that checkout. One that doesn't exist exits 66.

**Repos.** A search answers from the checkout you're in, so each worktree answers
from its own branch. `-a/--all-repos` searches every indexed checkout.

## Reading the source

`--show` locates and reads in one call, printing the whole definition:

- **One clear match** prints alone: confidence of at least 0.85, or a Ruby
  definition you named in full (`Account`, `Account#open?`) where the others are
  nested (`Admin::Account`).
- **Several exact matches about as good** all print, best first, when together they
  run to 100 lines or fewer and there are no more than 10.
- **Otherwise** you get the ranked list.

`-l N` asks for a number instead: the first N exact matches print in rank order,
however long and however close, and `-l 0` prints every one. Two methods named
alike, or the runners-up to a clear winner, are one flag away.

Separate names with commas to read several. Each is answered in the order asked:
its source, its ranked list, or a miss that names it.

```sh
rq ActiveSupport::HashWithIndifferentAccess --show   # clear: prints the class
rq stringify_keys --show                             # a few: prints each
rq perform --show                                    # a hundred-odd candidates: prints the list
rq --show save,destroy app/models/widget.rb          # both bodies, one call
rq --show method perform -l 2                        # the top two, whatever their length
```

A definition declared in several places (a nested class like `Admin::Account`
reopened in other files, a property's getter and setter, a type's `impl From`
blocks) is one match: its best declaration prints, and stderr counts the rest. A
top-level class reopened in several files is a match in each.

What prints is always the content rq ranked. rq skips a match in a file it can't
read, or in one that changed and can't be indexed again; stderr names the file and
says why. stderr also counts the other exact matches, with why each was left out.

[OUTPUT.md](OUTPUT.md#--show) has the JSON shape.

## Outlining a file

`rq --symbols <file>` lists every definition in a file, in line order — a
structural outline, not a ranked search. It honors `-k/--kind` and `-x/--lang`.

```sh
rq --symbols src/search/score.rs
rq --symbols src/store/mod.rs -k struct,enum --json
```

A file with no definitions — none at all, none of the kinds asked for, or in a
language rq doesn't parse — is a miss, exit 1, so `rq --symbols f && …` reads as
"it defines something". A [minified file](#minified-files) is a miss too, and
stderr names it. A file that doesn't exist exits 66; a directory is a usage error
(64).

## Opening on the web

`rq -w <query>` opens the best match on the repo's git host
(`https://<remote>/blob/<sha>/<file>#L<line>`). On a terminal with several matches
it asks you to choose, as `-o` does.

The link is pinned to a commit so it survives the branch moving: HEAD, or if HEAD
isn't pushed yet, the newest pushed commit in its history. A result from another
repo (`-a`) links to that host's default branch, since rq doesn't know what's
checked out there. The launcher is `$BROWSER`, then `open`/`xdg-open`, else rq
prints the URL.

`rq -o` opens the match in your editor: see
[EDITORS.md](EDITORS.md#open-from-the-command-line).

## Ranking

A query is matched and scored by an additive sum of named signals, and
`--explain` shows the sum for each result:

```sh
$ rq Widget --explain -l 2
lib/widget.rb:1  class Widget
    class Widget
    confidence 0.93 · score 1525 = exact 1000 + case 150 + path 29 + extent 11 + kind 15 + current_repo 200 + recency 120
lib/toolbar.rb:4  method widget · Toolbar
    def widget; end
    confidence 0.00 · score 1305 = exact 1000 + private -15 + current_repo 200 + recency 120
```

- **match quality** — exact > prefix > camel/underscore abbreviation > subsequence
- **visibility** — public API edges out private/protected helpers (Rust `pub`,
  Ruby `private` sections, Python `_underscore`, Go capitalization, TypeScript
  member modifiers and ESM `export`), and a function nested in another ranks
  below every same-named definition that isn't (`local`)
- **path** — the query also matches the file's name
- **recency** — symbols in recently edited or committed files
- **branch** — on a feature branch, files you're changing vs the trunk (and
  their directory neighbors), where you're most likely working
- **anchor** — with `--anchor`, definitions near the line you're asking from

[ARCHITECTURE.md](ARCHITECTURE.md#scoring--simple-additive-explainable) describes
every signal.

### Ranking from where you are

`--anchor FILE:LINE[:COL]` tells rq where the question comes from — an editor's
cursor, or the file an agent is reading. These rise, under the names `--explain`
gives them:

- **`enclosing`** — definitions in the classes and modules enclosing that line,
  first.
- **`proximity`** — then those in the same file and nearby directories.
- **`reachable`** — in a mixed-language repo, definitions the file's language can
  refer to (TS and JS reach each other) rank above the rest.
- **`imported`** — when the file imports the name
  (`import { Widget } from './widget'`, or from one of the checkout's own workspace
  packages), the definition that import resolves to ranks first, through re-exports
  and barrels. TypeScript and JavaScript only for now.

From inside a test or example app (`examples/blog/`), that app's own definitions
aren't held back as test or example code. A private one is spared only where its
language lets the anchor call it: its own file in TS/JS, its directory elsewhere.

```sh
$ rq 'valid?' -l 2
activemodel/lib/active_model/validations.rb:409  method valid? · ActiveModel::Validations
    def valid?(context = nil)
activerecord/lib/active_record/validations.rb:69  method valid? · ActiveRecord::Validations
    def valid?(context = nil)

$ rq 'valid?' --anchor activerecord/lib/active_record/validations.rb:48 -l 1
activerecord/lib/active_record/validations.rb:69  method valid? · ActiveRecord::Validations
    def valid?(context = nil)
```

It reorders and never filters, so it's safe whenever you know the file. `FILE` is
relative to the current directory; `COL` is accepted and ignored. rq records no
inheritance, so an inherited method gets no credit from the enclosing class.

## The index

### Staying current

You rarely run `rq --index` by hand:

- **The first query** in a git repo starts the index, with the files you're changing
  on this branch first. Once your answer prints, a detached, low-priority process
  finishes the rest in the background.
- **Later searches** keep it current. They re-read edited files, and pick up tracked
  files added and removed.
- **A brand-new file** is found once it's `git add`ed, because rq indexes what git
  tracks. `rq --index` finds it sooner: it walks the disk.
- **An rq upgrade** that changes what rq extracts re-reads the affected files on the
  next search. Until then `--status` shows the checkout as `warming`.

Indexing parses on one thread per core. `RQ_JOBS=N` sets the count, capped at 4 per
core. A value that isn't a count warns and keeps the default.

### Waiting on the index

In a **cold** repo, one with no finished index, the first query indexes until it can
answer rather than report a false miss. You pay that once.

| | How long a search waits |
| --- | --- |
| On a terminal | Until it's answered. A progress line appears after half a second, and Ctrl-C stops the wait, printing any matches so far. |
| Elsewhere | Up to a minute, or `RQ_WAIT_BUDGET_MS`. |
| With `--wait <dur>` | Up to that long, on a terminal too: `50ms`, `2s`, `1m`, or bare seconds. It overrides `RQ_WAIT_BUDGET_MS`. |
| With `--no-wait` (or `--wait 0`) | Not at all. It answers from what's already indexed. |

The `--wait` cap covers indexing, and waiting for another rq that is writing to the
index.

`--no-wait` suits a moment like a branch switch on a huge repo. What it answers
depends on the index:

- **Small or fully indexed repo:** the same as without the flag.
- **Partial index:** a miss reports `warming` (exit 2), so you can retry. So does a
  match that the rest of the index could still beat, with what it found as
  [`provisional`](OUTPUT.md#misses). A detached background process keeps indexing.
- **No index yet:** a quick [live scan](#outside-a-git-repo) answers, and misses only
  what that scan can't reach.

### Outside a git repo

A stray query doesn't index a directory outside git. rq scans the files on disk
instead (a **live scan**), so it still answers with nothing indexed.

- From an untracked directory, rq searches every indexed repo as well. The
  directory's own definitions rank first.
- If a scan runs out of time before it finds a match, it can't call the name absent.
  It answers `warming` (exit 2), with a `hint` to `rq --index` the directory.
- `rq --index <dir>` tracks the directory like any repo, under a `local:<path>`
  identity.

JSON marks a live answer `"source": "live"`; text output doesn't mark it. `-v` notes
the files scanned and how long that took, and `--usage` counts these answers apart.

### Minified files

rq doesn't parse a minified source, since its names are one-letter locals. The index
holds the file without definitions. A source counts as minified when all of these
are true:

- It is 16 KB or more.
- Its lines average over 200 bytes.
- Its lines average over 10 names each, outside string and number literals.

A file whose long lines are strings or data (a JSON object, a byte array, an inlined
image) is parsed as usual.

### Repos, worktrees and clones

A repo is identified by its git remote (`github.com/org/repo`), or by
`local:/absolute/path` without one. Worktrees and clones of one remote share that
identity and store each file's content once, but each answers from its own files.

`rq --status` lists each checkout and how much of it is indexed. rq forgets a
checkout that was deleted from disk, so it doesn't appear.

`rq --drop` inside a checkout drops that checkout. `rq --drop IDENTITY` drops the
repo with every checkout of it.

- A dropped checkout is gone from `--status` until a query or `--index` starts
  rebuilding it. Then it reads `warming`.
- While another rq is indexing the checkout, `--drop` leaves it untouched and exits 75.

### Where it lives

The index is one SQLite file for all repos, at `$RQ_DB`. The default, also used when
`RQ_DB` is empty, is `~/.local/share/rq/rq.db`.

`RQ_DB` must be an absolute path to a file. A relative path would resolve against
each command's working directory and split the index, so rq refuses it with a usage
error (exit 64). It also refuses a directory, and a default path under an unset or
relative `HOME`.

**Size.** You never need to clean up. After indexing, rq hands free pages back to the
disk once they're worth it. `rq --storage` shows the file's size and what that cleanup
last did.

**Recovery.** A damaged index, or one whose upgrade fails, is not an error: rq moves it
aside, says where on stderr, and rebuilds it. An older rq that finds a newer rq's index
keeps a separate one beside it. `rq --status` lists both kinds of file, and either is
safe to delete.

## Usage counts

`rq --usage` counts calls per day by caller and flags, in the local index and
nowhere else. A command's row leads with its name (`symbols,ndjson`); a search's
flags also name its query's shape (`scoped`, `new`, `glob`, `kind-keyword`), and
`searches` counts calls either way.

A tool that calls rq names itself with `RQ_CALLER=<name>`. rq lowercases it and keeps
ASCII letters, digits, `-` and `.`, up to 24 (`VS Code` counts as `vscode`); a
non-ASCII name counts as `unknown`, and `0` is a name, not "off". Otherwise rq tells
an agent (`claude-code`, `cursor`, `ci`), a terminal (`human`) and anything else
(`piped`) apart.

## Shell completions

```sh
rq --completions <shell>        # bash, zsh, fish, elvish, powershell
```

Homebrew installs bash/zsh completions automatically.

## Environment variables

| Variable | Effect |
| --- | --- |
| `RQ_DB` | [Where the index lives](#where-it-lives). |
| `RQ_OPEN`, `VISUAL`, `EDITOR` | [What `-o` launches](EDITORS.md#open-from-the-command-line). |
| `BROWSER` | [What `-w` launches](#opening-on-the-web). |
| `RQ_WAIT_BUDGET_MS` | How long a search away from a terminal may [wait on the index](#waiting-on-the-index), in milliseconds (default 60000). |
| `RQ_JOBS` | [Parse threads](#staying-current). |
| `RQ_CALLER` | The name `--usage` [counts a tool's calls under](#usage-counts). |
| `RQ_LOG`, `RQ_PROFILE` | Set to anything: the same as `-v` and `--profile`. |
| `NO_COLOR`, `GREP_COLORS` | Turn match highlighting off, or set its style (`mt=` or `ms=`). |
