//! Building the index, keeping it in step with disk, and answering from it.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;

use oga_domain::Task;
use oga_store::{Store, StoreError};
use rayon::iter::Either;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::query::{
    self, CANDIDATE_POOL, DEFAULT_CODE, DEFAULT_LIMIT, Ranking, Scored, TermWeights,
};
use crate::routes::{self, MAX_HINTS_CHARS, RouteMove, RouteRecord};
use crate::store::{self as index_store, FileUpdate, INDEX_SCHEME, SymbolRow};
use crate::symbols::extract_symbols;
use crate::text::{fts_query, identifier_tokens, name_key, prompt_terms};
use crate::walk::{self, WalkFile};

/// The most files one project contributes. Past this the walk reports itself
/// partial rather than silently indexing half a tree.
const MAX_BUILD_FILES: usize = 20_000;
/// Files past this size are generated, minified, or data. Either way their
/// symbols are not what anyone is looking for.
const MAX_FILE_BYTES: u64 = 512 * 1024;
const MAX_SYMBOLS_PER_CWD: usize = 200_000;
/// How many routes one save takes. A worker saves once per run, so this
/// covers every file a large task touched.
const MAX_LEARNED_ROUTES: usize = 64;
const MAX_FILE_BODY_LINES: usize = 120;
/// How many files one written-out path may resolve to before the answer is
/// the list rather than the file.
const DIRECT_MATCHES: usize = 5;
const DIGEST_CHARS: usize = 16;
/// How long an answer's summary text may run before it is trimmed with `…`.
const MAX_SUMMARY_CHARS: usize = 90;

#[derive(Debug, Error)]
pub enum ContextError {
    #[error("store error: {0}")]
    Store(#[from] StoreError),
    #[error("invalid context request: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Copy)]
pub struct BuildOptions {
    pub max_files: usize,
    pub max_symbols: usize,
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            max_files: MAX_BUILD_FILES,
            max_symbols: MAX_SYMBOLS_PER_CWD,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildResult {
    pub partial: bool,
    pub file_count: usize,
    pub symbol_count: usize,
    pub routes_confirmed: usize,
    pub routes_dropped: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcileResult {
    pub partial: bool,
    pub changed: bool,
    pub file_count: usize,
    pub symbol_count: usize,
    pub refreshed: usize,
    pub moved: usize,
    pub removed: usize,
    pub routes_confirmed: usize,
    pub routes_dropped: usize,
    pub route_moves: Vec<RouteMove>,
}

/// Lookups read the checkout's own symbol index because each branch may differ.
/// Learned routes stay with the origin because project vocabulary is not branch-specific.
#[derive(Debug, Clone, Default)]
pub struct ContextTarget {
    pub cwd: PathBuf,
    pub source_cwd: Option<PathBuf>,
    pub scope: oga_domain::TaskScope,
}

impl ContextTarget {
    pub fn new(cwd: impl Into<PathBuf>, scope: oga_domain::TaskScope) -> Self {
        Self {
            cwd: folder(cwd),
            source_cwd: None,
            scope,
        }
    }

    pub fn worktree(
        cwd: impl Into<PathBuf>,
        origin: impl Into<PathBuf>,
        scope: oga_domain::TaskScope,
    ) -> Self {
        Self {
            cwd: folder(cwd),
            source_cwd: Some(folder(origin)),
            scope,
        }
    }

    fn routes_cwd(&self) -> &Path {
        self.source_cwd.as_deref().unwrap_or(&self.cwd)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionCandidate {
    pub path: String,
    pub line: u64,
    pub symbol: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// What a caller asked for beyond the question itself. Every field left unset
/// falls back to what an ordinary lookup should do, so asking for nothing in
/// particular still answers with source someone can read.
#[derive(Debug, Clone, Default)]
pub struct QuestionOptions {
    /// How many answers to return. Unset means [`DEFAULT_LIMIT`].
    pub limit: Option<usize>,
    /// Whether each answer carries the source it points at. Unset means it
    /// does; `Some(false)` is a caller who wants anchors alone.
    pub code: Option<bool>,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ContextResult {
    pub markdown: String,
    pub candidates: Vec<QuestionCandidate>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearnRouteProposal {
    pub hints: Vec<String>,
    pub path: String,
    pub symbol: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearnRouteRejection {
    pub index: usize,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearnRoutesResult {
    pub accepted: usize,
    pub rejected: Vec<LearnRouteRejection>,
}

/// Bytes read from disk while answering one question, keyed by absolute
/// path, so a file named by several candidates is only read once.
type FileCache = RefCell<HashMap<PathBuf, Option<Rc<str>>>>;

fn read_cached(cache: &FileCache, path: &Path) -> Option<Rc<str>> {
    if let Some(hit) = cache.borrow().get(path) {
        return hit.clone();
    }
    let read = fs::read_to_string(path).ok().map(Rc::from);
    cache.borrow_mut().insert(path.to_owned(), read.clone());
    read
}

#[derive(Clone)]
pub struct ContextIndex<'a> {
    store: &'a Store,
}

impl<'a> ContextIndex<'a> {
    pub fn new(store: &'a Store) -> Self {
        Self { store }
    }

    /// Read every candidate file and write the whole index from scratch.
    pub fn build(
        &self,
        cwd: impl AsRef<Path>,
        options: BuildOptions,
    ) -> Result<BuildResult, ContextError> {
        let cwd = cwd.as_ref();
        let walk = walk::walk_files(cwd, options.max_files);
        let mut updates = parse_all(cwd, &walk.files, &HashMap::new()).0;
        let truncated = truncate_to_budget(&mut updates, options.max_symbols);
        let partial = walk.partial || truncated;
        let now = timestamp_now();
        index_store::replace_files(self.store, cwd, &updates, &now)?;
        let (file_count, symbol_count) = index_store::counts(self.store, cwd)?;
        index_store::save_index(self.store, cwd, partial, file_count, symbol_count, &now)?;
        let (routes_confirmed, routes_dropped, _) = follow_routes(self.store, cwd, &[], &now);
        Ok(BuildResult {
            partial,
            file_count,
            symbol_count,
            routes_confirmed,
            routes_dropped,
        })
    }

    /// Build the index the first time, and rebuild it whenever this binary
    /// writes a layout the stored one predates.
    pub fn ensure(&self, cwd: impl AsRef<Path>) -> Result<(), ContextError> {
        let cwd = cwd.as_ref();
        if self.unreadable(cwd)? {
            self.build(cwd, BuildOptions::default())?;
        }
        Ok(())
    }

    /// True when nothing is stored for `cwd`, what is stored was written to a
    /// layout this binary no longer reads, or its build never finished.
    fn unreadable(&self, cwd: &Path) -> Result<bool, ContextError> {
        Ok(index_store::index_row(self.store, cwd)?
            .is_none_or(|row| row.scheme != INDEX_SCHEME || row.state == "building"))
    }

    /// Drop a folder's index, written with or without a trailing slash.
    pub fn forget(&self, cwd: impl AsRef<Path>) -> Result<(), ContextError> {
        let cwd = cwd.as_ref().display().to_string();
        let cwd = cwd.trim_end_matches('/');
        for variant in [cwd.to_owned(), format!("{cwd}/")] {
            index_store::forget(self.store, Path::new(&variant))?;
        }
        Ok(())
    }

    /// Drop every index no lookup reads: of a folder that is gone or is not
    /// a repository's top folder, or written to a layout this binary no
    /// longer reads. Returns how many folders it dropped.
    pub fn prune(&self) -> Result<usize, ContextError> {
        let mut dropped = 0;
        for (cwd, scheme) in index_store::indexed_folders(self.store)? {
            let path = Path::new(&cwd);
            if scheme == Some(INDEX_SCHEME)
                && path.join(".git").exists()
                && folder(path).as_os_str() == path.as_os_str()
            {
                continue;
            }
            index_store::forget(self.store, Path::new(&cwd))?;
            dropped += 1;
        }
        Ok(dropped)
    }

    /// Start a checkout's first index from the index of the checkout it was
    /// cut from, so its first reconcile parses only the files that differ.
    /// Does nothing when `cwd` already has an index or `origin` has none.
    pub fn seed(
        &self,
        cwd: impl AsRef<Path>,
        origin: impl AsRef<Path>,
    ) -> Result<(), ContextError> {
        let (cwd, origin) = (cwd.as_ref(), origin.as_ref());
        if !self.unreadable(cwd)? || self.unreadable(origin)? {
            return Ok(());
        }
        let partial =
            index_store::index_row(self.store, origin)?.is_some_and(|row| row.state == "partial");
        let now = timestamp_now();
        index_store::mark_building(self.store, cwd, &now)?;
        index_store::clear(self.store, cwd)?;
        index_store::seed(self.store, cwd, origin, &now)?;
        let (file_count, symbol_count) = index_store::counts(self.store, cwd)?;
        index_store::save_index(self.store, cwd, partial, file_count, symbol_count, &now)?;
        Ok(())
    }

    /// Re-read only what changed on disk, and follow every saved route to
    /// wherever its target moved. An index written to a layout this binary no
    /// longer reads is rebuilt instead of merged into.
    pub fn reconcile(
        &self,
        cwd: impl AsRef<Path>,
        options: BuildOptions,
    ) -> Result<ReconcileResult, ContextError> {
        let cwd = cwd.as_ref();
        let known = index_store::file_rows(self.store, cwd)?;
        if known.is_empty() || self.unreadable(cwd)? {
            let built = self.build(cwd, options)?;
            return Ok(ReconcileResult {
                partial: built.partial,
                changed: built.file_count > 0,
                file_count: built.file_count,
                symbol_count: built.symbol_count,
                refreshed: built.file_count,
                moved: 0,
                removed: 0,
                routes_confirmed: built.routes_confirmed,
                routes_dropped: built.routes_dropped,
                route_moves: Vec::new(),
            });
        }
        let walk = walk::walk_files(cwd, options.max_files);
        let mut seen = HashSet::new();
        let mut candidates = Vec::new();
        for file in &walk.files {
            seen.insert(file.path.clone());
            let unchanged = known.get(&file.path).is_some_and(|known| {
                known.size == file.size
                    && known.mtime_ms == file.mtime_ms
                    && known.ctime_ms == file.ctime_ms
            });
            if !unchanged {
                candidates.push(file.clone());
            }
        }
        let (mut updates, touched) = parse_all(cwd, &candidates, &known);
        let vanished = known
            .keys()
            .filter(|path| !seen.contains(*path))
            .cloned()
            .collect::<Vec<_>>();
        let moved = detect_moves(&known, &updates, &vanished);
        let moved_to = moved.iter().map(|(_, to)| to).collect::<HashSet<_>>();
        let indexed = index_store::index_row(self.store, cwd)?.map_or(0, |row| row.symbol_count);
        let mut budget = options.max_symbols.saturating_sub(indexed);
        let before = updates.len();
        // Files the index already holds, or that moved, replace what they
        // held; only files new to the index draw on the symbol budget.
        updates.retain(|update| {
            if known.contains_key(&update.path) || moved_to.contains(&update.path) {
                return true;
            }
            let fits = update.symbols.len() <= budget;
            if fits {
                budget -= update.symbols.len();
            }
            fits
        });
        let partial = walk.partial || updates.len() < before;
        let moved_from = moved.iter().map(|(from, _)| from).collect::<HashSet<_>>();
        let removed = vanished
            .iter()
            .filter(|path| !moved_from.contains(*path))
            .cloned()
            .collect::<Vec<_>>();
        let changed = !updates.is_empty() || !removed.is_empty() || !moved.is_empty();
        let now = timestamp_now();
        for (from, to) in &moved {
            index_store::move_file(self.store, cwd, from, to)?;
        }
        index_store::merge_files(self.store, cwd, &updates, &removed, &now)?;
        index_store::touch_files(self.store, cwd, &touched, &now)?;
        // Routes resolve against the index alone, so an unchanged index
        // leaves every route where the last reconcile put it.
        let (confirmed, dropped, route_moves) = if changed {
            follow_routes(self.store, cwd, &moved, &now)
        } else {
            (0, 0, Vec::new())
        };
        let (file_count, symbol_count) = index_store::counts(self.store, cwd)?;
        if changed {
            index_store::save_index(self.store, cwd, partial, file_count, symbol_count, &now)?;
        }
        Ok(ReconcileResult {
            partial,
            changed,
            file_count,
            symbol_count,
            refreshed: updates.len(),
            moved: moved.len(),
            removed: removed.len(),
            routes_confirmed: confirmed,
            routes_dropped: dropped,
            route_moves,
        })
    }

    pub fn question(
        &self,
        target: &ContextTarget,
        question: &str,
    ) -> Result<ContextResult, ContextError> {
        self.question_with_options(target, question, QuestionOptions::default())
    }

    pub fn question_with_options(
        &self,
        target: &ContextTarget,
        question: &str,
        options: QuestionOptions,
    ) -> Result<ContextResult, ContextError> {
        self.ensure(&target.cwd)?;
        let paths = normalize_paths(&options.paths)?;
        let terms = prompt_terms(question);
        let limit = options.limit.unwrap_or(DEFAULT_LIMIT).max(1);
        let code = options.code.unwrap_or(DEFAULT_CODE);
        let ranked = self.rank(target, question, &terms, &paths, limit)?;
        let cache = FileCache::default();
        let mut reachable = self.reachable(target, &ranked, limit, &cache)?;
        if reachable.kept.is_empty() {
            let absent = terms
                .iter()
                .filter(|term| !ranked.iter().any(|hit| hit.matched.contains(term)))
                .cloned()
                .collect::<Vec<_>>();
            return Ok(miss(question, &absent, reachable.outside_scope, &paths));
        }
        let confident = query::is_confident(&reachable.kept, &terms);
        reachable.kept.truncate(limit);
        let candidates = reachable
            .kept
            .iter()
            .map(|candidate| QuestionCandidate {
                path: candidate.symbol.path.clone(),
                line: candidate.symbol.line.max(1),
                symbol: (!candidate.symbol.name.is_empty()).then(|| candidate.symbol.name.clone()),
                code: code.then(|| source_body(target, &candidate.symbol, &cache)),
            })
            .collect::<Vec<_>>();
        let mut lines = answer_lines(&candidates, &reachable.kept, &terms, confident, code);
        if reachable.outside_scope > 0 {
            lines.push(omitted(
                reachable.outside_scope,
                "outside this task's read scope",
            ));
        }
        if reachable.gone > 0 {
            lines.push(omitted(reachable.gone, "no longer on disk"));
        }
        Ok(ContextResult {
            markdown: lines.join("\n"),
            candidates,
        })
    }

    /// Keep candidates this task may read that remain on disk, plus one runner-up.
    /// Count scope and existence exclusions so confidence reflects only reachable hits.
    fn reachable(
        &self,
        target: &ContextTarget,
        ranked: &[Scored],
        limit: usize,
        cache: &FileCache,
    ) -> Result<Reachable, ContextError> {
        let limit = limit + 1;
        let mut reachable = Reachable::default();
        for candidate in ranked.iter().take(CANDIDATE_POOL) {
            if !scope_covers_path(&target.scope.read, &target.cwd, &candidate.symbol.path) {
                reachable.outside_scope += 1;
                continue;
            }
            let Some(symbol) = self.locate(target, &candidate.symbol, cache)? else {
                reachable.gone += 1;
                continue;
            };
            reachable.kept.push(Scored {
                symbol,
                ..candidate.clone()
            });
            if reachable.kept.len() == limit {
                break;
            }
        }
        Ok(reachable)
    }

    /// Save the routes a worker learned while running a task. Invalid
    /// proposals come back rejected without holding back the valid ones.
    pub fn learn_routes(
        &self,
        task: &Task,
        proposals: &[LearnRouteProposal],
    ) -> Result<LearnRoutesResult, ContextError> {
        if proposals.len() > MAX_LEARNED_ROUTES {
            return Ok(LearnRoutesResult {
                accepted: 0,
                rejected: vec![LearnRouteRejection {
                    index: MAX_LEARNED_ROUTES,
                    reason: format!(
                        "at most {MAX_LEARNED_ROUTES} routes are allowed in one call; \
                         pass only the {MAX_LEARNED_ROUTES} files a later search most needs"
                    ),
                }],
            });
        }
        let read_cwd = folder(&task.cwd);
        let routes_cwd = task
            .worktree
            .as_ref()
            .map_or_else(|| read_cwd.clone(), |worktree| folder(&worktree.origin_cwd));
        let scope = task
            .scope
            .read
            .iter()
            .chain(task.scope.write.iter())
            .cloned()
            .collect::<Vec<_>>();
        let commits = Some(task.created_at.as_str())
            .filter(|at| !at.is_empty())
            .and_then(|started_at| TaskCommits::read(&read_cwd, started_at));
        let mut prepared = Vec::new();
        let mut rejected = Vec::new();
        for (index, proposal) in proposals.iter().enumerate() {
            match self.prepare_route(proposal, &read_cwd, &scope, commits.as_ref()) {
                Ok(route) => prepared.push(route),
                Err(reason) => rejected.push(LearnRouteRejection { index, reason }),
            }
        }
        if prepared.is_empty() {
            return Ok(LearnRoutesResult {
                accepted: 0,
                rejected,
            });
        }
        let attempt = task.attempts.len() as i64 + 1;
        let records = prepared
            .iter()
            .map(|route| RouteRecord {
                aliases: &route.aliases,
                phrases: &route.phrases,
                path: &route.path,
                symbol: &route.symbol,
                source_digest: &route.digest,
                task_id: &task.id,
                attempt,
                profile_id: &task.profile_id,
                model: &task.model,
            })
            .collect::<Vec<_>>();
        routes::save(self.store, &routes_cwd, &records, &timestamp_now())?;
        Ok(LearnRoutesResult {
            accepted: prepared.len(),
            rejected,
        })
    }

    /// Save a route someone typed at `oga relearn`.
    pub fn learn_user_route(
        &self,
        cwd: impl AsRef<Path>,
        proposal: &LearnRouteProposal,
    ) -> Result<(), ContextError> {
        let cwd = cwd.as_ref();
        let route = self
            .prepare_route(proposal, cwd, &["**".to_owned()], None)
            .map_err(ContextError::Invalid)?;
        routes::save(
            self.store,
            cwd,
            &[RouteRecord {
                aliases: &route.aliases,
                phrases: &route.phrases,
                path: &route.path,
                symbol: &route.symbol,
                source_digest: &route.digest,
                task_id: "",
                attempt: 0,
                profile_id: "user",
                model: "",
            }],
            &timestamp_now(),
        )?;
        Ok(())
    }

    fn rank(
        &self,
        target: &ContextTarget,
        question: &str,
        terms: &[String],
        paths: &[String],
        limit: usize,
    ) -> Result<Vec<Scored>, ContextError> {
        let cwd = target.cwd.as_path();
        let direct = self.direct(target, question, paths)?;
        if !direct.is_empty() {
            return Ok(direct);
        }
        let total = index_store::index_row(self.store, cwd)?.map_or(0, |row| row.symbol_count);
        let weights = TermWeights::new(&index_store::term_hits(self.store, cwd, terms)?, total);
        let mut ranking = Ranking::default();
        for route in routes::matching(self.store, target.routes_cwd(), question, terms)? {
            if !route.exact && routes::overlap(&route, terms) == 0 {
                continue;
            }
            // A lookup only reads. A route naming code this checkout does not
            // carry resolves to nothing, and a reconcile marks it later.
            if let Some(symbol) = self.route_target(target, &route)?
                && path_matches(paths, &symbol.path)
            {
                ranking.add_route(&route, symbol, terms, &weights);
            }
        }
        let question_key = name_key(question);
        let mut keys = vec![question_key.clone()];
        keys.extend(terms.iter().cloned());
        keys.sort();
        keys.dedup();
        let path_filter = (!paths.is_empty()).then_some(paths);
        for symbol in index_store::symbols_by_name(self.store, cwd, &keys, path_filter)? {
            ranking.add_symbol(symbol, terms, &question_key, &weights, None);
        }
        let search = index_store::symbols_by_search(
            self.store,
            cwd,
            &fts_query(terms),
            CANDIDATE_POOL,
            path_filter,
        )?;
        for (symbol, rank) in search {
            ranking.add_symbol(symbol, terms, &question_key, &weights, Some(rank));
        }
        Ok(ranking.ranked(limit, &weights))
    }

    /// Resolve a route to a symbol row, or to the file when it names a whole file.
    /// A branch without the target returns nothing, never the other branch's location.
    fn route_target(
        &self,
        target: &ContextTarget,
        route: &routes::LearnedRoute,
    ) -> Result<Option<SymbolRow>, ContextError> {
        let cwd = target.cwd.as_path();
        match &route.symbol {
            Some(name) => {
                if let Some(symbol) = index_store::symbol_at(self.store, cwd, &route.path, name)? {
                    return Ok(Some(symbol));
                }
                Ok(self.checkout_symbol(target, &route.path, name))
            }
            None => Ok((index_store::file_exists(self.store, cwd, &route.path)?
                || target.cwd.join(&route.path).is_file())
            .then(|| file_anchor(&route.path))),
        }
    }

    /// A symbol read straight from the task's checkout, for a target the
    /// project's index does not hold.
    fn checkout_symbol(&self, target: &ContextTarget, path: &str, name: &str) -> Option<SymbolRow> {
        let source = fs::read_to_string(target.cwd.join(path)).ok()?;
        let found = extract_symbols(path, &source)?
            .symbols
            .into_iter()
            .find(|symbol| symbol.name == name)?;
        let found_name_key = name_key(&found.name);
        let found_tokens = identifier_tokens(&[&found.name, &found.qualified, path]);
        Some(SymbolRow {
            digest: symbol_digest(&source, &found.name, found.line, found.end_line),
            path: path.to_owned(),
            kind: found.kind,
            name: found.name,
            qualified: found.qualified,
            parent: found.parent,
            line: found.line,
            end_line: found.end_line,
            signature: found.signature,
            doc: found.doc,
            exported: found.exported,
            name_key: found_name_key,
            tokens: found_tokens,
        })
    }

    /// Answer a question that named a place with only that place; do not turn
    /// an explicit path into a search seed.
    fn direct(
        &self,
        target: &ContextTarget,
        question: &str,
        paths: &[String],
    ) -> Result<Vec<Scored>, ContextError> {
        let Some(named) = query::direct_target(question) else {
            return Ok(Vec::new());
        };
        let cwd = target.cwd.as_path();
        let direct_paths = index_store::files_by_path(self.store, cwd, named.path, DIRECT_MATCHES)?;
        let unique = direct_paths.len() == 1;
        let mut answers = Vec::new();
        for path in direct_paths {
            if !path_matches(paths, &path) {
                continue;
            }
            let anchor = match named.symbol {
                Some(name) => index_store::symbol_named(self.store, cwd, &path, name)?,
                None => Some(file_anchor(&path)),
            };
            // The file is still the answer when the symbol named with it is
            // not in there — just not something to be sure about.
            let sure = unique && anchor.is_some();
            answers.push(query::direct_hit(
                anchor.unwrap_or_else(|| file_anchor(&path)),
                sure,
            ));
        }
        Ok(answers)
    }

    /// Confirm a candidate still exists at its indexed place, re-reading changed files.
    /// Re-parse stale files so concurrent tree changes cannot quote obsolete lines.
    fn locate(
        &self,
        target: &ContextTarget,
        symbol: &SymbolRow,
        cache: &FileCache,
    ) -> Result<Option<SymbolRow>, ContextError> {
        let path = target.cwd.join(&symbol.path);
        if symbol.name.is_empty() {
            // Nothing past this point reads the symbol's position, so only
            // existence matters.
            return Ok(path.is_file().then(|| symbol.clone()));
        }
        let Some(source) = read_cached(cache, &path) else {
            return Ok(None);
        };
        let indexed = index_store::file_digest(self.store, &target.cwd, &symbol.path)?;
        if indexed.is_some_and(|digest| digest == digest_of(source.as_bytes())) {
            return Ok(Some(symbol.clone()));
        }
        let Some(extracted) = extract_symbols(&symbol.path, &source) else {
            return Ok(None);
        };
        Ok(extracted
            .symbols
            .into_iter()
            .find(|found| found.name == symbol.name)
            .map(|found| SymbolRow {
                line: found.line,
                end_line: found.end_line,
                name_key: name_key(&found.name),
                tokens: identifier_tokens(&[&found.name, &found.qualified, &symbol.path]),
                ..symbol.clone()
            }))
    }

    /// Check a proposal against the task's readable files, or `commits` when the
    /// checkout lacks it, and hash its symbol so the route can follow a rename.
    fn prepare_route(
        &self,
        proposal: &LearnRouteProposal,
        read_cwd: &Path,
        scope: &[String],
        commits: Option<&TaskCommits>,
    ) -> Result<PreparedRoute, String> {
        let aliases = routes::aliases(&proposal.hints);
        let phrases = routes::phrases(&proposal.hints);
        if aliases.is_empty() || aliases.len() > MAX_HINTS_CHARS {
            return Err(format!(
                "hints must contain at least one useful word and at most {MAX_HINTS_CHARS} characters"
            ));
        }
        let path = proposal.path.trim().replace('\\', "/");
        let relative = safe_relative(read_cwd, &path)
            .ok_or("path must name a mapped source file inside the task cwd")?;
        if !scope_covers_path(scope, read_cwd, &relative) {
            return Err(format!("{relative} is outside this task's scope"));
        }
        let symbol = proposal
            .symbol
            .as_deref()
            .map(str::trim)
            .filter(|symbol| !symbol.is_empty());
        if !walk::is_indexable(&relative) {
            if !walk::is_plain_text(&relative) {
                return Err(unindexed_reason(&relative));
            }
            if symbol.is_some() {
                return Err(format!(
                    "{relative} can be saved only as a whole file; leave out the symbol"
                ));
            }
        }
        let route = |source: &str| match symbol {
            None => Ok(PreparedRoute {
                aliases: aliases.clone(),
                phrases: phrases.clone(),
                digest: digest_of(source.as_bytes()),
                path: relative.clone(),
                symbol: String::new(),
            }),
            Some(symbol) => {
                let extracted = extract_symbols(&relative, source)
                    .ok_or_else(|| format!("{relative} is not indexable"))?;
                let found = extracted
                    .symbols
                    .iter()
                    .find(|candidate| candidate.name == symbol)
                    .ok_or_else(|| format!("symbol {symbol} is not present in {relative}"))?;
                Ok(PreparedRoute {
                    aliases: aliases.clone(),
                    phrases: phrases.clone(),
                    digest: symbol_digest(source, &found.name, found.line, found.end_line),
                    path: relative.clone(),
                    symbol: symbol.to_owned(),
                })
            }
        };
        let checked = match fs::read_to_string(read_cwd.join(&relative)) {
            Ok(source) => route(&source),
            Err(_) => Err(format!(
                "{relative} is missing, oversized, or not indexable"
            )),
        };
        if checked.is_ok() {
            return checked;
        }
        match commits.and_then(|commits| commits.source(&relative)) {
            Some(source) => route(&source),
            None => checked,
        }
    }
}

/// Commits this checkout's `HEAD` reached since the task started, from its
/// reflog. Branches only another worktree or a remote holds stay out.
struct TaskCommits {
    cwd: PathBuf,
    since: String,
    tips: Vec<String>,
}

impl TaskCommits {
    fn read(cwd: &Path, started_at: &str) -> Option<Self> {
        let since = format!("--since={started_at}");
        let log = git(
            cwd,
            &["log", "--walk-reflogs", "--format=%H", &since, "HEAD"],
        )?;
        let mut tips = log.lines().map(str::to_owned).collect::<Vec<_>>();
        tips.sort();
        tips.dedup();
        (!tips.is_empty()).then(|| Self {
            cwd: cwd.to_owned(),
            since,
            tips,
        })
    }

    /// `path` as the newest of these commits that holds it.
    fn source(&self, path: &str) -> Option<String> {
        let mut args = vec![
            "log",
            "--topo-order",
            "--diff-filter=d",
            "-1",
            "--format=%H",
            &self.since,
        ];
        args.extend(self.tips.iter().map(String::as_str));
        args.extend(["--", path]);
        let commit = git(&self.cwd, &args)?;
        let commit = commit.trim();
        if commit.is_empty() {
            return None;
        }
        git(&self.cwd, &["show", &format!("{commit}:./{path}")])
    }
}

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
}

/// A folder as the index keys it: `/repo/` and `/repo` are one project.
fn folder(path: impl Into<PathBuf>) -> PathBuf {
    path.into().components().collect()
}

/// A route proposal that passed every check, ready to save.
struct PreparedRoute {
    aliases: String,
    /// The taught phrases this route answers to word for word.
    phrases: String,
    path: String,
    /// Empty when the route names a whole file.
    symbol: String,
    digest: String,
}

/// Read every file and parse the ones whose contents differ from `known`, on
/// as many threads as the machine has. A file with the same contents comes
/// back as touched, carrying the stamps it now wears.
fn parse_all(
    cwd: &Path,
    files: &[WalkFile],
    known: &HashMap<String, index_store::FileRow>,
) -> (Vec<FileUpdate>, Vec<index_store::TouchedFile>) {
    files
        .par_iter()
        .filter(|file| file.size <= MAX_FILE_BYTES)
        .filter_map(|file| {
            let bytes = fs::read(walk::absolute_path(cwd, &file.path)).ok()?;
            let digest = digest_of(&bytes);
            if known
                .get(&file.path)
                .is_some_and(|known| known.digest == digest)
            {
                return Some(Either::Right(index_store::TouchedFile {
                    path: file.path.clone(),
                    mtime_ms: file.mtime_ms,
                    ctime_ms: file.ctime_ms,
                }));
            }
            let source = String::from_utf8(bytes).ok()?;
            parse_file(file, &source, digest).map(Either::Left)
        })
        .partition_map(|read| read)
}

fn parse_file(file: &WalkFile, source: &str, digest: String) -> Option<FileUpdate> {
    let extracted = extract_symbols(&file.path, source)?;
    Some(FileUpdate {
        path: file.path.clone(),
        lang: extracted.lang.to_owned(),
        digest,
        size: file.size,
        mtime_ms: file.mtime_ms,
        ctime_ms: file.ctime_ms,
        lines: line_count(source.as_bytes()) as u64,
        symbols: extracted
            .symbols
            .into_iter()
            .map(|symbol| {
                let name_key = name_key(&symbol.name);
                let tokens = identifier_tokens(&[&symbol.name, &symbol.qualified, &file.path]);
                SymbolRow {
                    digest: symbol_digest(source, &symbol.name, symbol.line, symbol.end_line),
                    path: file.path.clone(),
                    kind: symbol.kind,
                    name: symbol.name,
                    qualified: symbol.qualified,
                    parent: symbol.parent,
                    line: symbol.line,
                    end_line: symbol.end_line,
                    signature: symbol.signature,
                    doc: symbol.doc,
                    exported: symbol.exported,
                    name_key,
                    tokens,
                }
            })
            .collect(),
    })
}

/// Stop before the project's symbol budget, keeping whole files.
fn truncate_to_budget(updates: &mut Vec<FileUpdate>, max_symbols: usize) -> bool {
    let mut total = 0;
    for (index, update) in updates.iter().enumerate() {
        total += update.symbols.len();
        if total > max_symbols {
            updates.truncate(index);
            return true;
        }
    }
    false
}

/// A file that vanished and a file that appeared with the same contents is one
/// file that moved — but only when each side is unambiguous.
fn detect_moves(
    known: &HashMap<String, index_store::FileRow>,
    updates: &[FileUpdate],
    vanished: &[String],
) -> Vec<(String, String)> {
    let mut old = HashMap::<&str, Vec<&String>>::new();
    for path in vanished {
        if let Some(file) = known.get(path) {
            old.entry(file.digest.as_str()).or_default().push(path);
        }
    }
    let mut new = HashMap::<&str, Vec<&String>>::new();
    for update in updates {
        new.entry(update.digest.as_str())
            .or_default()
            .push(&update.path);
    }
    old.into_iter()
        .filter_map(|(digest, from)| {
            let to = new.get(digest)?;
            (from.len() == 1 && to.len() == 1).then(|| (from[0].clone(), to[0].clone()))
        })
        .collect()
}

/// A symbol's declaration with its own name masked out, so a rename does not
/// change the hash and the route can follow it.
fn symbol_digest(source: &str, name: &str, line: u64, end_line: u64) -> String {
    let lines = source.lines().collect::<Vec<_>>();
    let start = line.saturating_sub(1) as usize;
    let end = (end_line as usize).min(lines.len());
    let body = lines.get(start..end).unwrap_or_default().join("\n");
    digest_of(body.replacen(name, "<symbol>", 1).as_bytes())
}

fn file_anchor(path: &str) -> SymbolRow {
    SymbolRow {
        path: path.to_owned(),
        kind: oga_domain::SymbolKind::Module,
        name: String::new(),
        qualified: path.to_owned(),
        parent: None,
        line: 1,
        end_line: 1,
        signature: String::new(),
        doc: None,
        exported: true,
        digest: String::new(),
        name_key: String::new(),
        tokens: String::new(),
    }
}

fn miss(
    question: &str,
    absent: &[String],
    outside_scope: usize,
    paths: &[String],
) -> ContextResult {
    let mut detail = String::new();
    let prefix = if paths.is_empty() {
        format!("No confident match for \"{question}\" in this project.")
    } else {
        format!(
            "Nothing under `{}` matched \"{question}\".",
            paths.join(", ")
        )
    };
    if !absent.is_empty() {
        detail.push_str(&format!(" Not indexed: {}.", absent.join(", ")));
    }
    if outside_scope > 0 {
        detail.push_str(&format!(
            " {outside_scope} candidate{} outside this task's read scope.",
            if outside_scope == 1 { " is" } else { "s are" }
        ));
    }
    ContextResult {
        markdown: format!("{prefix}{detail} Search the tree or read likely files directly."),
        candidates: Vec::new(),
    }
}

fn normalize_paths(paths: &[String]) -> Result<Vec<String>, ContextError> {
    paths
        .iter()
        .map(|raw| {
            if raw
                .chars()
                .any(|character| matches!(character, '*' | '?' | '{' | '}'))
            {
                return Err(ContextError::Invalid(
                    "path globs are not supported; name a directory or file".into(),
                ));
            }
            Ok(raw
                .trim_start_matches("./")
                .replace('\\', "/")
                .trim_end_matches('/')
                .to_owned())
        })
        .collect()
}

fn path_matches(paths: &[String], target: &str) -> bool {
    paths.is_empty()
        || paths.iter().any(|path| {
            let base = path.trim_end_matches("/**");
            target == base
                || target
                    .strip_prefix(base)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
}

/// What survived the scope and existence checks, and how many did not.
#[derive(Debug, Default)]
struct Reachable {
    kept: Vec<Scored>,
    outside_scope: usize,
    gone: usize,
}

/// Return one bare anchor for a single sure answer; otherwise rank all reachable
/// candidates with their matched words so the reader can reject an arbitrary pick.
fn answer_lines(
    candidates: &[QuestionCandidate],
    kept: &[Scored],
    terms: &[String],
    confident: bool,
    code: bool,
) -> Vec<String> {
    let bare = confident && candidates.len() == 1;
    let mut lines = Vec::new();
    for (candidate, scored) in candidates.iter().zip(kept) {
        let anchor = entry_line(
            &candidate.path,
            candidate.symbol.as_deref(),
            Vec::new(),
            Some(candidate.line),
        );
        let matched = terms
            .iter()
            .filter(|term| scored.matched.contains(term))
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let mut line = if bare || matched.is_empty() {
            anchor
        } else {
            format!("{anchor} (matched: {matched})")
        };
        if let Some(summary) = candidate_summary(&scored.symbol) {
            line.push_str(" — ");
            line.push_str(&summary);
        }
        lines.push(line);
        if code {
            lines.push(
                candidate
                    .code
                    .as_deref()
                    .unwrap_or("source unavailable")
                    .to_owned(),
            );
        }
    }
    lines
}

/// What a hit is, in a few words: the first sentence of its doc comment, or
/// its signature when it has none. A file-level hit carries neither.
fn candidate_summary(symbol: &SymbolRow) -> Option<String> {
    if symbol.name.is_empty() {
        return None;
    }
    let text = symbol
        .doc
        .as_deref()
        .and_then(first_sentence)
        .unwrap_or_else(|| symbol.signature.clone());
    (!text.is_empty()).then(|| trim_summary(&text))
}

/// The first sentence of a doc comment, its lines flattened to one so a
/// sentence that wraps still reads whole.
fn first_sentence(doc: &str) -> Option<String> {
    let flattened = doc.split_whitespace().collect::<Vec<_>>().join(" ");
    if flattened.is_empty() {
        return None;
    }
    let end = flattened
        .match_indices(['.', '!', '?'])
        .map(|(index, _)| index + 1)
        .next()
        .unwrap_or(flattened.len());
    Some(flattened[..end].to_owned())
}

fn trim_summary(text: &str) -> String {
    if text.chars().count() <= MAX_SUMMARY_CHARS {
        return text.to_owned();
    }
    let truncated = text.chars().take(MAX_SUMMARY_CHARS - 1).collect::<String>();
    format!("{}…", truncated.trim_end())
}

fn omitted(count: usize, reason: &str) -> String {
    format!(
        "({count} candidate{} omitted: {reason})",
        if count == 1 { "" } else { "s" }
    )
}

fn source_body(target: &ContextTarget, symbol: &SymbolRow, cache: &FileCache) -> String {
    let path = target.cwd.join(&symbol.path);
    let Some(source) = read_cached(cache, &path) else {
        return format!("source unavailable: {}", path.display());
    };
    let lines = source.lines().collect::<Vec<_>>();
    let (start, end) = if symbol.name.is_empty() {
        (1, lines.len())
    } else {
        (symbol.line as usize, symbol.end_line as usize)
    };
    if start == 0 || start > end || end > lines.len() {
        return format!("source span unavailable: {}:{start}-{end}", path.display());
    }
    let mut body = lines[start - 1..end]
        .iter()
        .map(|line| (*line).to_owned())
        .collect::<Vec<_>>();
    if body.len() > MAX_FILE_BODY_LINES {
        let remaining = body.len() - MAX_FILE_BODY_LINES;
        body.truncate(MAX_FILE_BODY_LINES);
        body.push(format!("… {remaining} more lines"));
    }
    let language =
        crate::lang::adapter_for(&symbol.path).map_or(
            "text",
            |(adapter, extension)| match extension.as_str() {
                "js" | "mjs" | "cjs" => "javascript",
                "jsx" => "jsx",
                "tsx" => "tsx",
                _ => adapter.name(),
            },
        );
    format!("```{language}\n{}\n```", body.join("\n"))
}

fn entry_line(path: &str, symbol: Option<&str>, notes: Vec<String>, line: Option<u64>) -> String {
    let mut entry = path.to_owned();
    if let Some(line) = line {
        entry.push_str(&format!(":{line}"));
    }
    if let Some(symbol) = symbol.filter(|symbol| !symbol.is_empty()) {
        entry.push('#');
        entry.push_str(symbol);
    }
    let notes = notes
        .into_iter()
        .filter(|note| !note.is_empty())
        .collect::<Vec<_>>();
    if !notes.is_empty() {
        entry.push_str(" # ");
        entry.push_str(&notes.join(" · "));
    }
    entry
}

fn line_count(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        return 0;
    }
    let count = bytes.iter().filter(|byte| **byte == b'\n').count();
    if bytes.last() == Some(&b'\n') {
        count
    } else {
        count + 1
    }
}

fn relative_inside(cwd: &Path, path: &Path) -> Option<String> {
    path.strip_prefix(cwd)
        .ok()
        .filter(|relative| !relative.as_os_str().is_empty())
        .map(|relative| {
            relative
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/")
        })
}

/// Follow saved routes to wherever their targets now are. Routes sit on top of
/// the index, so a failure here is logged and the index still answers.
fn follow_routes(
    store: &Store,
    cwd: &Path,
    moves: &[(String, String)],
    now: &str,
) -> (usize, usize, Vec<RouteMove>) {
    routes::heal(store, cwd, moves, now).unwrap_or_else(|error| {
        eprintln!(
            "following saved routes in {} failed: {error}",
            cwd.display()
        );
        (0, 0, Vec::new())
    })
}

fn safe_relative(cwd: &Path, raw: &str) -> Option<String> {
    let path = Path::new(raw);
    if path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return None;
    }
    let relative = path.to_string_lossy().replace('\\', "/");
    relative_inside(cwd, &cwd.join(&relative))
}

/// Why the index keeps no file at `path`, worded so a worker drops the entry
/// instead of retrying it.
fn unindexed_reason(path: &str) -> String {
    let file = path.rsplit('/').next().unwrap_or(path);
    let extension = file
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .filter(|extension| !extension.is_empty());
    let Some(extension) = extension else {
        return format!("{path} isn't an indexed file type; leave it out of relearn");
    };
    let read_type = crate::lang::adapters()
        .iter()
        .any(|adapter| adapter.extensions().contains(&extension.as_str()));
    if read_type {
        format!(
            "{path} is generated, vendored, or a lockfile, so the index skips it; leave it out of relearn"
        )
    } else {
        format!("{path} isn't an indexed file type (.{extension}); leave it out of relearn")
    }
}

fn scope_covers_path(rules: &[String], cwd: &Path, target: &str) -> bool {
    let target = cwd.join(target);
    rules.iter().any(|rule| {
        let rule = rule.trim().replace('\\', "/");
        if rule == "**" {
            return relative_inside(cwd, &target).is_some();
        }
        let recursive = rule.ends_with("/**");
        let base = cwd.join(rule.trim_end_matches("/**").trim_end_matches('/'));
        if recursive || base.is_dir() {
            target == base || relative_inside(&base, &target).is_some()
        } else {
            target == base
        }
    })
}

fn digest_of(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = [0u8; DIGEST_CHARS];
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for (index, byte) in digest.iter().take(DIGEST_CHARS / 2).enumerate() {
        hex[index * 2] = HEX[(byte >> 4) as usize];
        hex[index * 2 + 1] = HEX[(byte & 0x0f) as usize];
    }
    String::from_utf8_lossy(&hex).into_owned()
}

fn timestamp_now() -> String {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let days = elapsed.as_secs() / 86_400;
    let seconds = elapsed.as_secs() % 86_400;
    let (year, month, day) = civil_from_days(days as i64);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        seconds / 3_600,
        (seconds / 60) % 60,
        seconds % 60,
        elapsed.subsec_millis()
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_part = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_part + 2) / 5 + 1;
    let month = month_part + if month_part < 10 { 3 } else { -9 };
    (year + i64::from(month <= 2), month as u32, day as u32)
}
