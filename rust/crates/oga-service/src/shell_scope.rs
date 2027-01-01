//! Resolve reported shell paths only when the whole command has a known cwd.

use std::path::{Component, Path, PathBuf};

use tree_sitter::{Node, Parser};

struct PathUse {
    from_start: PathBuf,
    from_command: PathBuf,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct State {
    directory: PathBuf,
    success: bool,
}

/// Unmatched locations can come from the provider's own check and must stay.
pub(crate) fn locations(cwd: &Path, command: &str, reported: &[PathBuf]) -> Option<Vec<PathBuf>> {
    if command.len() > 32_768 {
        return None;
    }
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_bash::LANGUAGE.into())
        .ok()?;
    let tree = parser.parse(command, None)?;
    if tree.root_node().has_error() || tree.root_node().descendant_count() > 512 {
        return None;
    }
    let mut paths = Vec::new();
    visit(
        tree.root_node(),
        command,
        cwd,
        vec![State {
            directory: cwd.to_path_buf(),
            success: true,
        }],
        &mut paths,
    )?;
    let mut resolved = Vec::new();
    for path in reported {
        let path = normalize(&cwd.join(path))?;
        if !paths.iter().any(|used| used.from_start == path) {
            resolved.push(path);
        }
    }
    resolved.extend(paths.into_iter().map(|used| used.from_command));
    resolved.sort();
    resolved.dedup();
    Some(resolved)
}

fn visit(
    node: Node<'_>,
    source: &str,
    start: &Path,
    mut states: Vec<State>,
    paths: &mut Vec<PathUse>,
) -> Option<Vec<State>> {
    let mut result = match node.kind() {
        "program" => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                match child.kind() {
                    ";" => {}
                    _ if child.is_named() => states = visit(child, source, start, states, paths)?,
                    _ => return None,
                }
            }
            Some(states)
        }
        "list" => conditional(node, source, start, states, paths),
        "redirected_statement" => {
            let body = node.child_by_field_name("body")?;
            // The parser hangs `a && b >file` on the list; the shell redirects `b`.
            let redirected = match body.kind() {
                "list" => body.named_child(1)?,
                _ => body,
            };
            if redirected.kind() != "command"
                || matches!(command_name(redirected, source)?, "cd" | "true")
            {
                return None;
            }
            let mut cursor = node.walk();
            for redirect in node.children_by_field_name("redirect", &mut cursor) {
                if redirect.kind() != "file_redirect" || !discards(redirect, source) {
                    return None;
                }
            }
            visit(body, source, start, states, paths)
        }
        "command" => run_command(node, source, start, states, paths),
        _ => None,
    }?;
    result.sort();
    result.dedup();
    (result.len() <= 64).then_some(result)
}

/// Whether a redirect goes to `/dev/null` and nothing follows it. The parser
/// counts the words after it as destinations; the shell gives them to the command.
fn discards(redirect: Node<'_>, source: &str) -> bool {
    let mut cursor = redirect.walk();
    let mut destinations = redirect.children_by_field_name("destination", &mut cursor);
    let to_null = destinations
        .next()
        .and_then(|destination| literal(destination, source))
        .is_some_and(|path| path == "/dev/null");
    to_null && destinations.next().is_none()
}

fn conditional(
    node: Node<'_>,
    source: &str,
    start: &Path,
    states: Vec<State>,
    paths: &mut Vec<PathUse>,
) -> Option<Vec<State>> {
    let left = node.named_child(0)?;
    let right = node.named_child(1)?;
    let operator = source.get(left.end_byte()..right.start_byte())?.trim();
    let mut result = Vec::new();
    for state in visit(left, source, start, states, paths)? {
        let run = match operator {
            "&&" => state.success,
            "||" => !state.success,
            _ => return None,
        };
        if run {
            result.extend(visit(right, source, start, vec![state], paths)?);
        } else {
            result.push(state);
        }
    }
    Some(result)
}

fn run_command(
    node: Node<'_>,
    source: &str,
    start: &Path,
    states: Vec<State>,
    paths: &mut Vec<PathUse>,
) -> Option<Vec<State>> {
    let name = command_name(node, source)?;
    let mut cursor = node.walk();
    let arguments = node
        .children_by_field_name("argument", &mut cursor)
        .map(|argument| literal(argument, source))
        .collect::<Option<Vec<_>>>()?;
    let mut cursor = node.walk();
    if node.named_children(&mut cursor).any(|child| {
        !matches!(
            child.kind(),
            "command_name" | "word" | "raw_string" | "string"
        )
    }) {
        return None;
    }
    if name == "cd" {
        let [target] = arguments.as_slice() else {
            return None;
        };
        return change_directory(start, states, target, paths);
    }
    // A command that can mutate a later cd target makes the folder uncertain.
    let operands = match name {
        "ls" | "cat" | "head" | "tail" | "wc" | "pwd" | "true" | "false" => arguments.as_slice(),
        "grep" | "rg" => searched_files(&arguments, &states)?,
        "sed" => printed_files(&arguments)?,
        _ => return None,
    };
    // Options can hide paths that collide with another operand's stale location.
    if operands.iter().any(|operand| operand.starts_with('-')) {
        return None;
    }
    let mut outcomes = Vec::new();
    for state in states {
        for operand in operands {
            record(start, &state.directory, operand, paths)?;
        }
        for success in [true, false] {
            if (name == "true" && !success) || (name == "false" && success) {
                continue;
            }
            outcomes.push(State {
                directory: state.directory.clone(),
                success,
            });
        }
    }
    Some(outcomes)
}

/// The files in `[-n] PATTERN FILE...`. Other options can read a file or run a
/// program, and a folder, or no file at all, searches files nobody named.
fn searched_files<'a, 'source>(
    arguments: &'a [&'source str],
    states: &[State],
) -> Option<&'a [&'source str]> {
    let (pattern, files) = match arguments {
        ["-n", rest @ ..] => rest,
        all => all,
    }
    .split_first()?;
    if pattern.starts_with('-') || files.is_empty() {
        return None;
    }
    for state in states {
        for file in files {
            match std::fs::metadata(state.directory.join(file)) {
                Ok(metadata) if metadata.is_file() => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                _ => return None,
            }
        }
    }
    Some(files)
}

/// The files in `sed -n SCRIPT FILE...` when SCRIPT only prints lines. Any
/// other option or script can write files, run a program or read a script.
fn printed_files<'a, 'source>(arguments: &'a [&'source str]) -> Option<&'a [&'source str]> {
    match arguments {
        ["-n", script, files @ ..] if prints_lines(script) && !files.is_empty() => Some(files),
        _ => None,
    }
}

/// `Np`, `N,Mp` or `N,$p`.
fn prints_lines(script: &str) -> bool {
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let Some(lines) = script.strip_suffix('p') else {
        return false;
    };
    match lines.split_once(',') {
        Some((first, last)) => is_number(first) && (last == "$" || is_number(last)),
        None => is_number(lines),
    }
}

fn change_directory(
    start: &Path,
    mut states: Vec<State>,
    target: &str,
    paths: &mut Vec<PathUse>,
) -> Option<Vec<State>> {
    if target.is_empty() || target.starts_with('-') {
        return None;
    }
    // CDPATH also applies to names with slashes, such as src/components.
    let explicit = Path::new(target).is_absolute()
        || target.starts_with("./")
        || target.starts_with("../")
        || matches!(target, "." | "..");
    if !explicit {
        return None;
    }
    for state in &mut states {
        let directory = normalize(&state.directory.join(target))?;
        record(start, &state.directory, target, paths)?;
        match std::fs::metadata(directory.join(".")) {
            Ok(metadata) if metadata.is_dir() => {
                state.directory = directory;
                state.success = true;
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                state.success = false;
            }
            _ => return None,
        }
    }
    Some(states)
}

fn command_name<'a>(command: Node<'_>, source: &'a str) -> Option<&'a str> {
    literal(command.child_by_field_name("name")?.named_child(0)?, source)
}

fn literal<'a>(node: Node<'_>, source: &'a str) -> Option<&'a str> {
    let text = source.get(node.byte_range())?;
    match node.kind() {
        "raw_string" => text.strip_prefix('\'')?.strip_suffix('\''),
        "string" if !text.contains(['$', '`', '\\']) => text.strip_prefix('"')?.strip_suffix('"'),
        // zsh reads `=name` as the path of that program.
        "word"
            if !text.starts_with('=')
                && !text.contains(['$', '`', '\\', '~', '*', '?', '[', '{']) =>
        {
            Some(text)
        }
        _ => None,
    }
}

fn record(start: &Path, directory: &Path, operand: &str, paths: &mut Vec<PathUse>) -> Option<()> {
    paths.push(PathUse {
        from_start: normalize(&start.join(operand))?,
        from_command: physical_path(&directory.join(operand))?,
    });
    Some(())
}

/// Resolve symlinks in the existing prefix, including when the final file does
/// not exist. Kernel path traversal happens before lexical `..` removal.
fn physical_path(path: &Path) -> Option<PathBuf> {
    let mut prefix = path;
    let mut missing = Vec::new();
    loop {
        match std::fs::canonicalize(prefix) {
            Ok(mut real) => {
                for part in missing.iter().rev() {
                    real.push(part);
                }
                return normalize(&real);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing.push(prefix.file_name()?);
                prefix = prefix.parent()?;
            }
            Err(_) => return None,
        }
    }
}

pub(crate) fn normalize(path: &Path) -> Option<PathBuf> {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normal.pop() {
                    return None;
                }
            }
            other => normal.push(other),
        }
    }
    Some(normal)
}
