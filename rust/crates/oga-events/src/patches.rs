//! The files an agent reports it changed, each with the patch of that change.

use std::{collections::BTreeMap, path::Path};

use oga_domain::TaskEvent;
use serde_json::{Map, Value};

/// How many lines a call changed, over how many files.
#[derive(Default)]
pub(crate) struct PatchedFiles {
    pub(crate) paths: Vec<String>,
    added: u64,
    removed: u64,
}

impl PatchedFiles {
    /// The files `payload` reports as changed, one entry per path. `None`
    /// unless at least one of them has its patch.
    pub(crate) fn of(payload: &BTreeMap<String, Value>) -> Option<Self> {
        let files = reported_files(payload)?;
        if !files.iter().any(has_patch) {
            return None;
        }
        let mut patched = Self::default();
        for file in files {
            let Some(path) = file["file"].as_str() else {
                continue;
            };
            if !patched.paths.iter().any(|known| known == path) {
                patched.paths.push(path.to_owned());
            }
            patched.added += file["additions"].as_u64().unwrap_or_default();
            patched.removed += file["deletions"].as_u64().unwrap_or_default();
        }
        (!patched.paths.is_empty()).then_some(patched)
    }

    pub(crate) fn size(&self) -> Option<String> {
        (self.added + self.removed > 0).then(|| format!("+{} −{}", self.added, self.removed))
    }
}

fn reported_files(payload: &BTreeMap<String, Value>) -> Option<&Vec<Value>> {
    payload
        .get("rawOutput")?
        .pointer("/metadata/files")?
        .as_array()
}

fn has_patch(file: &Value) -> bool {
    file["patch"]
        .as_str()
        .is_some_and(|patch| !patch.is_empty())
}

/// Leaves each change in the payload once. An agent that reports patches also
/// sends the same edits as whole files, which read as edits of their own.
pub(crate) fn keep_only_patches(event: &mut TaskEvent, cwd: Option<&Path>) {
    let patched: Vec<String> = reported_files(&event.payload)
        .into_iter()
        .flatten()
        .filter(|file| has_patch(file))
        .filter_map(|file| file["file"].as_str().map(str::to_owned))
        .collect();
    if patched.is_empty() {
        return;
    }
    if let Some(Value::Array(blocks)) = event.payload.get_mut("content") {
        blocks.retain(|block| {
            let path = block["path"].as_str().unwrap_or_default();
            block["type"] != "diff" || !patched.iter().any(|file| is_same_file(path, file, cwd))
        });
    }
    if let Some(Value::Array(files)) = event
        .payload
        .get_mut("rawOutput")
        .and_then(|output| output.pointer_mut("/metadata/files"))
    {
        *files = one_per_path(std::mem::take(files));
    }
}

/// Whole files come with their full path, and patches from the project: the
/// task's folder, or the repository that folder is in.
fn is_same_file(full: &str, file: &str, cwd: Option<&Path>) -> bool {
    full == file
        || cwd
            .into_iter()
            .flat_map(Path::ancestors)
            .any(|project| project.join(file) == Path::new(full))
}

fn one_per_path(files: Vec<Value>) -> Vec<Value> {
    let mut kept: Vec<Value> = Vec::with_capacity(files.len());
    for file in files {
        match kept.iter_mut().find(|known| known["file"] == file["file"]) {
            Some(Value::Object(known)) => add_patch(known, &file),
            _ => kept.push(file),
        }
    }
    kept
}

fn add_patch(known: &mut Map<String, Value>, file: &Value) {
    let patches = [known.get("patch"), file.get("patch")]
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|patch| !patch.is_empty())
        .collect::<Vec<_>>();
    if !patches.is_empty() {
        known.insert("patch".into(), patches.join("\n").into());
    }
    for lines in ["additions", "deletions"] {
        let both = known.get(lines).and_then(Value::as_u64).unwrap_or_default()
            + file[lines].as_u64().unwrap_or_default();
        known.insert(lines.into(), both.into());
    }
}
