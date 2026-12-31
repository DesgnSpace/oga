//! The CLI side of every Oga tool. Each command is a table of flags: the
//! table parses the command line, writes the command's `--help`, and is
//! checked against the tool's MCP schema in tests. Commands run through the
//! broker's `/tools/{name}` route, the same code MCP's `tools/call` runs.

use std::{env, io::Read, path::Path};

use oga_client::{ClientError, LoopbackClient, ToolError};
use oga_config::canonical_cwd;
use serde_json::{Map, Value, json};

use crate::{CliError, CliResult, broker_client, parse_duration, parse_limit, resolve_task};

/// How a flag's value lands in the tool's arguments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// The command's bare words. `many` takes several; `optional` allows none.
    Operand { many: bool, optional: bool },
    /// One value.
    Text,
    /// A positive whole number.
    Number,
    /// A duration such as `90s`, `30m` or `2h`, sent in milliseconds.
    Duration,
    /// Repeatable. `none` sends an empty list.
    List,
    /// Comma-separated values.
    Csv,
    /// Takes no value and sends this JSON.
    Set(&'static str),
}

#[derive(Debug)]
pub struct Flag {
    /// Spellings, long form first. An operand is named `<like-this>`.
    pub names: &'static [&'static str],
    /// Where the value goes in the tool's arguments; `scope.read` nests.
    pub arg: &'static str,
    pub input: Input,
    /// What the value looks like in `--help`.
    pub value: &'static str,
    pub help: &'static str,
}

/// Who runs a command once it is parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Runner {
    /// The broker's `/tools/{name}` route.
    Broker,
    /// Its own module, which calls the same service code as the tool:
    /// `memory` opens the store so it works without a broker, and `query`
    /// answers from the calling task's own checkout.
    Own,
}

#[derive(Debug)]
pub struct ToolCommand {
    pub tool: &'static str,
    pub words: &'static [&'static str],
    pub summary: &'static str,
    pub flags: &'static [Flag],
    /// Arguments every call sends, as JSON.
    pub fixed: &'static [(&'static str, &'static str)],
    /// Record groups asked for when printing for a person, so the lines
    /// printed have what they show. `--json` keeps the tool's own default.
    pub readable_fields: &'static [&'static str],
    pub runner: Runner,
}

impl ToolCommand {
    pub fn name(&self) -> String {
        self.words.join(" ")
    }

    fn operand(&self) -> Option<&Flag> {
        self.flags
            .iter()
            .find(|flag| matches!(flag.input, Input::Operand { .. }))
    }

    fn flag(&self, name: &str) -> Option<&Flag> {
        self.flags
            .iter()
            .find(|flag| !matches!(flag.input, Input::Operand { .. }) && flag.names.contains(&name))
    }

    fn takes_fields(&self) -> bool {
        self.flags.iter().any(|flag| flag.arg == "fields")
    }
}

const fn flag(
    names: &'static [&'static str],
    arg: &'static str,
    input: Input,
    value: &'static str,
    help: &'static str,
) -> Flag {
    Flag {
        names,
        arg,
        input,
        value,
        help,
    }
}

const TASK: Flag = flag(
    &["<task-id>"],
    "taskId",
    Input::Operand {
        many: false,
        optional: false,
    },
    "",
    "The task, by its id or the start of one.",
);
const TASKS: Flag = flag(
    &["<task-id>..."],
    "taskId",
    Input::Operand {
        many: true,
        optional: false,
    },
    "",
    "One or more tasks, by id or the start of one.",
);
const FIELDS: Flag = flag(
    &["--fields"],
    "fields",
    Input::Csv,
    "<groups>",
    "With --json, the record groups to return, comma-separated: routing, context, label, location, scope, prompt, shippedPrompt, output, attempts, completion, spend, or all.",
);
const READ: Flag = flag(
    &["--read"],
    "scope.read",
    Input::List,
    "<path>",
    "A path the worker may open, relative to the folder. Repeat it. Paths it may change are readable too.",
);
const WRITE: Flag = flag(
    &["--write"],
    "scope.write",
    Input::List,
    "<path>",
    "A path the worker may change. Repeat it. Given --read but no --write, the task is read-only; --write none says so outright.",
);
const WORKER: Flag = flag(
    &["--worker"],
    "profile",
    Input::Text,
    "<worker>",
    "The account to run on. `oga models` lists them.",
);
const MODEL: Flag = flag(
    &["--model"],
    "model",
    Input::Text,
    "<model>",
    "The model to run. A unique short name works.",
);
const EFFORT: Flag = flag(
    &["--effort"],
    "effort",
    Input::Text,
    "<level>",
    "How hard the model thinks: minimal, low, medium, high, xhigh, or max.",
);
const TIMEOUT: Flag = flag(
    &["--timeout"],
    "timeoutMs",
    Input::Duration,
    "<duration>",
    "Stop the run after this long, such as 45m or 2h. At most 24h.",
);
const START_AT: Flag = flag(
    &["--start-at"],
    "startAt",
    Input::Text,
    "<when>",
    "Start later instead of now: a delay such as 4h, or an exact time.",
);
const ON_BLOCKER_FAILURE: Flag = flag(
    &["--on-blocker-failure"],
    "onBlockerFailure",
    Input::Text,
    "hold|run",
    "If a task it waits on fails: hold (the default) keeps it waiting, run starts it anyway.",
);
const PARENT: Flag = flag(
    &["--parent"],
    "parent",
    Input::Text,
    "<task-id>",
    "Group it under this task, so `oga tasks --parent` lists the batch.",
);
const MESSAGE: Flag = flag(
    &["-m", "--message"],
    "instruction",
    Input::Text,
    "<text>",
    "What to tell the worker. - reads it from standard input.",
);
const DELETE_BRANCH: Flag = flag(
    &["--delete-branch"],
    "deleteBranch",
    Input::Set("true"),
    "",
    "Also delete the task's branch once its checkout is gone. A branch with unmerged commits, or checked out elsewhere, is kept.",
);
const CWD: Flag = flag(
    &["--cwd"],
    "cwd",
    Input::Text,
    "<dir>",
    "Use this project folder. Defaults to the current folder.",
);

/// Every tool, and the command that runs it, in the order `oga help` lists
/// them.
pub const TOOL_COMMANDS: &[ToolCommand] = &[
    ToolCommand {
        tool: "delegate",
        words: &["delegate"],
        summary: "Hand a task to a worker and print its id.",
        flags: &[
            flag(
                &["<task>"],
                "prompt",
                Input::Operand {
                    many: false,
                    optional: false,
                },
                "",
                "What to do, quoted. - reads it from standard input.",
            ),
            WORKER,
            MODEL,
            flag(
                &["--kind"],
                "kind",
                Input::Text,
                "<kind>",
                "The kind of work, so Oga picks a model that suits it: mechanical, general, build, context, reasoning, ui, ux, backend, database, docs, tests, review, research, or refactor.",
            ),
            EFFORT,
            flag(
                &["--cwd"],
                "cwd",
                Input::Text,
                "<dir>",
                "Run it in this folder. Defaults to the current folder.",
            ),
            flag(
                &["--title"],
                "title",
                Input::Text,
                "<title>",
                "A short label, at most 60 characters. Defaults to the task's first line.",
            ),
            flag(
                &["--tldr"],
                "tldr",
                Input::Text,
                "<sentence>",
                "One plain sentence on what it will do, at most 200 characters. Defaults to the task's first line.",
            ),
            READ,
            WRITE,
            flag(
                &["--can-delegate"],
                "canDelegate",
                Input::Set("true"),
                "",
                "Let the worker hand parts of the work to other workers.",
            ),
            TIMEOUT,
            flag(
                &["--worktree"],
                "worktree",
                Input::Set("true"),
                "",
                "Run it in its own checkout on a new branch, instead of in the folder.",
            ),
            flag(
                &["--from"],
                "worktree.from",
                Input::Text,
                "<ref>",
                "With a worktree, start from this commit, branch, or tag. Defaults to HEAD.",
            ),
            flag(
                &["--branch"],
                "worktree.branch",
                Input::Text,
                "<branch>",
                "With a worktree, the branch the work lands on. Defaults to oga/<title>.",
            ),
            flag(
                &["--link"],
                "worktree.link",
                Input::List,
                "<path>",
                "With a worktree, an untracked path to copy into it. Repeat it. --link none copies nothing.",
            ),
            flag(
                &["--join"],
                "worktree.join",
                Input::Text,
                "<task-id>",
                "Work in that task's checkout and branch, as a reviewer or fixer would.",
            ),
            flag(
                &["--depends-on"],
                "dependsOn",
                Input::List,
                "<task-id>",
                "Wait for this task to complete first. Repeat it.",
            ),
            ON_BLOCKER_FAILURE,
            START_AT,
            PARENT,
            flag(
                &["--attach"],
                "attachments",
                Input::List,
                "<file>",
                "A file or image shown beside the task for whoever follows it. Repeat it. The worker does not get it.",
            ),
            FIELDS,
        ],
        fixed: &[],
        readable_fields: &["label", "location", "scope"],
        runner: Runner::Broker,
    },
    ToolCommand {
        tool: "tasks",
        words: &["tasks"],
        summary: "List today's tasks, or search all of them.",
        flags: &[
            flag(
                &["--query", "-q"],
                "query",
                Input::Text,
                "<text>",
                "Search every task's title, summary, and brief.",
            ),
            flag(
                &["--state"],
                "state",
                Input::List,
                "<state>",
                "Only tasks in this state now. Repeat it for several.",
            ),
            flag(
                &["--since"],
                "since",
                Input::Text,
                "<time>",
                "Only tasks updated at or after this UTC time, such as 2026-12-01T00:00:00Z.",
            ),
            flag(
                &["--until"],
                "until",
                Input::Text,
                "<time>",
                "Only tasks updated before this UTC time.",
            ),
            flag(
                &["--oldest"],
                "order",
                Input::Set("\"oldest\""),
                "",
                "Oldest first. Newest first is the default.",
            ),
            flag(
                &["--worker"],
                "profile",
                Input::Text,
                "<worker>",
                "Only tasks sent to this account.",
            ),
            flag(
                &["--parent"],
                "parent",
                Input::Text,
                "<task-id>",
                "One batch: this task and every task grouped under it.",
            ),
            flag(
                &["--archived"],
                "archived",
                Input::Set("\"only\""),
                "",
                "Only archived tasks.",
            ),
            flag(
                &["--with-archived"],
                "archived",
                Input::Set("\"include\""),
                "",
                "Archived tasks as well as active ones.",
            ),
            flag(
                &["--limit"],
                "limit",
                Input::Number,
                "<n>",
                "At most this many rows, up to 100. Default 20.",
            ),
            FIELDS,
        ],
        fixed: &[],
        readable_fields: &["label", "location"],
        runner: Runner::Broker,
    },
    ToolCommand {
        tool: "inspect",
        words: &["inspect"],
        summary: "Show one task: where it stands, what it said, and what to do next.",
        flags: &[TASK, FIELDS],
        fixed: &[],
        readable_fields: &[],
        runner: Runner::Broker,
    },
    ToolCommand {
        tool: "reply",
        words: &["reply"],
        summary: "Answer a task that stopped to ask a question.",
        flags: &[
            TASK,
            flag(
                &["-m", "--message"],
                "answer",
                Input::Text,
                "<answer>",
                "The answer. - reads it from standard input.",
            ),
            READ,
            WRITE,
            FIELDS,
        ],
        fixed: &[],
        readable_fields: &["label"],
        runner: Runner::Broker,
    },
    ToolCommand {
        tool: "steer",
        words: &["steer"],
        summary: "Correct a running task's course without stopping it.",
        flags: &[
            TASK,
            flag(
                &["-m", "--message"],
                "instruction",
                Input::Text,
                "<text>",
                "The correction, in a sentence or two. - reads it from standard input.",
            ),
            FIELDS,
        ],
        fixed: &[],
        readable_fields: &["label"],
        runner: Runner::Broker,
    },
    ToolCommand {
        tool: "resume",
        words: &["resume"],
        summary: "Continue a stopped task, keeping its id and history.",
        flags: &[
            TASK,
            MESSAGE,
            MODEL,
            EFFORT,
            TIMEOUT,
            START_AT,
            flag(
                &["--queue"],
                "queue",
                Input::Set("\"add\""),
                "",
                "With -m, run the instruction after the current run finishes cleanly.",
            ),
            flag(
                &["--clear-queue"],
                "queue",
                Input::Set("\"clear\""),
                "",
                "Drop the instructions waiting for the current run to finish.",
            ),
            READ,
            WRITE,
            FIELDS,
        ],
        fixed: &[],
        readable_fields: &["label", "routing"],
        runner: Runner::Broker,
    },
    ToolCommand {
        tool: "handoff",
        words: &["handoff"],
        summary: "Move a task to another worker or model, keeping its id and place in line.",
        flags: &[
            TASK,
            flag(
                &["--worker"],
                "profile",
                Input::Text,
                "<worker>",
                "The account to move it to. Omit to change only the model.",
            ),
            MODEL,
            EFFORT,
            READ,
            WRITE,
            FIELDS,
        ],
        fixed: &[],
        readable_fields: &["label", "routing"],
        runner: Runner::Broker,
    },
    ToolCommand {
        tool: "edit",
        words: &["edit"],
        summary: "Change a task that has not started, or put an ended one back in line.",
        flags: &[
            TASK,
            flag(
                &["--depends-on"],
                "dependsOn",
                Input::List,
                "<task-id>",
                "Replace what it waits on. Repeat it. --depends-on none clears the list.",
            ),
            flag(
                &["--add-dep"],
                "addDependsOn",
                Input::List,
                "<task-id>",
                "Also wait on this task. Repeat it.",
            ),
            flag(
                &["--remove-dep"],
                "removeDependsOn",
                Input::List,
                "<task-id>",
                "Stop waiting on this task. Repeat it.",
            ),
            ON_BLOCKER_FAILURE,
            WORKER,
            MODEL,
            EFFORT,
            PARENT,
            TIMEOUT,
            flag(
                &["-m", "--message"],
                "instruction",
                Input::Text,
                "<text>",
                "Add this to its brief. - reads it from standard input.",
            ),
            flag(
                &["--requeue"],
                "requeue",
                Input::Set("true"),
                "",
                "Put a task cancelled before it started back to waiting.",
            ),
            flag(
                &["--rearm"],
                "rearm",
                Input::Set("true"),
                "",
                "Run this ended task again, in its own session, once what it waits on completes again.",
            ),
            flag(
                &["--no-rearm"],
                "rearm",
                Input::Set("false"),
                "",
                "Undo --rearm.",
            ),
            FIELDS,
        ],
        fixed: &[],
        readable_fields: &["label", "routing"],
        runner: Runner::Broker,
    },
    ToolCommand {
        tool: "cancel",
        words: &["cancel"],
        summary: "Stop tasks.",
        flags: &[
            TASKS,
            flag(
                &["--reason"],
                "reason",
                Input::Text,
                "<text>",
                "Why, shown to whoever follows the task.",
            ),
            FIELDS,
        ],
        fixed: &[],
        readable_fields: &["label"],
        runner: Runner::Broker,
    },
    ToolCommand {
        tool: "complete",
        words: &["complete"],
        summary: "Record a task as completed when its work landed but the run did not say so.",
        flags: &[
            TASK,
            flag(
                &["-m", "--reason"],
                "reason",
                Input::Text,
                "<text>",
                "How you know the work landed, such as the commit or PR. Required.",
            ),
            flag(
                &["--by"],
                "assertedBy",
                Input::Text,
                "<name>",
                "Who checked. Defaults to your user name.",
            ),
            FIELDS,
        ],
        fixed: &[],
        readable_fields: &["label"],
        runner: Runner::Broker,
    },
    ToolCommand {
        tool: "archive",
        words: &["archive"],
        summary: "Hide tasks from the active lists. Their history stays.",
        flags: &[TASKS, DELETE_BRANCH, FIELDS],
        fixed: &[],
        readable_fields: &["label"],
        runner: Runner::Broker,
    },
    ToolCommand {
        tool: "archive",
        words: &["restore"],
        summary: "Bring archived tasks back.",
        flags: &[TASKS, FIELDS],
        fixed: &[("archived", "false")],
        readable_fields: &["label"],
        runner: Runner::Broker,
    },
    ToolCommand {
        tool: "query",
        words: &["query"],
        summary: "Ask in plain words where something is in the code.",
        flags: &[
            flag(
                &["<question>"],
                "q",
                Input::Operand {
                    many: true,
                    optional: false,
                },
                "",
                "What you are looking for. A path, or path#name, goes straight there.",
            ),
            flag(
                &["--in"],
                "in",
                Input::List,
                "<path>",
                "Answer only from this folder or file. Repeat it.",
            ),
            flag(
                &["--code"],
                "code",
                Input::Set("true"),
                "",
                "Print the source under each answer.",
            ),
            flag(
                &["--limit"],
                "limit",
                Input::Number,
                "<n>",
                "How many answers, up to 20. Default 7.",
            ),
            CWD,
        ],
        fixed: &[],
        readable_fields: &[],
        runner: Runner::Own,
    },
    ToolCommand {
        tool: "memory",
        words: &["memory"],
        summary: "List, get, set, or remove the facts every worker in a project is given.",
        flags: &[
            flag(
                &["<action>"],
                "action",
                Input::Operand {
                    many: false,
                    optional: false,
                },
                "",
                "list, get, set, or remove.",
            ),
            flag(
                &["<key>"],
                "key",
                Input::Operand {
                    many: false,
                    optional: true,
                },
                "",
                "The fact's name.",
            ),
            flag(
                &["<value>"],
                "value",
                Input::Operand {
                    many: false,
                    optional: true,
                },
                "",
                "The fact, for set.",
            ),
            flag(
                &["--global"],
                "scope",
                Input::Set("\"global\""),
                "",
                "Facts that apply in every project.",
            ),
            CWD,
            flag(
                &["--expected-version"],
                "expectedVersion",
                Input::Number,
                "<n>",
                "The version you read, so a newer change is not overwritten.",
            ),
        ],
        fixed: &[],
        readable_fields: &[],
        runner: Runner::Own,
    },
    ToolCommand {
        tool: "models",
        words: &["models"],
        summary: "List the models each worker can run, and how much of each account is used.",
        flags: &[
            flag(
                &["--worker"],
                "profile",
                Input::Text,
                "<worker>",
                "Only this account.",
            ),
            flag(
                &["--provider"],
                "provider",
                Input::Text,
                "<provider>",
                "Only this provider's accounts: claude, codex, opencode, opencode-2, antigravity, pi, fx, cursor, or command-code.",
            ),
            flag(
                &["--query", "-q"],
                "query",
                Input::Text,
                "<text>",
                "Only model ids containing this text.",
            ),
            flag(
                &["--cwd"],
                "cwd",
                Input::Text,
                "<dir>",
                "Apply this project's rules. Defaults to the current folder.",
            ),
            flag(
                &["--refresh"],
                "refresh",
                Input::Set("true"),
                "",
                "Ask each account for its models again instead of using the saved list.",
            ),
            flag(
                &["--no-usage"],
                "usage",
                Input::Set("false"),
                "",
                "Skip reading how much of each account is used.",
            ),
            flag(
                &["--limit"],
                "limit",
                Input::Number,
                "<n>",
                "At most this many rows. Default 50.",
            ),
        ],
        fixed: &[],
        readable_fields: &[],
        runner: Runner::Broker,
    },
    ToolCommand {
        tool: "worktree-remove",
        words: &["worktree", "remove"],
        summary: "Remove a task's checkout, or every settled checkout of a project.",
        flags: &[
            flag(
                &["<task-id>"],
                "taskId",
                Input::Operand {
                    many: false,
                    optional: true,
                },
                "",
                "The task whose checkout to remove. Give this or --project.",
            ),
            flag(
                &["--project"],
                "project",
                Input::Text,
                "<dir>",
                "Remove every settled checkout of this project instead.",
            ),
            DELETE_BRANCH,
        ],
        fixed: &[],
        readable_fields: &[],
        runner: Runner::Broker,
    },
    ToolCommand {
        tool: "health",
        words: &["health"],
        summary: "Check that the broker is running, and which build it is.",
        flags: &[],
        fixed: &[],
        readable_fields: &[],
        runner: Runner::Broker,
    },
];

/// Options that were taken away, and what to use instead.
const REMOVED_FLAGS: &[(&str, &str)] = &[(
    "--difficulty",
    "difficulty is no longer an option; use --kind to name the work and --effort to set how hard the model thinks",
)];

/// Arguments whose value `-` reads from standard input.
const STDIN_ARGS: &[&str] = &["prompt", "answer", "instruction", "reason"];

/// The command these words start, and the words after it.
pub fn find(args: &[String]) -> Option<(&'static ToolCommand, &[String])> {
    TOOL_COMMANDS.iter().find_map(|command| {
        let count = command.words.len();
        let starts = args.len() >= count
            && command
                .words
                .iter()
                .zip(args)
                .all(|(word, arg)| word == arg);
        starts.then(|| (command, &args[count..]))
    })
}

pub fn usage(command: &ToolCommand) -> String {
    let operand = command
        .flags
        .iter()
        .filter(|flag| matches!(flag.input, Input::Operand { .. }))
        .map(|flag| match flag.input {
            Input::Operand { optional: true, .. } => format!(" [{}]", flag.names[0]),
            _ => format!(" {}", flag.names[0]),
        })
        .collect::<String>();
    let mut text = format!(
        "Usage: oga {}{operand} [options]\n\n{}\n",
        command.name(),
        command.summary
    );
    let mut rows = command
        .flags
        .iter()
        .map(|flag| {
            let names = flag.names.join(", ");
            let left = if flag.value.is_empty() {
                names
            } else {
                format!("{names} {}", flag.value)
            };
            (left, flag.help)
        })
        .collect::<Vec<_>>();
    rows.push((
        "--json".into(),
        "Print the result as JSON, as the MCP tool answers it.",
    ));
    let width = rows.iter().map(|(left, _)| left.len()).max().unwrap_or(0);
    text.push('\n');
    for (left, help) in rows {
        text.push_str(&format!("  {left:width$}  {help}\n"));
    }
    text.trim_end().to_owned()
}

/// The parsed command line: the tool's arguments, and how to print.
#[derive(Debug, Default)]
pub struct Call {
    pub args: Map<String, Value>,
    pub json: bool,
}

pub fn parse(command: &ToolCommand, words: &[String]) -> CliResult<Call> {
    let mut call = Call::default();
    for (arg, value) in command.fixed {
        call.args.insert(
            (*arg).into(),
            serde_json::from_str(value).expect("fixed JSON"),
        );
    }
    let mut operands = Vec::new();
    let mut index = 0;
    while index < words.len() {
        let word = words[index].as_str();
        index += 1;
        if word == "--json" {
            call.json = true;
            continue;
        }
        if !word.starts_with('-') || word == "-" {
            operands.push(word.to_owned());
            continue;
        }
        let (name, inline) = match word.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_owned())),
            _ => (word, None),
        };
        if let Some((_, message)) = REMOVED_FLAGS.iter().find(|(flag, _)| *flag == name) {
            return Err(CliError::new(*message));
        }
        let flag = command
            .flag(name)
            .ok_or_else(|| CliError::new(format!("unknown option: {name}")))?;
        if let Input::Set(json) = flag.input {
            if inline.is_some() {
                return Err(CliError::new(format!("{name} takes no value")));
            }
            place(
                &mut call.args,
                flag.arg,
                serde_json::from_str(json).expect("flag JSON"),
            );
            continue;
        }
        let raw = match inline {
            Some(value) => value,
            None => {
                let value = words
                    .get(index)
                    .ok_or_else(|| CliError::new(format!("{name} needs a value")))?;
                index += 1;
                value.clone()
            }
        };
        add_value(&mut call.args, flag, raw)?;
    }
    take_operands(command, operands, &mut call.args)?;
    Ok(call)
}

fn add_value(args: &mut Map<String, Value>, flag: &Flag, raw: String) -> CliResult<()> {
    let value = match flag.input {
        Input::Text => json!(read_stdin_for(flag.arg, raw)?),
        Input::Number => json!(parse_limit(&raw)?),
        Input::Duration => {
            let millis = parse_duration(&raw)?.as_millis();
            json!(u64::try_from(millis).unwrap_or(u64::MAX))
        }
        Input::Csv => json!(
            raw.split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .collect::<Vec<_>>()
        ),
        Input::List => {
            let list = list_at(args, flag.arg);
            if raw == "none" {
                list.clear();
            } else {
                list.push(json!(raw));
            }
            return Ok(());
        }
        Input::Set(_) | Input::Operand { .. } => unreachable!("handled by the caller"),
    };
    place(args, flag.arg, value);
    Ok(())
}

fn take_operands(
    command: &ToolCommand,
    operands: Vec<String>,
    args: &mut Map<String, Value>,
) -> CliResult<()> {
    let name = command.name();
    let Some(flag) = command.operand() else {
        if let Some(extra) = operands.first() {
            return Err(CliError::new(format!("{name} does not take '{extra}'")));
        }
        return Ok(());
    };
    let Input::Operand { many, optional } = flag.input else {
        unreachable!("operand() finds operands");
    };
    let label = flag.names[0];
    match operands.as_slice() {
        [] if optional => {}
        [] => {
            return Err(CliError::new(format!(
                "{name} needs {label}\n{}",
                usage(command)
            )));
        }
        [_, _, ..] if !many => {
            return Err(CliError::new(format!(
                "{name} takes one {label}; quote it if it has spaces"
            )));
        }
        [one] if !many => {
            let value = read_stdin_for(flag.arg, one.clone())?;
            args.insert(flag.arg.into(), json!(value));
        }
        all if flag.arg == "taskId" => {
            args.insert(flag.arg.into(), json!(all));
        }
        all => {
            args.insert(flag.arg.into(), json!(all.join(" ")));
        }
    }
    Ok(())
}

fn read_stdin_for(arg: &str, raw: String) -> CliResult<String> {
    if raw != "-" || !STDIN_ARGS.contains(&arg) {
        return Ok(raw);
    }
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text)?;
    Ok(text)
}

/// Puts `value` at a dotted path. A switch such as `--worktree` never
/// replaces the options `--from` or `--branch` already gave it.
fn place(args: &mut Map<String, Value>, path: &str, value: Value) {
    let (parents, leaf) = match path.rsplit_once('.') {
        Some((parents, leaf)) => (Some(parents), leaf),
        None => (None, path),
    };
    let target = match parents {
        Some(parents) => object_at(args, parents),
        None => args,
    };
    let keeps_options = value == json!(true) && target.get(leaf).is_some_and(Value::is_object);
    if !keeps_options {
        target.insert(leaf.into(), value);
    }
}

fn object_at<'a>(args: &'a mut Map<String, Value>, path: &str) -> &'a mut Map<String, Value> {
    path.split('.').fold(args, |map, key| {
        let entry = map.entry(key).or_insert_with(|| json!({}));
        if !entry.is_object() {
            *entry = json!({});
        }
        entry.as_object_mut().expect("just made an object")
    })
}

fn list_at<'a>(args: &'a mut Map<String, Value>, path: &str) -> &'a mut Vec<Value> {
    let (parents, leaf) = match path.rsplit_once('.') {
        Some((parents, leaf)) => (Some(parents), leaf),
        None => (None, path),
    };
    let target = match parents {
        Some(parents) => object_at(args, parents),
        None => args,
    };
    let entry = target.entry(leaf).or_insert_with(|| json!([]));
    if !entry.is_array() {
        *entry = json!([]);
    }
    entry.as_array_mut().expect("just made a list")
}

pub async fn run(command: &ToolCommand, words: &[String]) -> CliResult<i32> {
    let mut call = parse(command, words)?;
    fill_defaults(command, &mut call)?;
    let client = broker_client()?;
    resolve_task_ids(&client, &mut call.args).await?;
    let caller = env::var("OGA_TASK_ID").ok().filter(|id| !id.is_empty());
    let result = client
        .call_tool(
            command.tool,
            &Value::Object(call.args.clone()),
            caller.as_deref(),
        )
        .await;
    let value = match result {
        Ok(value) => value,
        Err(ToolError::Failed { message, next }) if call.json => {
            eprintln!("{}", json!({ "error": message, "next": next }));
            return Ok(2);
        }
        Err(ToolError::Failed { message, next }) => {
            let id = call.args.get("taskId").and_then(Value::as_str);
            let mut text = message;
            for line in next_lines(&next, id) {
                text.push('\n');
                text.push_str(&line);
            }
            return Err(CliError::new(text));
        }
        Err(ToolError::Client(error)) => return Err(broker_error(&client, *error)),
    };
    if call.json {
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        println!("{}", render(command, &call.args, &value));
    }
    Ok(i32::from(any_failed(&value)))
}

/// What the CLI fills in that an MCP caller passes itself.
fn fill_defaults(command: &ToolCommand, call: &mut Call) -> CliResult<()> {
    let args = &mut call.args;
    for key in ["cwd", "project"] {
        if let Some(Value::String(path)) = args.get(key) {
            let absolute = env::current_dir()?.join(path);
            args.insert(
                key.into(),
                json!(canonical_cwd(absolute).display().to_string()),
            );
        }
    }
    match command.tool {
        "delegate" => {
            let prompt = args["prompt"].as_str().unwrap_or_default().to_owned();
            if prompt.trim().is_empty() {
                return Err(CliError::new("the task is empty"));
            }
            if !args.contains_key("cwd") {
                let cwd = canonical_cwd(env::current_dir()?);
                args.insert("cwd".into(), json!(cwd.display().to_string()));
            }
            args.entry("title")
                .or_insert_with(|| json!(brief_summary(&prompt, 60)));
            args.entry("tldr")
                .or_insert_with(|| json!(brief_summary(&prompt, 200)));
        }
        "models" if !args.contains_key("cwd") => {
            let cwd = canonical_cwd(env::current_dir()?);
            args.insert("cwd".into(), json!(cwd.display().to_string()));
        }
        "complete" => {
            if !args.contains_key("reason") {
                return Err(CliError::new(
                    "complete needs -m \"<how you know the work landed>\"",
                ));
            }
            args.entry("assertedBy").or_insert_with(|| {
                json!(env::var("USER").unwrap_or_else(|_| "oga CLI".to_owned()))
            });
        }
        _ => {}
    }
    if let Some(Value::Array(paths)) = args.get_mut("attachments") {
        let here = env::current_dir()?;
        for path in paths.iter_mut() {
            let absolute = here.join(path.as_str().unwrap_or_default());
            *path = json!(absolute.display().to_string());
        }
    }
    let wants_readable =
        !call.json && command.takes_fields() && !command.readable_fields.is_empty();
    if wants_readable {
        let fields = list_at(args, "fields");
        for group in command.readable_fields {
            if !fields.contains(&json!(group)) {
                fields.push(json!(group));
            }
        }
    }
    Ok(())
}

/// The first line of a brief, cut to `max` characters, as a title.
fn brief_summary(prompt: &str, max: usize) -> String {
    let line = prompt
        .lines()
        .map(|line| line.trim().trim_start_matches('#').trim())
        .find(|line| !line.is_empty())
        .unwrap_or("Delegated task");
    if line.chars().count() <= max {
        return line.to_owned();
    }
    let head: String = line.chars().take(max - 1).collect();
    format!("{}…", head.trim_end())
}

/// Lets a caller name a task by the start of its id.
async fn resolve_task_ids(client: &LoopbackClient, args: &mut Map<String, Value>) -> CliResult<()> {
    match args.get_mut("taskId") {
        Some(Value::String(id)) => *id = resolve_task(client, id).await?.id,
        Some(Value::Array(ids)) => {
            for id in ids {
                let prefix = id.as_str().unwrap_or_default().to_owned();
                *id = json!(resolve_task(client, &prefix).await?.id);
            }
        }
        _ => {}
    }
    Ok(())
}

fn broker_error(client: &LoopbackClient, error: ClientError) -> CliError {
    match error {
        ClientError::Transport { .. } => CliError::new(format!(
            "oga broker is not running at {}; start it with 'oga serve'",
            client.base_url()
        )),
        error => CliError::new(error.to_string()),
    }
}

/// A batch where one task could not be changed exits 1.
fn any_failed(value: &Value) -> bool {
    match value {
        Value::Array(entries) => entries.iter().any(|entry| entry.get("error").is_some()),
        _ => false,
    }
}

fn render(command: &ToolCommand, args: &Map<String, Value>, value: &Value) -> String {
    match command.tool {
        "delegate" => delegated(value),
        "tasks" => task_table(args, value),
        "inspect" => task_record(value),
        "models" => model_table(value),
        "health" => health(value),
        "worktree-remove" => worktree_removed(value),
        "cancel" | "archive" => batch(command, args, value),
        _ => changed(command.tool, args, value),
    }
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn task_title(task: &Value) -> &str {
    [text(task, "title"), text(task, "tldr")]
        .into_iter()
        .find(|title| !title.is_empty())
        .unwrap_or("Untitled task")
}

/// The moves a result suggests, as the commands that make them.
fn next_lines(next: &[Value], id: Option<&str>) -> Vec<String> {
    let hints = next
        .iter()
        .filter_map(|hint| {
            let tool = hint.get("tool")?.as_str()?;
            let command = TOOL_COMMANDS.iter().find(|command| command.tool == tool)?;
            let target = id.map(|id| format!(" {id}")).unwrap_or_default();
            Some(format!(
                "  oga {}{target}  {}",
                command.name(),
                text(hint, "when")
            ))
        })
        .collect::<Vec<_>>();
    if hints.is_empty() {
        return hints;
    }
    std::iter::once("Next:".to_owned()).chain(hints).collect()
}

fn with_next(mut lines: Vec<String>, value: &Value) -> String {
    let next = value
        .get("next")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    lines.extend(next_lines(next, value.get("id").and_then(Value::as_str)));
    lines.join("\n")
}

fn delegated(task: &Value) -> String {
    let id = text(task, "id");
    let mut lines = vec![format!("Delegated {id} {}", task_title(task))];
    if task.get("grantId").is_none() {
        lines.push(format!(
            "No files are approved for this project yet, so it can change anything in {}.",
            text(task, "cwd")
        ));
    }
    lines.push(format!("oga watch {id}"));
    lines.join("\n")
}

/// Rows `tasks` answers with when the caller names no limit.
const TASKS_DEFAULT_LIMIT: u64 = 20;

fn task_table(args: &Map<String, Value>, rows: &Value) -> String {
    let rows = rows.as_array().map(Vec::as_slice).unwrap_or_default();
    if rows.is_empty() {
        return "No tasks.".into();
    }
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(TASKS_DEFAULT_LIMIT);
    let maybe_more = rows.len() as u64 >= limit;
    let table = rows
        .iter()
        .map(|task| {
            let id = text(task, "id");
            let folder = Path::new(text(task, "cwd"))
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            format!(
                "{} {} {} {folder}",
                &id[..id.len().min(8)],
                text(task, "state"),
                task_title(task),
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    if !maybe_more {
        return table;
    }
    format!("{table}\nShowing the first {limit}; there may be more. Raise --limit, up to 100.")
}

fn task_record(task: &Value) -> String {
    let mut lines = vec![
        format!("{}  {}", text(task, "id"), text(task, "state")),
        task_title(task).to_owned(),
    ];
    let labelled = [
        ("Worker", "profileId"),
        ("Model", "model"),
        ("Effort", "effort"),
        ("Folder", "cwd"),
        ("Branch", "branch"),
        ("Created", "createdAt"),
        ("Updated", "updatedAt"),
        ("Archived", "archivedAt"),
        ("Question", "question"),
        ("Error", "error"),
    ];
    for (label, key) in labelled {
        let value = text(task, key);
        if !value.is_empty() {
            lines.push(format!("{label:<9} {value}"));
        }
    }
    if let Some(waits) = task.get("dependsOn").and_then(Value::as_array) {
        let ids = waits.iter().filter_map(Value::as_str).collect::<Vec<_>>();
        lines.push(format!("{:<9} {}", "Waits on", ids.join(", ")));
        let policy = match text(task, "onBlockerFailure") {
            "run" => "If one fails, it runs anyway.",
            _ => "If one fails, it keeps waiting.",
        };
        lines.push(format!("{:<9} {policy}", ""));
    }
    let parent = text(task, "parentTaskId");
    if !parent.is_empty() {
        lines.push(format!("{:<9} {parent}", "Parent"));
    }
    if let Some(scope) = task.get("scope") {
        lines.push(format!("{:<9} {}", "Reads", paths(&scope["read"])));
        lines.push(format!("{:<9} {}", "Changes", paths(&scope["write"])));
    }
    if let Some(cost) = task.get("costUsd").and_then(Value::as_f64) {
        lines.push(format!("{:<9} ${cost:.2}", "Cost"));
    }
    let output = text(task, "output").trim();
    if !output.is_empty() {
        lines.push(String::new());
        lines.push(output.to_owned());
    }
    with_next(lines, task)
}

/// A scope's path list as a person reads it.
fn paths(list: &Value) -> String {
    let paths = list
        .as_array()
        .map(|paths| paths.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    match paths.as_slice() {
        [] => "nothing".into(),
        ["**"] => "everything in its folder".into(),
        paths => paths.join(", "),
    }
}

fn model_table(body: &Value) -> String {
    let mut table = model_rows_table(body);
    if let Some(warnings) = body["warnings"].as_array() {
        for warning in warnings.iter().filter_map(Value::as_str) {
            table.push('\n');
            table.push_str(warning);
        }
    }
    table
}

fn model_rows_table(body: &Value) -> String {
    let rows = body["models"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if rows.is_empty() {
        if body["warnings"].is_array() {
            return "The model list is incomplete.".into();
        }
        return "No enabled models match.".into();
    }
    let usage = |row: &Value| {
        let summary = row
            .get("usage")
            .or_else(|| body["usage"].get(text(row, "profile")));
        let Some(summary) = summary else {
            return String::new();
        };
        if summary["rateLimited"] == json!(true) {
            return "rate limited".into();
        }
        if summary["outOfCredits"] == json!(true) {
            return "out of credits".into();
        }
        match summary.get("percentUsed").and_then(Value::as_f64) {
            Some(percent) => format!("{percent:.0}% used"),
            None => "unknown".into(),
        }
    };
    let cells = rows
        .iter()
        .map(|row| {
            let mut notes = Vec::new();
            if row["loved"] == json!(true) {
                notes.push("loved".to_owned());
            }
            if let Some(reason) = row.get("unavailable").and_then(Value::as_str) {
                notes.push(reason.to_owned());
            }
            [
                text(row, "profile").to_owned(),
                text(row, "model").to_owned(),
                usage(row),
                notes.join("; "),
            ]
        })
        .collect::<Vec<_>>();
    let header = ["WORKER", "MODEL", "USAGE", "NOTE"].map(str::to_owned);
    let mut table = columns(std::iter::once(header).chain(cells).collect());
    if let Some(more) = body.get("moreRows").and_then(Value::as_u64) {
        table.push_str(&format!("\n{more} more; narrow with -q or raise --limit."));
    }
    table
}

fn columns(rows: Vec<[String; 4]>) -> String {
    let widths = (0..3)
        .map(|column| {
            rows.iter()
                .map(|row| row[column].chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect::<Vec<_>>();
    rows.iter()
        .map(|row| {
            format!(
                "{:w0$}  {:w1$}  {:w2$}  {}",
                row[0],
                row[1],
                row[2],
                row[3],
                w0 = widths[0],
                w1 = widths[1],
                w2 = widths[2],
            )
            .trim_end()
            .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn health(report: &Value) -> String {
    let mut lines = vec![format!(
        "Oga {} is running (build {}).",
        text(report, "version"),
        text(report, "build")
    )];
    if report["stale"] == json!(true) {
        lines.push(format!(
            "It is older than the code on disk. {}",
            text(report, "hint")
        ));
    }
    lines.join("\n")
}

fn worktree_removed(value: &Value) -> String {
    let entries = match value.get("results").and_then(Value::as_array) {
        Some(results) if results.is_empty() => {
            return format!(
                "{} has no settled checkouts to remove.",
                text(value, "project")
            );
        }
        Some(results) => results.iter().collect::<Vec<_>>(),
        None => vec![value],
    };
    let lines = entries
        .into_iter()
        .map(|entry| {
            let id = text(entry, "taskId");
            if entry.get("skipped").is_some() {
                return format!("Kept the checkout of {id}: {}", text(entry, "reason"));
            }
            let branch = match text(entry, "branchReason") {
                "" => format!("branch {}", text(entry, "branch").replace('_', " ")),
                reason => format!(
                    "branch {} ({reason})",
                    text(entry, "branch").replace('_', " ")
                ),
            };
            format!(
                "Checkout of {id} {}; {branch}",
                text(entry, "checkout").replace('_', " ")
            )
        })
        .collect();
    with_next(lines, value)
}

/// Cancel, archive and restore: one line per task.
fn batch(command: &ToolCommand, args: &Map<String, Value>, value: &Value) -> String {
    let restoring = args.get("archived") == Some(&json!(false));
    let (done, verb) = match command.tool {
        "cancel" => ("Cancelled", "cancel"),
        _ if restoring => ("Restored", "restore"),
        _ => ("Archived", "archive"),
    };
    let entries = match value {
        Value::Array(entries) => entries.iter().collect::<Vec<_>>(),
        one => vec![one],
    };
    let single = entries.len() == 1;
    let mut lines = Vec::new();
    for entry in &entries {
        let id = text(entry, "id");
        if let Some(error) = entry.get("error").and_then(Value::as_str) {
            lines.push(format!("Couldn't {verb} {id}: {error}"));
            continue;
        }
        let mut details = Vec::new();
        if let Some(checkout) = entry.get("checkout").and_then(Value::as_str) {
            details.push(format!("checkout {checkout}"));
        }
        if let Some(branch) = entry.get("branchOutcome").and_then(Value::as_str) {
            let branch = branch.replace('_', " ");
            details.push(match entry.get("branchReason").and_then(Value::as_str) {
                Some(reason) => format!("branch {branch} ({reason})"),
                None => format!("branch {branch}"),
            });
        }
        let details = if details.is_empty() {
            String::new()
        } else {
            format!(" ({})", details.join(", "))
        };
        lines.push(format!("{done} {id} {}{details}", task_title(entry)));
    }
    if single {
        return with_next(lines, entries[0]);
    }
    lines.join("\n")
}

/// Reply, steer, resume, handoff, edit and complete: what changed, then
/// what to do next.
fn changed(tool: &str, args: &Map<String, Value>, task: &Value) -> String {
    let id = text(task, "id");
    let title = task_title(task);
    let state = text(task, "state");
    let first = match tool {
        "reply" => format!("Answered {id} {title}"),
        "steer" => format!("Told {id} {title}"),
        "resume" if args.get("queue") == Some(&json!("add")) => {
            format!("Queued an instruction for {id} {title}")
        }
        "resume" if args.get("queue") == Some(&json!("clear")) => {
            format!("Cleared the queue of {id} {title}")
        }
        "resume" if state == "pending" => format!("Scheduled {id} {title}"),
        "resume" => format!("Resumed {id} {title}"),
        "handoff" => format!(
            "Moved {id} {title} to {} on {}",
            text(task, "profileId"),
            text(task, "model")
        ),
        "edit" if args.get("rearm") == Some(&json!(true)) => format!("Rearmed {id} {title}"),
        "edit" if args.get("rearm") == Some(&json!(false)) => {
            format!("Dropped the rearm on {id} {title}")
        }
        "edit" => format!(
            "Changed {id} {title} on {} with {}",
            text(task, "profileId"),
            text(task, "model")
        ),
        "complete" => format!("Completed {id} {title}"),
        _ => format!("{id} {title}"),
    };
    let mut lines = vec![first, format!("It is {}.", state.replace('_', " "))];
    let note = text(task, "note");
    if !note.is_empty() {
        lines.push(note.to_owned());
    }
    with_next(lines, task)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Options the CLI leaves out on purpose: the tool ignores or refuses them.
    const NOT_ON_THE_CLI: &[(&str, &str)] = &[("delegate", "preference"), ("steer", "model")];

    fn schemas() -> Vec<(String, Map<String, Value>)> {
        oga_mcp::tool_definitions()
            .into_iter()
            .map(|tool| {
                let name = tool["name"].as_str().expect("tool name").to_owned();
                let properties = tool["inputSchema"]["properties"]
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                (name, properties)
            })
            .collect()
    }

    fn commands_for(tool: &str) -> Vec<&'static ToolCommand> {
        TOOL_COMMANDS
            .iter()
            .filter(|command| command.tool == tool)
            .collect()
    }

    fn root(arg: &str) -> &str {
        arg.split('.').next().unwrap_or(arg)
    }

    /// Bug caught: a new MCP tool ships with no `oga` command, so people and
    /// agents in a terminal cannot do what MCP callers can.
    #[test]
    fn every_mcp_tool_has_a_cli_command() {
        let missing = schemas()
            .into_iter()
            .filter(|(tool, _)| commands_for(tool).is_empty())
            .map(|(tool, _)| tool)
            .collect::<Vec<_>>();
        assert!(
            missing.is_empty(),
            "MCP tools with no CLI command: {missing:?}"
        );
    }

    /// Bug caught: an option added to an MCP tool never reaches its command,
    /// or a command sends an argument the tool does not take.
    #[test]
    fn every_tool_option_has_a_flag_and_every_flag_a_tool_option() {
        let mut problems = Vec::new();
        for (tool, properties) in schemas() {
            let commands = commands_for(&tool);
            let sent = commands
                .iter()
                .flat_map(|command| {
                    let flags = command.flags.iter().map(|flag| root(flag.arg));
                    let fixed = command.fixed.iter().map(|(arg, _)| root(arg));
                    flags.chain(fixed).collect::<Vec<_>>()
                })
                .collect::<Vec<_>>();
            for property in properties.keys() {
                let skipped = NOT_ON_THE_CLI.contains(&(tool.as_str(), property.as_str()));
                if !skipped && !sent.contains(&property.as_str()) {
                    problems.push(format!("{tool}.{property} has no flag"));
                }
            }
            for arg in &sent {
                if !properties.contains_key(*arg) {
                    problems.push(format!("{tool} gets {arg}, which it does not take"));
                }
            }
        }
        assert!(problems.is_empty(), "{problems:#?}");
    }

    /// Bug caught: `oga help` leaves a command out, so nobody finds it.
    #[test]
    fn help_lists_every_command() {
        let help = crate::help_text();
        for command in TOOL_COMMANDS {
            assert!(
                help.contains(&format!("\n  {}", command.name())),
                "oga help does not list {}",
                command.name()
            );
        }
    }

    /// Bug caught: `memory` parses its own flags, so one can vanish from its
    /// help while the table still claims it.
    #[test]
    fn own_commands_document_every_flag() {
        for command in TOOL_COMMANDS.iter().filter(|c| c.runner == Runner::Own) {
            let help = match command.tool {
                "memory" => crate::memory::USAGE.to_owned(),
                _ => usage(command),
            };
            let options = command
                .flags
                .iter()
                .filter(|flag| !matches!(flag.input, Input::Operand { .. }));
            for flag in options {
                let name = flag.names[0];
                assert!(
                    help.contains(name),
                    "oga {} --help leaves out {name}",
                    command.name()
                );
            }
        }
    }

    /// Bug caught: `--worktree` given after `--from` throws the worktree
    /// options away and runs from HEAD on the default branch.
    #[test]
    fn worktree_switch_keeps_the_options_given_before_it() {
        let (delegate, _) = find(&["delegate".into()]).expect("delegate");
        let words = ["--from", "main", "--worktree", "fix it"].map(String::from);
        let call = parse(delegate, &words).expect("parsed");
        assert_eq!(call.args["worktree"], json!({ "from": "main" }));
    }
}
