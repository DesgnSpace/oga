use std::{env, path::PathBuf};

use oga_domain::MemoryAction;
use oga_service::memory::{Memory, MemoryResult, ScopedMemory};
use oga_store::Store;

use crate::{CliError, CliResult, database_path};

pub const USAGE: &str = "Usage: oga memory list
       oga memory get <key>
       oga memory set <key> <value> [--expected-version N]
       oga memory remove <key> [--expected-version N]

  --cwd <dir>   Use this project. Defaults to the current directory.
  --global      Use only facts that apply in every project.
  --json        Print machine-readable results.

List includes global facts unless the project has the same key.
Get, set and remove target one scope. Pass the version you read to
avoid overwriting or removing a newer value. Keep secrets out of memory.";

pub fn run(args: &[String]) -> CliResult<i32> {
    let json = args
        .iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "--json");
    let result = match execute(args) {
        Ok(result) => result,
        Err(error) if json => {
            eprintln!("{}", serde_json::json!({"error":error.to_string()}));
            return Ok(2);
        }
        Err(error) => return Err(error),
    };
    if json {
        println!("{}", serde_json::to_string(&result)?);
    } else {
        match &result {
            MemoryResult::List(rows) => table(rows),
            MemoryResult::Entry(Some(row)) => table(std::slice::from_ref(row)),
            MemoryResult::Removed { removed: true } => println!("Memory removed."),
            _ => println!("No memory with that key in this scope."),
        }
    }
    Ok(i32::from(matches!(
        result,
        MemoryResult::Entry(None) | MemoryResult::Removed { removed: false }
    )))
}

fn execute(args: &[String]) -> CliResult<MemoryResult> {
    let mut global = false;
    let mut cwd = None;
    let mut expected_version = None;
    let mut words = Vec::new();
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--global" => global = true,
            "--json" => (),
            "--cwd" => {
                cwd = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| CliError::new("--cwd needs a directory"))?,
                ))
            }
            "--expected-version" => {
                let number = args
                    .next()
                    .unwrap_or_default()
                    .parse::<u64>()
                    .map_err(|_| CliError::new("--expected-version needs a nonnegative integer"))?;
                expected_version = Some(number);
            }
            "--" => {
                words.extend(args);
                break;
            }
            flag if flag.starts_with('-') => {
                return Err(CliError::new(format!(
                    "Unknown memory option {flag}\n{USAGE}"
                )));
            }
            word => words.push(word),
        }
    }
    if global && cwd.is_some() {
        return Err(CliError::new("Choose either --global or --cwd."));
    }
    let action = match words.as_slice() {
        ["list"] if expected_version.is_none() => MemoryAction::List,
        ["get", key] if expected_version.is_none() => MemoryAction::Get { key: (*key).into() },
        ["set", key, value] => MemoryAction::Set {
            key: (*key).into(),
            value: (*value).into(),
            expected_version,
        },
        ["remove", key] => MemoryAction::Remove {
            key: (*key).into(),
            expected_version,
        },
        _ => return Err(CliError::new(USAGE)),
    };
    let store = Store::open_writable(database_path())?;
    if global {
        return Ok(Memory::global(&store).run(action)?);
    }
    let path = match cwd {
        Some(path) => path.canonicalize(),
        None => env::current_dir(),
    }
    .map_err(|error| CliError::new(format!("Cannot open project directory: {error}")))?;
    if !path.is_dir() {
        return Err(CliError::new("--cwd needs a directory"));
    }
    Ok(Memory::project(&store, &path.to_string_lossy())?.run(action)?)
}

fn table(rows: &[ScopedMemory]) {
    if rows.is_empty() {
        println!("No memories yet.");
        return;
    }
    let width = rows
        .iter()
        .map(|row| cell(&row.entry.key).chars().count())
        .max()
        .unwrap_or_default()
        .max(3);
    println!("{:<7}  {:width$}  {:>7}  VALUE", "SCOPE", "KEY", "VERSION");
    for row in rows {
        let entry = &row.entry;
        println!(
            "{:<7}  {:width$}  {:>7}  {}",
            row.scope,
            cell(&entry.key),
            entry.version,
            cell(&entry.value)
        );
    }
}

fn cell(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}
