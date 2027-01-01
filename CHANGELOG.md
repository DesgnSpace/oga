# Changelog

## Unreleased

- A task's activity now says plainly what happened, whichever worker ran it. Commands that failed are counted, as in "Ran 3 commands, 1 failed", and waits, retries and refusals each get a line of their own.
- When a task stops, the page says why in plain words: sign in again, the connection dropped, it ran out of time, or the worker's own reason. A task that will go on by itself shows as waiting, not as failed.
- A task waiting for other tasks now names them, with a link to each.
- Notifications now also tell you when a worker asks for your permission, when a run is cut off and won't restart by itself, and when a task's checkout can't be prepared. Each one shows the question or the reason.
- While a worker runs, its clock keeps counting and tells you how long ago the last update came.
- Subagents now show how they ended and what they reported, for more workers. Their words no longer mix with the worker's own.
- Changed files now list every file in an edit that touched several, and no longer count the same edit twice. A small edit in a large file shows only the lines that changed.
- The result of a command that printed a lot is no longer lost. You see the start and end of its output, and whether it worked.
- If a worker asks 2 things in a row, an instruction in your first answer now always reaches it.
- Oga now refuses a file area outside the task's folder, such as `/opt/packages/**`, and says why. Before, it accepted the area and the worker still had to ask.
- When you send an instruction while a worker is finishing, its finished report now stays in the result instead of being replaced by its next message.
- When a worker asks to read something, reply "allow." and then "You may" with what else it may read, such as "allow. You may read the docs folder". It goes ahead and gets your words too. For a step that could change something, only a plain "allow" lets it through. Anything more refuses the step, and the worker gets your words.
- A worker that runs into its usage limit now waits for the reset at once instead of trying again first.
- A task that moved to another account or session now adds up its full cost. Totals from before this update stay as they were.
- Workers printing part of a file with `sed -n` inside the approved area no longer stop to ask you.
- If a worker returns an incomplete model list, Oga keeps the last good list and retries without you opening Settings. `oga models` tells you when the list may be incomplete.

- Press ⌘K to jump to any task. It lists recent tasks first, with those that need you on top, and typing searches titles and requests in every project, archived tasks included. Use the arrow keys and Enter to open one. The search button in the sidebar still narrows the sidebar and Home.
- Usage now shows how much of each account's limits is used, when each limit resets, and how old the reading is.
- When a worker's account runs out of usage, the task offers "Hand off to another worker…". Handoff now shows how much of each account is used and suggests a worker with room.
- More messages from Claude, Codex and OpenCode now count as out of usage, such as a 5-hour or weekly limit. The task waits for the reset instead of failing. If the account has no credit left, the task says so and offers a handoff.
- A worker that writes about limits or billing in its answer is no longer mistaken for one whose account ran out. When a run fails, the task shows the error the worker's provider gave.
- If you hand off a task just as its account runs out of usage, Oga no longer moves it a second time.
- A task waiting for usage now names the day it starts again when that isn't today. Hand it off to another worker or model and it starts right away.
- Home and the sidebar now list every task that needs you, however old it is. On Home, each one shows the question it asked or what stopped it.
- When a worker asks you to do something first, click "Done, continue" to answer. Anything you already typed stays in the reply box, and the question no longer shows several times on the page.
- Comment on lines or whole files in a task's changed files, then send all your comments to the worker in one message.
- Marking a file reviewed now opens the next one you haven't reviewed.
- Changed files now stay up to date while a task runs. Before, new edits showed only after you closed and opened the panel.
- A reply you haven't sent now stays with its own task when you switch tasks. Before, it could be sent to the wrong one.
- ⌘⇧U and View → Usage now always open Usage in the Mac app, even when another Settings tab is showing, and Check for Updates always opens About.
- Adding a worker now opens its page, and Back no longer reopens Settings after you close it.
- OpenCode 2 workers now connect directly on every OpenCode 2 release, including 2.5, instead of falling back to the command line after an OpenCode update.
- Oga behaves more like a Mac app: buttons keep the arrow pointer, focus rings use your accent colour, and the window no longer flashes white when it opens in dark mode.
- Click a background Oga window and the click works at once, and dragging the top bar moves the window on the first try.
- Your mouse's side buttons now go back and forward, and the right-click menu no longer offers Reload, Back or Forward.
- If a screen fails to load, only that screen shows the problem, with Try Again. The sidebar and the rest of the window keep working.
- Close Window is now in the File menu, and the Window menu has Bring All to Front.
- Everything your coding agent can do through Oga, you can now do with the `oga` command: answer a question with `oga reply`, correct a running task with `oga steer`, see each worker's models and usage with `oga models`, check the service with `oga health`, and remove a task's checkout with `oga worktree remove`. Commands that already existed gained the options they were missing, such as `--read` and `--write` on `oga delegate`. Run `oga <command> --help` to see them.
- `oga inspect` now prints a readable summary with what to do next. Add `--json` to any command to get the same answer your agent gets; `oga tasks --json` now lists full task ids.
- `oga delegate` run by a task that is not allowed to hand work on is now refused, the same way your agent is refused.
- In Settings → Memories, the project list and the memory list now scroll on their own, so scrolling through memories keeps the projects in view.
- Bars, sidebar rows and settings pages use roomier, Mac-like sizes, and the window buttons line up with the top bar.
- Save a memory once for every project in Settings → Memories → All projects or with `oga memory set --global`. A project memory with the same key takes priority.

- Workers reading or searching files after a plain `cd` in a command no longer stop to ask about paths that are still inside the approved area.
- While a Claude worker runs, you can now see which file it is reading or editing and what it is searching for, and open each step to see the file or the changes. Before, these steps only said "Read File" or "Edit".
- Subagents that a Claude worker starts now show as their own rows with their work under them, instead of being hidden as thinking.
- The line above a group of steps now says what is happening, like "Editing a file…", instead of "Using a tool…".
- `oga watch` no longer reports success when its time runs out while some tasks are still running or waiting. It exits with code 1, the timeout code, until every task you watch has ended.
- Workers that build new files on a branch and then switch back to `main` now save every place they worked, so later searches still find that code. SVG, HTML, shell and other text files can be saved too.
- On a narrow window or at high zoom, the changed files panel now opens over the whole task instead of squeezing the conversation into a thin column. Close it to get back to the conversation.
- Words with underscores in replies, like `snake_case_name`, now show as written instead of turning part of the word into italics.
- Icons across the app are a step larger, so they are easier to spot in the sidebar, task list, task page, menus and buttons. Task status dots are larger too.
- Text sizes now match from screen to screen. Task titles on Home match the sidebar, menus match the filter list, and replies, code and diffs are a little easier to read.
- Replies sit in a slightly wider column, and lines like "Ran 2 commands" now read at the same size as the text around them, with a little more space.
- Switches in settings now show their knob when off, and the knob no longer sticks out past the edge when on.
- Settings tab names no longer get cut off on narrow screens.
- `oga watch` now stops as soon as any task you watch asks a question, fails, or is blocked, and names that task. Before, it kept running while a task waiting on the stuck one could never end. It exits with code 3 when a task needs input and 4 when one failed or is blocked.
- A task moved to another model now names that model on its commits. A task that waits after it already ran picks up where it stopped, with your replies and instructions, instead of starting over from its first request. Starting a scheduled resume early now runs the instruction you gave it.
- When a worker's account runs out of usage partway through, the task now waits and tries again instead of failing. If the account doesn't say when usage comes back, the task shows that the time is a guess and waits longer after each try that still hits the limit.
- Moving a task to another worker now gives the new worker your request plus every reply and instruction you sent after it, in order. Before, it could miss your latest instruction.
- A task you resume with a later start no longer gets blocked when the work it waited on fails. It starts at the time you chose.
- The app looks calmer and easier to read. Task text is a little larger with more space between lines, headings in briefs and replies stand out, and the reply box no longer has a heavy black outline.
- Screens have more room to breathe. New tasks and status changes ease into place, and menus, dialogs and buttons respond with a light touch of motion.
- Home now lists your recent tasks. What needs you comes first, then what is running, then finished work by day. Each task shows its project, its worker and when it last changed, and two projects with the same folder name show the folder above them. Click a task to open it, or use its menu to stop, resume or archive it. The sidebar's search and filters narrow this list too.
- A task you move to another worker while it waits no longer shows the first worker's failure, and the task page says it is waiting instead of working.
- A task that was rearmed can now have its wait changed with `oga edit`, so one finished task that will never run again no longer holds it back for good.
- A worker that starts its last message with `needs_input:` and then writes a report now stops and asks you, so the tasks waiting on it stay waiting.
- `oga watch` no longer says the connection was lost when its time simply ran out, and it reports a task that finished while it was not looking.
- `oga inspect` now lists the tasks a task waits for, and while it waits, what happens if one of them fails.
- `--help` and `-h` now print how to use every `oga` command, instead of an unknown option error.
- `oga tasks --json` now gives each task's full folder, instead of only its last part.
- A worker that asks you a question with choices, then writes its report, now waits for your answer instead of showing as finished.
- Work that a task hands on to other workers now names that task as its parent, so you can see where each piece came from.
- A task's earlier runs now keep the prompt each one was sent, so a reply or resume no longer hides the first brief.

## 0.2.5 - 2026-11-16

- Replying `allow`, or widening the task's scope in your reply, now lets a worker that stopped on a file outside its scope carry on. It no longer asks about the same file again, and the task keeps the new scope.
- Tasks on OpenCode 2.2 no longer show a note that Oga only works with OpenCode 2.0.

## 0.2.4 - 2026-11-01

- The task header now shows which project the task runs in, next to the worker and model.
- Settings now has a switch for crediting workers on their commits. Find it under Brief rules, in Credit on commits. It applies to every project, and a project can still turn it off in its own config file. The old setting in your own config file no longer applies.
- In the changed files panel, Refresh is now a one-click button in the header instead of hiding in More options, and changed files reload on their own once a run settles.
- The task view is easier to read. Your messages sit on the right, and the tools a worker uses fold into one short line, such as "Edited 4 files, ran 11 commands". The changed files panel has fewer buttons, with one unified or split choice for all files. The task list shows the latest 20 finished tasks, with "Show more" for the rest.
- A command a Claude worker runs now shows the command itself in the task view, instead of "Terminal".
- A finished task that waits on other work can now be set to run again after it: `oga edit <task-id> --rearm` holds it until what it waits on completes again, then it picks up its own session. Rearm each task in a chain and they run again in order. `--no-rearm` undoes it.
- Cursor tasks now read clearly: new files show only their content, edits say how many lines changed, searches say how many files or matches they found, reads name the lines they covered, and a failed command shows its error.
- Cursor now runs through Cursor's own command line tool, `agent`. If Cursor isn't signed in, Settings says so and tells you to run `agent login` instead of listing a model your account may not have. If `agent` on your machine belongs to another tool, Oga says so and tells you how to put Cursor's back.
- Command Code tasks now read clearly: the worker's todo list shows as one list that updates as it goes, a command that failed says so with the failing line, and skill loads, file reads, searches and edits name what they touched. Command Code models also offer low, medium and high effort.
- A task moved to a different kind of worker now shows its earlier activity the way that worker recorded it, so subagents and their work from before the move appear in the right place.
- You can now send work to Command Code. Sign in to Command Code once from your terminal, then pick it in Settings and choose from the models your account can reach.
- Lookups now find CSS: custom properties like design tokens, class rules, and animations. When a worker tries to teach a lookup about a file, the reason it's refused now says whether the file is outside the task's scope or a type lookups don't read.
- While a task is running, each message offers Send now and Queue: Send now reaches the run straight away, Queue waits until the run finishes, and if the run can't take a send-now message the app says it was queued instead.
- Messages you queue for a running task now stack just above the box, in the order they will go, so you can see what is waiting and remove one before it is sent.
- Subagents the run starts now appear just above the reply box while they run — select one to jump to its work in the transcript.
- When a run keeps a list of steps, its latest one now sits just above the reply box: the step in hand with how far along it is, and opening it shows every step with whether it is done, being done, or still to do.
- A task with instructions still queued behind it is no longer shown as done, so tasks waiting on it hold until that queue has run.
- Search now learns the files a task worked in even when it touched more than twelve, and one file it can't place no longer stops it learning the rest. Before, either case taught search nothing.
- "Move to another worker" in a task's menu is now called Handoff, and its window lets you pick the effort too. You can also hand a task to the same model at a different effort.
- Code search no longer fails after code you taught it moves to a place you have also taught it. The two are kept as one, and it answers to the words from both.

- Your brief rules and the models you switch on are now one setting for the whole machine, so those pages no longer ask you to pick a project first. If you had set them for a single project, that choice now applies everywhere.
- A task whose worker stops without ever replying is no longer marked completed. Oga first asks the worker once to finish and report; if it still says nothing, the task shows as unfinished with a reason, so you can resume it, and tasks waiting on it hold.
- Search and filter now sit in the task list's top row. Usage moved into Settings, and Refresh tasks is in the filter menu.
- Each group in the task list shows how many tasks it really holds, not just the ones loaded so far, and Load more no longer covers a collapsed group.
- Choosing a worker has its own Settings page, where you can also tell it how to pick — which workers to prefer or avoid, and when.
- Finished tasks no longer leave old copies of your project taking up space. Once a task's work is done and the age you set has passed, Oga removes its copy; a copy with uncommitted changes or still in use by a running task stays, and the task tells you why.
- Full-screen changed files now opens with every file closed, so long diffs no longer slow it down. Open a file to read its diff.
- You can now mark a file reviewed as you read it. The file closes and dims, the header counts how far you are, and a file the worker edits again loses its mark so you never trust a stale tick. Your marks stay put per task, and full screen can open or close every file at once.
- Review changed files without the mouse: J and K move to the next or previous file, O or Enter opens and closes the one you are on, R marks it reviewed, and N jumps to the next file you have not reviewed. A ? in the panel's header lists them.
- Each file in the changed files panel now has its own two actions: a copy button that takes its path, and one that opens it in your editor, right in the task's own copy of the project. A diff too big to show tells you to open it there instead.
- Changed files can now be read by folder, as they always were, or by size so the biggest edits come first. Lockfiles, snapshots and build output collect into a Generated group at the bottom, closed until you open it and left out of the review count. Whichever order you pick sticks.

## 0.2.3 - 2026-09-29

- Work that waits on other work now starts from what that work left behind. Its branch is made when it starts, so a chain of branches builds on each one before it, however long.
- A task no longer shows as done when its worker stopped while work it started, like a test run, was still going. Oga asks the worker to wait for it, and if it still stops early, the task shows as unfinished so you can resume it. A Claude task that hits its usage limit now waits for the limit to reset instead of showing as done.

- Buttons and pickers now line up in tighter rows across tasks, changed files, and settings.
- A task's header now names the project it runs in, and shows lines added and removed right beside the changed files button.
- Copy any message or code block with one click, and selected text copies itself.
- A task's menu now sits right beside its title, with the task's details, the thinking toggle, and actions like archive all in one place.
- Files and images attached when a task is handed off now show beside its request. Images open larger when you click them, and other files open in their usual app.
- Oga is ready as soon as it opens or restarts, instead of keeping the app and your agents waiting several seconds while your terminal setup loads.
- Tasks waiting on the same task now all start together when it finishes. One that can't start no longer leaves the others stuck waiting, and replies you queued on a finished task are sent.
- A long-running task stays smooth to watch and scroll, and a new task shows up in the task list as soon as it starts.
- Cancelling a task keeps what its worker did and what it cost up to that point.
- Your agents get answers about models, tasks, and task progress without long pauses, and use less of their context reading them.
- Looking up where code lives is faster and answers only from the project you're in.
- An OpenCode 1 worker that is slow to report its version once no longer has every later task refused.
- A task's status dot looks the same everywhere it shows — the task list, its header, and its reply box — and a task blocked on another task now shows as blocked instead of merely waiting.
- A task's subagents carry the same status dot, so you can tell at a glance which are running, done, or hit a problem. A collapsed group shows how many are still running.
- You can choose the font Oga's interface uses in Settings → Appearance.
- A task shows your messages just as you wrote them and each step in its readable form. To see the raw data behind them while troubleshooting, turn on Show technical details in Settings → Appearance.
- You can replace Oga's default handoff instructions with your own.
- A task's activity keeps the worker's words in a full-width transcript, shown in full, and folds each run of tool calls into one line you can open.
- A task you've opened stays marked as viewed, and shows a new update only when something new happens on it.
- You can change a task that is waiting to start — what it waits for, which worker or model runs it, or an extra instruction — without cancelling it. A task you cancelled before it started can go back in line, and the tasks waiting on it keep waiting until it does.
- You can no longer set custom worker instructions. Workers receive your brief, project memories, and optional commit attribution, and your brief sets how they report back.
- A task whose worker gives up after Oga blocks one of its steps, such as writing outside the task's folder, now asks you how to go on and names what it couldn't reach, instead of showing as done.
- Workers can use their skills wherever those skills are installed.
- When a worker needs to reach something outside its task, the task asks you to allow or refuse it, or to say what it should do instead.
- A task remembers which rows you expanded and where you scrolled, so switching away and back puts you right where you left off.

## 0.2.2 - 2026-09-25

- When a worker splits its task across subagents, each subagent's work shows as its own group in the task's activity, with its status and its answer.
- Settings is roomier and easier to scan: sections are grouped with icons in the sidebar, each page has a clear title, and every setting sits on its own row.
- OpenCode workers keep working when OpenCode 2 has taken over the `opencode` command: they find your OpenCode 1 install, and if there isn't one, the task stops straight away and says what to do. A worker can also point at a specific OpenCode 1 install.
- OpenCode 2 workers work again with OpenCode 2.0 and later — tasks, follow-ups, the model list with its effort levels, and continuing a task in a terminal — and a worker can point at a specific OpenCode 2 install.
- Picking a task from the list puts you straight in its reply box.
- ⌘B (Ctrl+B on Windows and Linux) shows or hides the task list, and puts you in it so the arrow keys move between tasks.
- The reply box is simpler: task details and options live behind the + button, so typing your next message is the only thing in the way.
- Settings can pick the worker for you: turn on Choosing a worker, paste your TypeSafe key, and work you hand over without naming a worker lands on the one whose strengths fit. Your own rules still catch anything it can't answer, and the task shows which worker was suggested.
- Claude workers can run newer models, like Opus 5.5, by using the Claude Code already installed on your machine.
- A task no longer fails with a confusing error when it starts just as Oga itself is starting up.
- The reply box no longer jumps when the note about continuing a paused task appears.

## 0.2.1 - 2026-09-21

- The Charts view in the usage window works. It shows cost and tokens day by day for the month you are on, and the month arrows move the charts as well as the grid.
- A task no longer ends as blocked just because the worker said it was stuck. A run that worked around a slow test or a missing setup finishes as done, and a task only stops for you when the worker asks a question or the run itself fails.
- A worker that never answers when a task starts gives up in half the time, and the task says what that worker said before it went quiet.
- Settings lists every keyboard shortcut in one place, grouped by what you are doing.
- You can send work to fx, alongside Claude, Codex, OpenCode, Antigravity, and Pi. Pick it in Settings and choose from the models your fx account can reach.
- You can send work to Cursor. Sign in to Cursor once from your terminal, then pick it in Settings and choose from the models your account can reach.
- Workers in Settings open as their own page, so the form, the models, and the environment have room to read.
- Worker messages in the task timeline show their formatting — bold, code, lists — instead of the raw symbols.
- An instruction you send a Claude or OpenCode worker while it works reaches it straight away. Other workers pick it up the moment their current run finishes.
- Each step a worker takes shows as one row that expands to its result, grouped under the turn it ran in, and repeated steps no longer split into duplicates.
- Answers you send a worker appear in full in the transcript instead of stopping mid-sentence.
- "Show more" on a long request opens the whole thing.
- Changed files let you pick what you are looking at: this run's edits, everything not yet committed, or the checkout compared with any branch you choose.
- A task whose model is unavailable or rate limited says so on one row, with the attempt it is on. When the worker runs out of usage, the task waits for it to reset and carries on by itself.
- The task list keeps every task's status right on its own, and catches up by itself after a connection drop, so you never have to refresh to trust it.

## 0.2.0 - 2026-09-13

- Code questions no longer answer from files your git setup ignores, such as local notes and reports.
- Code questions with several words leave out files that only share one everyday word with them.
- Code questions answer faster, and repeated ones answer almost at once. The first question after updating rebuilds the project's index once.
- You can point a code question at one folder or file, so the answer only comes from there.
- Each code answer says in a few words what the match is, so you can pick the right one without opening it.
- A task's details show the branch its checkout is on right now, not the one it started with.
- Starting a task no longer freezes the app or other running tasks, and tasks stay responsive while Oga prepares or removes large separate checkouts.
- Changed files open full screen, with the file list beside the diffs so you can read a task's whole change end to end.
- The red connection bar shows only when Oga is really unreachable, instead of flashing every time a new task lands.
- Many small fixes across the app: buttons no longer double-submit, stopping a task always asks first, truncated paths show the full name on hover, settings and usage speak in plain words, and dialogs keep your focus while you type.

## 0.1.0 - 2026-09-10

- Replies, briefs and update notes show tables, checklists, crossed-out words, dividers, and nested lists, instead of the raw symbols they were written with.
- Long replies appear the moment you open them.
- Changes read the way they do in your editor: full colour in every language, the exact words that changed picked out inside a line, and line numbers — in the changed files panel and in the diffs inside activity.
- Activity rows name work done through Oga in plain language and show concise results when you expand them.
- Work you hand off carries a brief the size of the job. A one-line request stays one line.
- Sorting the task list by priority puts failed, cancelled, and blocked tasks near the top, where they need you.
- You can set the rules your agent follows when it writes up work to hand off — for one project or for all of them — under Settings ▸ Brief Rules.
- Opening the app no longer replays notifications and activity you had already seen.
- `oga query` takes a path, or `path#name`, and answers with that exact place. It also finds two-letter names like `db`.

## 0.0.11 - 2026-09-08

- Every task in the list names the project it runs in, right after the worker. Work with a copy of its own shows the branch too.
- Oga tells you when a task finishes, stops short, or needs an answer, even with the window closed. Click the notification to open that task, or turn notifications off under Settings ▸ Notifications.
- Work you hand off reaches the tools you already connected for that project, instead of only Oga's own.
- Work you hand off stays where you sent it, unless you ask it to split the job up itself.
- Live task updates stay responsive during busy periods, and the app catches up if it falls behind.
- Task durations count only time spent running, not time scheduled or waiting.
- Expanding a search step in the activity view shows what it found, or says plainly that nothing matched.

## 0.0.10 - 2026-09-07

- Pi activity shows while a run is still in progress.
- The About panel shows the version you are actually running.

## 0.0.9 - 2026-09-07

- `oga query` understands Java, C#, C, C++, and Ruby.
- Pi runs show thinking, replies, tool calls, and their results in the activity view, with token counts and estimated cost in usage.
- Update notes show headings, lists, code, and links correctly in the desktop app.
- Models switched off in Settings can no longer receive delegated work.

## 0.0.8 - 2026-09-07

- `difficulty` is gone from `oga delegate`. Sending it gets a clear error naming what to send instead: `kind` for what the work is, `effort` for how hard the model thinks.
- Which model a delegated task lands on is decided by `kind` and your rules, and `kind` gains a `ux` subject.
- Reasoning effort comes from `effort` when you set it, else the model's configured effort, else that model's own default.
- `oga love <model> --when general` takes every piece of work no other rule claimed.
- `oga query` returns every strong match, ranked, instead of flipping between unrelated files when you add or drop a word.

## 0.0.7 - 2026-09-06

- `oga love --when` routes by subject as well as class: `oga love opencode:muse --when ui` sends UI work there, with `backend`, `database`, `docs`, `tests`, `review`, `research`, and `refactor` alongside. `oga delegate --kind` can name the subject or class when the brief never says so.
- `oga love` takes an ordered list of destinations per rule, like `oga love opencode:luna:max claude:opus:low --when ui`. When the first is rate-limited, out of credits, or unavailable, the next one runs, and the task says which one ran and why.
- Work a delegated worker ships says which worker, model, and effort produced it, credited on its commits. Turn it off with `worker: attribution: false` in `.oga.yaml` or `~/.oga.yaml`.
- `oga archive --delete-branch` removes a worktree task's local branch safely, and explains when Git keeps it.
- The Usage window can switch between the month grid and charts of cost, tokens, and cost by model.
- `oga handoff <task-id> --worker <name>` moves a task to another worker or model from the terminal, keeping its id, request, and place in line.
- `oga query` finds constants, types, class members, enum cases, fields, and documentation headings, not only functions, and no longer mistakes a name inside a comment or string for the real thing. Asking about a setting lands on the exact line that holds it.
- Looking something up returns in milliseconds, and a project you haven't touched is ready again almost instantly.
- The project map is gone; asking `oga query` in plain language points at the exact line instead.
- The worker prompt is plain text you own top to bottom, and its default habits live in the worker rules you can rewrite or delete in Settings.
- Shell commands in a Claude run's activity show a short summary, and consecutive commands fold into one row with a count.
- The task footer shows how full the worker's context is, and how far it has grown since the run started.
- Scrollbars stay hidden until you scroll or hover.
- Naming a model by its short name (like `luna`) resolves the same way everywhere, and a short name that could mean more than one model is refused with the options instead of a guess.
- The app no longer goes unresponsive while you have a large archive of tasks and several workers running at once, or while several workers look up code in one project.
- The follow-up box keeps your text if a send fails, and Escape clears a draft. Its keyboard hint names the action it will take: queue, reply, or continue.
- Workers on your main Claude account no longer fail with "Not logged in" while the same account works in the terminal.
- Toast notifications name the task or worker they're about.
- Archiving or restoring a task updates the task list straight away.
- "Newest first" sorts by when you started a task.
- A shell command in the activity view only shows a status line when it failed.
- `oga relearn --force` reads the project again from scratch instead of failing.
- The task header's options menu no longer opens clipped.

## 0.0.6 - 2026-09-05

- The desktop app updates itself.
- New desktop users are guided to connect their AI before handing off work.
- Search your tasks by their text, in the app and with `oga tasks --query`.
- Set a default model per kind of work with `oga love --when`.
- `oga query --limit` and `oga query --code` control how many answers come back and whether they include the code.
- Schedule when delegated or resumed work starts.
- Every task suggests what you can do with it next.
- Follow-up instructions queue when a running worker can't take them yet.
- Files and images handed to a worker show beside the request that sent them.
- Each worker profile keeps its own Codex and Pi sign-in.
- A build you made yourself installs alongside the released Oga instead of replacing it.
- Workers clear small, reversible obstacles themselves before reporting a blocker.
- "Show thinking" sits next to the reply box, and the task menu's "Move to another worker" is no longer cut off.

## 0.0.5 - 2026-09-04

- Oga installs and launches cleanly on both Intel and Apple silicon Macs.
