use std::collections::BTreeMap;

use oga_domain::{MemoryAction, MemoryEntry};
use oga_store::{Store, StoreError};
use serde::Serialize;

use crate::lifecycle::now_iso;

#[derive(Debug, Serialize)]
pub struct ScopedMemory {
    pub scope: &'static str,
    #[serde(flatten)]
    pub entry: MemoryEntry,
}

impl From<MemoryEntry> for ScopedMemory {
    fn from(entry: MemoryEntry) -> Self {
        Self {
            scope: entry.scope(),
            entry,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum MemoryResult {
    List(Vec<ScopedMemory>),
    Entry(Option<ScopedMemory>),
    Removed { removed: bool },
}

pub struct Memory<'a> {
    store: &'a Store,
    cwd: &'a str,
}

impl<'a> Memory<'a> {
    pub fn global(store: &'a Store) -> Self {
        // An empty directory cannot match an absolute project path.
        Self { store, cwd: "" }
    }

    pub fn project(store: &'a Store, cwd: &'a str) -> Result<Self, StoreError> {
        if cwd.trim().is_empty() {
            return Err(StoreError::Refusal("cwd is required".into()));
        }
        Ok(Self { store, cwd })
    }

    pub fn effective(&self, supplied: Vec<MemoryEntry>) -> Result<Vec<MemoryEntry>, StoreError> {
        let repo = self.store.repositories().memories();
        let global = repo.list("")?;
        if self.cwd.is_empty() {
            return Ok(global);
        }
        let project = if supplied.is_empty() {
            repo.list(self.cwd)?
        } else {
            supplied
        };
        let mut entries = BTreeMap::new();
        for entry in global.into_iter().chain(project) {
            entries.insert(entry.key.clone(), entry);
        }
        Ok(entries.into_values().collect())
    }

    pub fn run(&self, action: MemoryAction) -> Result<MemoryResult, StoreError> {
        let repo = self.store.repositories().memories();
        match action {
            MemoryAction::List => Ok(MemoryResult::List(
                self.effective(Vec::new())?
                    .into_iter()
                    .map(Into::into)
                    .collect(),
            )),
            MemoryAction::Get { key } => {
                let key = memory_key(&key)?;
                let entry = repo.get(self.cwd, key)?;
                Ok(MemoryResult::Entry(entry.map(Into::into)))
            }
            MemoryAction::Set {
                key,
                value,
                expected_version,
            } => {
                let key = memory_key(&key)?;
                let value = value.trim();
                if value.is_empty() {
                    return Err(StoreError::Refusal("memory value must not be empty".into()));
                }
                let now = now_iso();
                let entry = MemoryEntry {
                    cwd: self.cwd.to_owned(),
                    key: key.into(),
                    value: value.into(),
                    version: 1,
                    created_at: now.clone(),
                    updated_at: now,
                };
                let saved = repo.upsert(&entry, expected_version)?;
                Ok(MemoryResult::Entry(Some(saved.into())))
            }
            MemoryAction::Remove {
                key,
                expected_version,
            } => {
                let removed = repo.remove(self.cwd, memory_key(&key)?, expected_version)?;
                Ok(MemoryResult::Removed { removed })
            }
        }
    }
}

fn memory_key(key: &str) -> Result<&str, StoreError> {
    let key = key.trim();
    if key.is_empty() {
        return Err(StoreError::Refusal("memory key is required".into()));
    }
    Ok(key)
}
