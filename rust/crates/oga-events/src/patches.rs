//! The files an agent reports it changed, each with the patch of that change.

use std::collections::BTreeMap;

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
    /// The files `payload` reports a patch for, one entry per path. `None`
    /// unless every one of them has its patch.
    pub(crate) fn of(payload: &BTreeMap<String, Value>) -> Option<Self> {
        let files = payload
            .get("rawOutput")?
            .pointer("/metadata/files")?
            .as_array()?;
        let mut patched = Self::default();
        for file in files {
            let (path, _) = patched_file(file)?;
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

fn patched_file(file: &Value) -> Option<(&str, &str)> {
    let path = file["file"].as_str()?;
    let patch = file["patch"].as_str().filter(|patch| !patch.is_empty())?;
    Some((path, patch))
}

/// Leaves each change in the payload once. An agent that reports patches also
/// sends the same edits as whole files, which read as edits of their own.
pub(crate) fn keep_only_patches(event: &mut TaskEvent) {
    if PatchedFiles::of(&event.payload).is_none() {
        return;
    }
    if let Some(Value::Array(blocks)) = event.payload.get_mut("content") {
        blocks.retain(|block| block["type"] != "diff");
    }
    if let Some(Value::Array(files)) = event
        .payload
        .get_mut("rawOutput")
        .and_then(|output| output.pointer_mut("/metadata/files"))
    {
        *files = one_per_path(std::mem::take(files));
    }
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
    let patches = [&known["patch"], &file["patch"]].map(|patch| patch.as_str().unwrap_or_default());
    known.insert("patch".into(), patches.join("\n").into());
    for lines in ["additions", "deletions"] {
        let both = known.get(lines).and_then(Value::as_u64).unwrap_or_default()
            + file[lines].as_u64().unwrap_or_default();
        known.insert(lines.into(), both.into());
    }
}
