# Working with `oga`

The macOS app starts Oga's local service. Use the command line to inspect work,
follow it, or operate without the app open.

## Commands

Every MCP tool is also an `oga` command, run through the broker's
`POST /tools/{name}` route so both call the same handler. Commands print
readable lines; `--json` prints exactly what the MCP tool answers, and
`--fields` picks its record groups. The table in
`rust/apps/oga-cli/src/tools.rs` defines each tool command's flags and help,
and its tests fail when a tool or tool option has no command or flag.

| Command | What it does |
| --- | --- |
| `oga delegate "<task>"` | Start a task and print its ID. `-` reads the task from stdin. `--read`/`--write` set its scope; `--worktree`, `--from`, `--branch`, `--link`, `--join` set its checkout; `--depends-on`, `--start-at` make it wait. |
| `oga tasks [--query <text>]` | List today's tasks, or search all of them. `--state`, `--since`, `--until`, `--worker`, `--parent`, `--archived`, `--with-archived`, `--limit` (default 20, at most 100) narrow the list. |
| `oga inspect <task-id>` | Print where a task stands, its scope, output, and next moves. `--json --fields all` prints the whole record, `attempts` and `shippedPrompt` included. |
| `oga watch <task-id>...` | Stream task events. Exits when every task ends, or at once when one needs input (exit 3) or fails (exit 4). |
| `oga reply <task-id> -m "<answer>"` | Answer a task parked in `needs_input`. |
| `oga steer <task-id> -m "<text>"` | Redirect a running task, or queue the instruction for its next run. |
| `oga resume <task-id>` | Continue a task, optionally with `-m`, `--start-at`, `--model`, `--effort`, `--timeout`, or new scope. `--queue` holds `-m` until the run ends; `--clear-queue` drops what waits. |
| `oga handoff <task-id>` | Move a task to another worker or model with `--worker`, `--model`, `--effort`. |
| `oga edit <task-id>` | Change a task that hasn't started: what it waits on, its worker or model, or add an instruction with `-m`. `--requeue` puts one cancelled before it started back in line. `--rearm` runs one that ended again, in its own session, once what it waits on completes again; `--no-rearm` undoes that. |
| `oga cancel <task-id>...` | Stop tasks. `--reason` says why. |
| `oga complete <task-id> -m "<reason>"` | Record a task as completed. `--by` names who checked; it defaults to `$USER`. |
| `oga archive` / `oga restore` | Hide or restore task records. Add `--delete-branch` to archive a worktree task and safely remove its local branch. |
| `oga query "question"` | Find the place in the code that answers a question. Add `--code` for the source, `--limit` for how many, `--in` to search only part of the project, `--cwd` for another project. |
| `oga relearn` | Pick up what changed on disk, or save a hint. Add `--force` to read the project again from scratch. |
| `oga memory <action>` | List, get, set, or remove memories. `--global` for every project. |
| `oga models` | List each worker's enabled models and account usage. |
| `oga love` | Read or set defaults for unnamed work. |
| `oga config [cwd]` | Print resolved profiles, models, routes, and brief rules. |
| `oga worktree remove [<task-id>]` | Remove a task's checkout, or with `--project` every settled checkout of a project. |
| `oga cleanup` | Preview removable activity and worktrees. |
| `oga serve` | Run Oga's local service. |
| `oga health` | Ask the running broker for its version and build. |
| `oga tail` | Stream events from every task. |
| `oga inflight` | List work a restart would interrupt. |
| `oga version` | Print this command's build information. |

Add `--help` or `-h` to any command to print its usage.

## Finding code

`oga query` takes a question in plain words and answers with the file, line,
and name that hold the answer. Seven come back unless `--limit` says otherwise:

```sh
oga query "where does the sandbox binary path come from"
oga query --limit 1 "how a saved route survives a rename"
```

Add `--code` when you want the source with the answer, so a lookup you would
have followed with a file read is one call instead:

```sh
oga query --code "how a saved route survives a rename"
```

Each body is an excerpt rather than the file. Past 120 lines it ends with a
count of what was left out, and a hit with no name shows the top of its file, so
open the file when what you need is not in what came back.

A question that is already a place goes straight there. Paste a path, or a path
and a name, and the answer is that file or that symbol rather than a guess made
from the words in it:

```sh
oga query "rust/crates/oga-context/src/query.rs#is_confident"
oga query "screens/sidebar/Sidebar.tsx"
oga query "rust/Cargo.toml#workspace.package.version"
```

Add `--in` to answer only from a folder or file, repeated for more than one:

```sh
oga query --in rust/crates/oga-context "ranking"
```

The name can be the plain one or the one that reads with what encloses it —
`TermWeights::of` and `workspace.package.version` both land. A line number in
the middle, as answers carry it, is where to look and never changes the answer.

It knows functions, methods, types, classes, protocols, enum cases, constants,
fields, modules, macros, and documentation headings across Rust, TypeScript,
TSX, JavaScript, Swift, Python, Go, PHP, Ruby, Java, C#, C, C++, Markdown,
JSON, TOML, YAML, and CSS. Short names count: `db` and `Io` are searchable.

When one place is clearly the answer, you get one line. When several could be,
you get up to `--limit` of them, each with the words it matched and a few words
of what it is — its doc comment's first sentence, or its signature when it has
none. When nothing fits, it says so instead of guessing.

Teaching it is for the answer that came back wrong or empty. A question already
answered correctly needs nothing.

`oga relearn` picks up whatever changed on disk. Add `--force` to read the
whole project again. You can also teach it where something lives, so the words
you use for it land there next time:

```sh
oga relearn "front door|entry point" rust/apps/oga-cli/src/main.rs#run
```

Word order does not matter — "entry point" and "point entry" reach the same
place. A phrase you taught outright wins over one that merely shares a word
with your question, and neither comes ahead of a name you spelled out.

One place keeps the last eight words and six phrases you taught it; teach more
and the oldest go, so what you taught most recently always answers. Teach a few
words you would actually use rather than everything you can think of.

## Task actions

Ask a connected coding agent to delegate new bounded work, or start it here:

```sh
oga delegate "Port the CSV importer to the new parser and keep its tests green."
oga delegate - < brief.md
```

`--worker` and `--model` choose who runs it; `--kind` names what the work is,
so a loved model for that kind isn't missed; `--effort` sets how hard it
thinks; `--worktree` gives it its own checkout and branch; `--cwd` runs it
somewhere other than the current directory; `--json` prints the task record
instead of a line. Scope comes from the project's saved grant for that
account. With no grant the task falls back to the whole directory, and the
output says so.

Either way you get a task ID. Follow it with:

```sh
oga watch <task-id> --timeout 30m &
```

`watch` writes JSON lines. It reports lifecycle events by default; `--all`
also includes tool, command, file, and error events. It exits with `0` when
there is news, `1` on timeout, and `2` for invalid input.

Use `oga inspect <task-id>` before acting on a settled task. A task delegated
with `--depends-on` lists those task ids under Waits on, before and after it
runs, and says what happens if one of them does not complete. Work that a task
hands onward names that task as its Parent. With `--json --fields all`, each
entry in `attempts` keeps the `shippedPrompt` its run was sent. Resume failed,
cancelled, or blocked work with `oga resume`; use `-m` when the next run needs
an instruction. Move a task to a different account or model with
`oga handoff <task-id> --worker <name>`; it keeps its id, request, and place in
line, and one still waiting on other work or on a start time keeps waiting.
Change a task that hasn't started with `oga edit`: `--add-dep` makes it wait
for new work first, `--remove-dep` stops it waiting, and `-m` adds an
instruction to the request its worker will start from. Nothing waiting on the
edited task starts or stops because of it. Cancelling a task before it started
never starts the work waiting on it, even work set to run after failures; that
work waits blocked until the task is back in line with `oga edit --requeue`.
`oga edit --rearm` puts a task that ended and has prerequisites back to
waiting; only a prerequisite completion after the rearm releases it, and it then
resumes its own session. Rearming never spreads to the tasks after it.
Archive hides a record without deleting it. `cleanup` is the
only command that permanently removes task activity.

Worktree setup and removal run in the background. `preparing_checkout` means
Oga is copying the checkout before the worker can start. `removing_checkout`
means an archived checkout is being checked and removed. Watch or inspect the
task for the final result; a branch requested with `--delete-branch` stays put
until checkout removal finishes safely.

To archive a worktree task and also ask Git to remove its local branch:

```sh
oga archive <task-id> --delete-branch
```

Oga uses Git's safe branch delete. Unmerged commits, another checkout, or a
checkout kept for uncommitted work keep the branch, and the result explains why.
`oga restore` does not accept `--delete-branch`.

Before starting work, search for a task on the same feature, file, or command:

```sh
oga tasks --query "feature, file, or command"
```

Resume a matching task instead of creating a duplicate. Search results rank
title matches first, then summary and prompt matches.
