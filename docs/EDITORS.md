# Editor integration

Every rq result is a `path:line`, so any editor can jump to it. That's the whole
contract: no daemon, no socket, just a CLI call. Everything below is a thin
wrapper around it. A wrapper of your own can name itself with `RQ_CALLER=<name>`,
so `rq --usage` counts its calls apart.

## Open from the command line

`rq -o/--open <query>` opens the best match in your editor. On a terminal with
several matches it asks you to choose; otherwise it takes the top hit. The
launcher is, in order:

1. `RQ_OPEN`, a command template: `{file}` is the absolute path, `{line}` the
   line, `{}` both as `path:line`. A template with none of them gets `path:line`
   appended as its last argument.
2. `$VISUAL`, then `$EDITOR`. Either may carry arguments (`EDITOR='code --wait'`),
   and an empty one counts as unset.
3. Nothing set: rq prints `path:line`.

From `$VISUAL` or `$EDITOR`, rq opens at the line in the vim family, nano, emacs,
kak and micro (`+LINE FILE`), and in `code`, `codium` and `cursor`
(`--goto FILE:LINE`). Any other editor gets just the file; use `RQ_OPEN` to give it
the line.

```sh
export EDITOR='code --wait'                # VS Code, at the line
export RQ_OPEN='code --goto'               # VS Code for rq alone, whatever $EDITOR is
RQ_OPEN='vim +{line} {file}' rq -o Widget  # runs `vim +12 /abs/path/widget.rb`
RQ_OPEN=subl rq -o Widget                  # runs `subl /abs/path/widget.rb:12`
```

Simplest integration: bind a key to `rq -o`. The wrappers below are for an
interactive fzf picker or a custom flow.

An editor that knows the cursor should pass it as `--anchor FILE:LINE[:COL]`:
rq then ranks the definitions enclosing that line, then the same file and
nearby directories, first. It reorders and never filters.

## Shell picker (fzf)

[`script/rq-open`](../script/rq-open) does search → pick → open:

```sh
rq-open WidgetProcessor
```

It picks with `fzf` when available (a lone match is selected for you), else takes
the top result. It opens the pick with `$VISUAL`, else `$EDITOR`: at the line in
the vi/vim family, VS Code and Cursor, and just the file in any other editor. With
neither set, it prints the location.

Put it on your `PATH`, or bind a shell function or key to it. It's a short script
around `rq`: copy and adapt it freely.

## VS Code

### Extension

[`editors/vscode/`](../editors/vscode) is a small extension that makes
Cmd/Ctrl-click, F12 and Peek Definition go through rq. It is not on the
Marketplace; build and install the `.vsix` locally:

```sh
cd editors/vscode
npm install
npm run package                               # → rq-<version>.vsix
code --install-extension rq-*.vsix
```

It needs `rq` on VS Code's `PATH`, or `rq.path` set. If rq can't be run, it says
so once, with a button to the setting.

**How a click becomes a query.** The word under the cursor, plus the receiver
written right before it — no parsing, just the characters on the line:

| Cursor on               | Queries, in order                     |
| ----------------------- | ------------------------------------- |
| `widget.save`           | `save`                                |
| `Account::Ledger`       | `Account::Ledger`, then `Ledger`      |
| `Widget.find`           | `Widget.find`, then `find`            |
| `Widget.new`            | `Widget.new`, then `Widget`           |
| `self.save`, `@w.save`  | `save`                                |
| `w.empty?`, `w.save!`   | `empty?`, `save!` (Ruby)              |

A lowercase receiver is a variable whose class the extension can't know, so it
is dropped; a constant or a `::` path scopes the query, and the bare name is the
fallback for an inherited or mixed-in method. `--lang` is set from the file's
language (TypeScript and JavaScript together), and `--anchor` from the click, so
a bare `save` inside `Widget` prefers `Widget#save`.

Only exact, case-sensitive names are kept: rq's fuzzy neighbours are right for a
search box, wrong for a jump. When one match remains or rq's top confidence is
≥ 0.8, the click jumps straight there; otherwise up to five candidates show as a
peek list.

rq runs in the file's repo root (the nearest `.git` ancestor, as rq itself
resolves it), or in the workspace folder outside git. It runs as
`RQ_CALLER=vscode`, with `--wait 2s` and a 5 s kill. A cold repo answers with what's
indexed and keeps warming in the background; a `warming` miss shows a status-bar
note rather than an error. A request VS Code cancels kills its rq process.

**Settings.**

| Setting        | Default         | Meaning                                                  |
| -------------- | --------------- | -------------------------------------------------------- |
| `rq.path`      | `"rq"`          | The rq binary.                                           |
| `rq.languages` | every rq language | Languages rq answers Go to Definition and Cmd-T for. An empty list turns both off; the command palette search still works. |
| `rq.mode`      | `"fallback"`    | `fallback`: answer only where no other provider does. `always`: answer alongside them. |
| `rq.workspaceSymbols` | `"dedupe"` | Cmd/Ctrl-T: `dedupe` adds only symbols no language server returned; `off` leaves it to them; `always` adds all. |

**Living with language servers.** VS Code merges every definition provider's
answers, and rq's ranges (the whole definition) never match a language server's
(the name). Where both answer, every definition would appear twice, and a click
would open a peek list instead of jumping.

So by default rq asks the other providers first and answers only when they find
nothing. A precise server (rust-analyzer, gopls, Pylance, TypeScript, Ruby LSP,
trekr) keeps its answer, and rq fills the gaps: Ruby metaprogramming (`delegate`,
`has_many`, `scope`), a file the server hasn't loaded, untyped code. The cost is waiting on the server first. Set
`rq.mode` to `always` to have rq answer every time. Cmd-T works the same way:
`rq.workspaceSymbols: dedupe` adds only the symbols no server returned.

For Ruby, [trekr](https://github.com/dpep/trekr) is the precise server: it
resolves the receiver (`w = Widget.new; w.save` → `Widget#save`) where rq can
only rank candidates by name. Run both with the defaults: trekr answers, and rq
answers only where trekr returns nothing.

**Also included.** Go to Symbol in Workspace (Cmd/Ctrl-T) from rq's ranked
index, for the same languages, and **rq: Search Definitions** in the command
palette — any rq query, every language, picked from a list.

**Developing it.** `npm test` runs the unit tests (the query builder, result
picking, the runner against a stub binary); `npm run test:e2e` launches a
downloaded VS Code on a Ruby fixture and asserts Go to Definition end to end
through the real `rq`.

### Task (no extension)

A `tasks.json` entry that prompts for a query and runs the wrapper:

```jsonc
{
  "version": "2.0.0",
  "tasks": [{
    "label": "rq: open",
    "type": "shell",
    "command": "rq-open ${input:rqQuery}",
    "problemMatcher": []
  }],
  "inputs": [{ "id": "rqQuery", "type": "promptString", "description": "rq query" }]
}
```

## Neovim

```lua
vim.keymap.set("n", "<leader>rq", function()
  local query = vim.fn.input("rq> ")
  if query == "" then return end
  local line = vim.fn.systemlist({ "rq", query })[1]   -- top hit
  if not line or line == "" then return end
  local loc = vim.split(line, "%s+")[1]                -- file:line
  local file, lnum = loc:match("([^:]+):(%d+)")
  vim.cmd(("edit +%s %s"):format(lnum, file))
end)
```
