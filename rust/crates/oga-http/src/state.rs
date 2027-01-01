//! State polling and per-task read routes.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

use axum::{
    Json,
    body::Bytes,
    extract::{Path as AxumPath, Query, State},
    http::header,
    response::IntoResponse,
};
use oga_domain::{
    ActivityCounts, ArchivedFilter, FailureCode, ListOrder, MemoryProject, ProfileFailure,
    ProfileView, Provider, ScopeGrant, SpendTotals, Task, TaskCompletion, TaskEvent, TaskHoldView,
    TaskKind, TaskListQuery, TaskState, TaskSummary, TaskWorktree,
};
use oga_events::{event_views, load_provider_timeline, mark_repeated_retries};
use oga_store::{Store, attach_task_dependencies, attach_task_timing};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::router::{HttpError, HttpState, parse_json, run_blocking};

const TASK_COLUMNS: &str = "id,kind,profile_id,model,prompt,shipped_prompt,cwd,branch,origin_cwd,worktree_path,worktree_branch,worktree_links_json,state,output,error,question,parent_task_id,orchestrator_id,caller_id,scope_json,grant_id,allow_questions,timeout_ms,effort,effort_actual,tldr,title,session_id,completion_json,attempts_json,cost_usd,cost_usd_estimated,turns,archived_at,created_at,updated_at,can_delegate,transport_json,attachments_json,worktree_from,worktree_base";

#[derive(Debug, Deserialize, Default)]
pub struct StateQuery {
    pub view: Option<String>,
    pub compact: Option<String>,
    pub archived: Option<String>,
    pub limit: Option<u64>,
    #[serde(rename = "skipSummaryAggregates")]
    pub skip_summary_aggregates: Option<String>,
    pub state: Option<String>,
    #[serde(rename = "createdSince")]
    pub created_since: Option<String>,
    #[serde(rename = "idPrefix")]
    pub id_prefix: Option<String>,
    pub project: Option<String>,
    pub search: Option<String>,
    /// Makes `search` read every task's request too, and lists title matches
    /// first and archived tasks last.
    #[serde(rename = "searchRequests")]
    pub search_requests: Option<String>,
    /// Which grouping the summary's `groupCounts` are keyed by: `status`,
    /// `project`, `parent`, or `none`.
    pub group: Option<String>,
    /// Also lists every unarchived task that needs the owner, on top of `limit`.
    #[serde(rename = "includeNeedsYou")]
    pub include_needs_you: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct EventQuery {
    pub after: Option<i64>,
    #[serde(rename = "waitMs")]
    pub wait_ms: Option<u64>,
    pub last: Option<u64>,
    pub before: Option<i64>,
    pub limit: Option<u64>,
    #[serde(rename = "includeTask")]
    pub include_task: Option<String>,
    #[serde(rename = "taskUpdatedAt")]
    pub task_updated_at: Option<String>,
}

pub async fn get_state(
    State(state): State<HttpState>,
    Query(query): Query<StateQuery>,
) -> Result<impl IntoResponse, HttpError> {
    let store = state.store.clone();
    let body = run_read(move || {
        let summary = query.view.as_deref() == Some("summary");
        let compact = query.compact.as_deref() == Some("1");
        let skip_summary_aggregates =
            summary && query.skip_summary_aggregates.as_deref() == Some("1");
        let limit = query.limit.unwrap_or(50).clamp(1, 2_000);
        let profiles = public_profiles(&store)?;
        let (tasks, tasks_has_more) = list_tasks(&store, &query, summary, limit)?;
        let group_counts = if summary && query.group.is_some() {
            serde_json::to_value(group_counts(&store, &query)?).unwrap()
        } else {
            Value::Object(serde_json::Map::new())
        };
        let memory_projects = if skip_summary_aggregates {
            Vec::new()
        } else {
            list_memory_projects(&store)?
        };
        let spend = if skip_summary_aggregates {
            None
        } else {
            Some(spend_totals(&store)?)
        };

        let mut body = serde_json::Map::new();
        body.insert("profiles".into(), serde_json::to_value(profiles).unwrap());
        body.insert("tasks".into(), tasks);
        if summary {
            body.insert("tasksHasMore".into(), json!(tasks_has_more));
            body.insert("groupCounts".into(), group_counts);
        }
        if !compact {
            body.insert(
                "profileFailures".into(),
                serde_json::to_value(list_profile_failures(&store)?).unwrap(),
            );
            body.insert(
                "grants".into(),
                serde_json::to_value(list_grants(&store)?).unwrap(),
            );
        }
        body.insert(
            "memoryProjects".into(),
            serde_json::to_value(memory_projects).unwrap(),
        );
        body.insert("spend".into(), serde_json::to_value(spend).unwrap());
        Ok(Value::Object(body))
    })
    .await?;
    Ok(Json(body))
}

pub async fn get_task(
    State(state): State<HttpState>,
    AxumPath(id): AxumPath<String>,
) -> Result<impl IntoResponse, HttpError> {
    let store = state.store.clone();
    let task = run_read(move || {
        load_task(&store, &id)?
            .filter(|task| task.kind != Some(TaskKind::Orchestrator))
            .ok_or_else(|| HttpError::not_found("unknown task"))
    })
    .await?;
    Ok(Json(serde_json::to_value(task).unwrap()))
}

pub async fn get_task_turns(
    State(state): State<HttpState>,
    AxumPath(id): AxumPath<String>,
) -> Result<impl IntoResponse, HttpError> {
    let turns = run_read(move || {
        let task = load_delegated_task(&state.store, &id)?;
        Ok(state.store.repositories().turns().list(&task.id)?)
    })
    .await?;
    Ok(Json(json!({ "turns": turns })))
}

const MAX_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;

/// The request names an attachment by its place in the task's list, never by
/// path, so only files the delegating caller attached can be read.
pub async fn get_task_attachment(
    State(state): State<HttpState>,
    AxumPath((id, index)): AxumPath<(String, usize)>,
) -> Result<impl IntoResponse, HttpError> {
    let task = read_delegated_task(&state, id).await?;
    let path = task
        .attachment_path(index)
        .ok_or_else(|| HttpError::not_found("unknown attachment"))?;
    let bytes = tokio::task::spawn_blocking(move || read_attachment(&path))
        .await
        .map_err(|error| HttpError::internal(error.to_string()))??;
    let mime = oga_domain::image_mime(&bytes).unwrap_or("application/octet-stream");
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            // An attached SVG opened straight from the broker must not run
            // script on its origin.
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; sandbox",
            ),
            (header::CACHE_CONTROL, "no-store"),
        ],
        bytes,
    ))
}

fn read_attachment(path: &Path) -> Result<Vec<u8>, HttpError> {
    let unavailable = || HttpError::not_found("attachment is no longer on disk");
    let metadata = std::fs::metadata(path).map_err(|_| unavailable())?;
    if !metadata.is_file() {
        return Err(unavailable());
    }
    if metadata.len() > MAX_ATTACHMENT_BYTES {
        return Err(HttpError::bad_request("attachment is too large to show"));
    }
    std::fs::read(path).map_err(|_| unavailable())
}

async fn read_delegated_task(state: &HttpState, id: String) -> Result<Task, HttpError> {
    let store = state.store.clone();
    run_read(move || load_delegated_task(&store, &id)).await
}

fn load_delegated_task(store: &Store, id: &str) -> Result<Task, HttpError> {
    load_task(store, id)?
        .filter(|task| task.kind != Some(TaskKind::Orchestrator))
        .ok_or_else(|| HttpError::not_found("unknown task"))
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct DiffQuery {
    /// The side to compare the checkout with: `HEAD` for uncommitted work, or
    /// a branch name. Absent lets the task's own shape decide.
    pub against: Option<String>,
}

/// The task's checkout as git sees it, rather than as its worker described it.
pub async fn get_task_diff(
    State(state): State<HttpState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<DiffQuery>,
) -> Result<impl IntoResponse, HttpError> {
    let task = read_delegated_task(&state, id).await?;
    let diff = oga_worktree::task_diff(&task, query.against.as_deref())
        .await
        .map_err(|error| HttpError::conflict(error.to_string()))?;
    Ok(Json(serde_json::to_value(diff).unwrap()))
}

/// The branches the task's checkout can be compared against.
pub async fn get_task_branches(
    State(state): State<HttpState>,
    AxumPath(id): AxumPath<String>,
) -> Result<impl IntoResponse, HttpError> {
    let task = read_delegated_task(&state, id).await?;
    let choices = oga_worktree::branch_choices(Path::new(&task.cwd))
        .await
        .map_err(|error| HttpError::conflict(error.to_string()))?;
    Ok(Json(json!({
        "branches": choices.branches,
        "default": choices.default,
    })))
}

pub async fn get_task_branch(
    State(state): State<HttpState>,
    AxumPath(id): AxumPath<String>,
) -> Result<impl IntoResponse, HttpError> {
    let task = read_delegated_task(&state, id).await?;
    let recorded = || {
        task.worktree
            .as_ref()
            .map(|worktree| worktree.branch.clone())
            .or(task.branch.clone())
    };
    let cwd = Path::new(&task.cwd);
    let response = if tokio::fs::metadata(cwd).await.is_ok() {
        match oga_worktree::current_branch(cwd).await {
            Ok(branch) => json!({ "branch": branch, "source": "checkout" }),
            Err(_) => json!({ "branch": recorded(), "source": "recorded" }),
        }
    } else {
        json!({ "branch": recorded(), "source": "recorded" })
    };
    Ok(Json(response))
}

#[derive(Debug, Deserialize)]
pub struct OpenFileBody {
    /// A file as the changed files name it: relative to the task's checkout.
    pub path: String,
}

/// The path comes back out of the diff, so it is checked against the checkout:
/// a name that climbs out, or that lands outside through a link, is refused.
pub async fn open_task_file(
    State(state): State<HttpState>,
    AxumPath(id): AxumPath<String>,
    body: Bytes,
) -> Result<impl IntoResponse, HttpError> {
    let body: OpenFileBody = parse_json(&body)?;
    let task = read_delegated_task(&state, id).await?;
    let path = checkout_file(&task.cwd, &body.path)?;
    let opener = state.opener.clone();
    run_blocking(move || {
        (opener)(&path)
            .map_err(|error| HttpError::conflict(format!("could not open the file: {error}")))
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

/// Both sides are resolved through links first, so a checkout reached by
/// another name still matches, and a link inside it cannot lead out.
fn checkout_file(checkout: &str, path: &str) -> Result<PathBuf, HttpError> {
    let refused =
        || HttpError::bad_request(format!("{path} is not a file in this task's checkout"));
    let relative = Path::new(path);
    if path.trim().is_empty() || relative.is_absolute() {
        return Err(refused());
    }
    let root = oga_config::canonical_cwd(checkout);
    let resolved = std::fs::canonicalize(root.join(relative)).map_err(|_| {
        HttpError::not_found(format!("{path} is no longer in this task's checkout"))
    })?;
    if !resolved.starts_with(&root) || !resolved.is_file() {
        return Err(refused());
    }
    Ok(resolved)
}

pub async fn get_task_events(
    State(state): State<HttpState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<EventQuery>,
) -> Result<Json<Value>, HttpError> {
    let store = state.store.clone();
    let context = run_read(move || load_event_context(&store, &id)).await?;
    let context = context
        .filter(|context| context.kind != TaskKind::Orchestrator)
        .ok_or_else(|| HttpError::not_found("unknown task"))?;
    event_response(&state, &context, &query).await
}

pub async fn mark_task_viewed(
    State(state): State<HttpState>,
    AxumPath(id): AxumPath<String>,
) -> Result<impl IntoResponse, HttpError> {
    let store = state.store.clone();
    let task_id = id.clone();
    if run_read(move || load_task(&store, &task_id))
        .await?
        .is_none()
    {
        return Err(HttpError::not_found("unknown task"));
    }
    state.store.set_viewed_task(id);
    Ok(Json(json!({ "ok": true })))
}

pub async fn unmark_task_viewed(
    State(state): State<HttpState>,
    AxumPath(id): AxumPath<String>,
) -> Result<impl IntoResponse, HttpError> {
    state.store.clear_viewed_task(&id);
    Ok(Json(json!({ "ok": true })))
}

pub async fn get_agent_turns(
    State(state): State<HttpState>,
    AxumPath(id): AxumPath<String>,
) -> Result<impl IntoResponse, HttpError> {
    let turns = run_read(move || {
        let task = load_orchestrator(&state.store, &id)?;
        Ok(state.store.repositories().turns().list(&task.id)?)
    })
    .await?;
    Ok(Json(json!({ "turns": turns })))
}

pub async fn get_agent_events(
    State(state): State<HttpState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<EventQuery>,
) -> Result<Json<Value>, HttpError> {
    let store = state.store.clone();
    let context = run_read(move || load_event_context(&store, &id)).await?;
    let context = context
        .filter(|context| context.kind == TaskKind::Orchestrator)
        .ok_or_else(|| HttpError::not_found("unknown orchestrator"))?;
    event_response(&state, &context, &query).await
}

pub(crate) fn load_orchestrator(store: &Store, id: &str) -> Result<Task, HttpError> {
    load_task(store, id)?
        .filter(|task| task.kind == Some(TaskKind::Orchestrator))
        .ok_or_else(|| HttpError::not_found("unknown orchestrator"))
}

#[derive(Debug, Clone)]
struct TaskEventContext {
    task_id: String,
    kind: TaskKind,
    state: TaskState,
    provider: Provider,
}

fn load_event_context(store: &Store, id: &str) -> Result<Option<TaskEventContext>, HttpError> {
    let row = store
        .with_connection(|connection| {
            Ok(connection
                .query_row(
                    "SELECT t.id,t.kind,t.state,p.provider FROM tasks t LEFT JOIN profiles p ON p.id=t.profile_id WHERE t.id=?",
                    [id],
                    |row| {
                        let kind = decode_json::<TaskKind>(
                            &format!("\"{}\"", row.get::<_, String>(1)?),
                            1,
                        )?;
                        let state = decode_json::<TaskState>(
                            &format!("\"{}\"", row.get::<_, String>(2)?),
                            2,
                        )?;
                        let provider = row
                            .get::<_, Option<String>>(3)?
                            .map(|value| {
                                decode_json::<Provider>(&format!("\"{value}\""), 3)
                            })
                            .transpose()?;
                        Ok((
                            row.get::<_, String>(0)?,
                            kind,
                            state,
                            provider,
                        ))
                    },
                )
                .optional()?)
        })
        .map_err(HttpError::from)?;
    let Some((task_id, kind, state, provider)) = row else {
        return Ok(None);
    };
    let provider = provider.ok_or_else(|| HttpError::not_found("unknown task profile"))?;
    Ok(Some(TaskEventContext {
        task_id,
        kind,
        state,
        provider,
    }))
}

/// A slow decode of a large page runs off the executor with a bound on its
/// wait, or one heavy task's history can stall the caller behind it forever.
const DB_READ_TIMEOUT: Duration = Duration::from_secs(10);

async fn run_read<T, F>(work: F) -> Result<T, HttpError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, HttpError> + Send + 'static,
{
    run_read_with_timeout(DB_READ_TIMEOUT, work).await
}

async fn run_read_with_timeout<T, F>(timeout: Duration, work: F) -> Result<T, HttpError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, HttpError> + Send + 'static,
{
    tokio::time::timeout(timeout, crate::router::run_blocking(work))
        .await
        .unwrap_or_else(|_| {
            Err(HttpError::timeout(
                "the broker did not answer in time; try again",
            ))
        })
}

async fn event_response(
    state: &HttpState,
    context: &TaskEventContext,
    query: &EventQuery,
) -> Result<Json<Value>, HttpError> {
    let tail = query.last.is_some() || query.before.is_some();
    let after = query.after.unwrap_or(0).max(0);
    let wait_ms = query.wait_ms.unwrap_or(0).min(30_000);
    if !tail && after > 0 && wait_ms > 0 && !context.state.settled() {
        state
            .events
            .wait_for_change(
                after,
                std::slice::from_ref(&context.task_id),
                Duration::from_millis(wait_ms),
            )
            .await
            .map_err(HttpError::from)?;
    }

    let store = state.store.clone();
    let task_id = context.task_id.clone();
    let provider = context.provider;
    let expected_updated_at = query.task_updated_at.clone();
    let include_task = query.include_task.as_deref() == Some("1");
    let read_query = query.clone();
    let (views, tail_page, updated_task, task_updated_at) = run_read(move || {
        let query = read_query;
        store
            .with_connection(|connection| {
                let events = read_events_with_connection(connection, &task_id, &query)?;
                let first_id = events.first().map_or(0, |event| event.id);
                let mut context =
                    earlier_call_events_with_connection(connection, &task_id, &events)?;
                context.extend(earlier_subagent_events_with_connection(
                    connection, &task_id, provider, &events,
                )?);
                context.sort_by_key(|event| event.id);
                let timeline = load_provider_timeline(
                    connection,
                    &task_id,
                    provider,
                    context.first().map_or(first_id, |event| event.id),
                )?;
                let views = event_views(context.into_iter().chain(events).collect(), &timeline)
                    .into_iter()
                    .filter(|view| view.id >= first_id)
                    .collect();
                let views = mark_repeated_retries(views);
                let (updated_task, task_updated_at) = if include_task {
                    let updated_at: String = connection.query_row(
                        "SELECT updated_at FROM tasks WHERE id=?",
                        [&task_id],
                        |row| row.get(0),
                    )?;
                    let updated_task = expected_updated_at
                        .as_deref()
                        .is_none_or(|expected| expected != updated_at)
                        .then(|| load_task_with_connection(connection, &task_id))
                        .transpose()?
                        .flatten();
                    (updated_task, Some(updated_at))
                } else {
                    (None, None)
                };
                if query.last.is_some() || query.before.is_some() {
                    let cursor = views
                        .last()
                        .map_or(query.after.unwrap_or(0), |event| event.id);
                    let oldest_id = views.first().map_or(0, |event| event.id);
                    let has_earlier = oldest_id > 0
                        && has_event_before_with_connection(connection, &task_id, oldest_id)?;
                    return Ok((
                        views,
                        Some((cursor, oldest_id, has_earlier)),
                        updated_task,
                        task_updated_at,
                    ));
                }
                Ok((views, None, updated_task, task_updated_at))
            })
            .map_err(HttpError::from)
    })
    .await?;

    if let Some((cursor, oldest_id, has_earlier)) = tail_page {
        let mut body = json!({
            "events": views,
            "cursor": cursor,
            "hasMore": false,
            "oldestId": oldest_id,
            "hasEarlier": has_earlier,
        });
        if let Some(task) = updated_task {
            body["task"] = serde_json::to_value(task).unwrap();
        }
        if let Some(updated_at) = task_updated_at {
            body["taskUpdatedAt"] = json!(updated_at);
        }
        return Ok(Json(body));
    }

    if query.after.is_none() && query.wait_ms.is_none() && !include_task {
        let limit = query.limit.unwrap_or(5_000).clamp(1, 5_000) as usize;
        return Ok(Json(
            serde_json::to_value(views.into_iter().take(limit).collect::<Vec<_>>()).unwrap(),
        ));
    }

    let limit = query.limit.unwrap_or(5_000).clamp(1, 5_000) as usize;
    let has_more = views.len() > limit;
    let events = views.into_iter().take(limit).collect::<Vec<_>>();
    let cursor = events
        .last()
        .map_or(query.after.unwrap_or(0), |event| event.id);
    let mut body = json!({
        "events": events,
        "cursor": cursor,
        "hasMore": has_more,
    });
    if let Some(task) = updated_task {
        body["task"] = serde_json::to_value(task).unwrap();
    }
    if let Some(updated_at) = task_updated_at {
        body["taskUpdatedAt"] = json!(updated_at);
    }
    Ok(Json(body))
}

/// The tray and dock badge need two numbers, and loading the task list to
/// count them costs megabytes of JSON per poll. Count the states instead.
pub async fn get_activity(State(state): State<HttpState>) -> Result<impl IntoResponse, HttpError> {
    let counts = run_read(move || {
        Ok(state.store.with_connection(|connection| {
            let mut statement = connection.prepare(
                "SELECT state, COUNT(*) FROM tasks WHERE archived_at IS NULL GROUP BY state",
            )?;
            let mut counts = ActivityCounts::default();
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?.max(0) as usize,
                ))
            })?;
            for row in rows {
                let (state, count) = row?;
                let Ok(state) = serde_json::from_value::<TaskState>(Value::String(state)) else {
                    continue;
                };
                if state.is_active() {
                    counts.running += count;
                }
            }
            Ok(counts)
        })?)
    })
    .await?;
    Ok(Json(counts))
}

fn archived_filter(value: Option<&str>) -> ArchivedFilter {
    match value {
        Some("only") => ArchivedFilter::Only,
        Some("include") => ArchivedFilter::Include,
        _ => ArchivedFilter::Active,
    }
}

fn public_profiles(store: &Store) -> Result<Vec<ProfileView>, HttpError> {
    store
        .repositories()
        .profiles()
        .list()?
        .iter()
        .map(|profile| Ok(crate::profiles::public_profile(profile)))
        .collect()
}

/// What a list row shows as its name: the title, or the prompt without one.
fn row_label(alias: &str) -> String {
    format!(
        "(CASE WHEN TRIM(COALESCE({alias}title,'')) <> '' THEN {alias}title ELSE {alias}prompt END)"
    )
}

fn search_pattern(query: &StateQuery) -> Option<String> {
    let search = query.search.as_deref()?.trim();
    (!search.is_empty()).then(|| format!("%{}%", escape_like(search)))
}

fn searches_requests(query: &StateQuery) -> bool {
    query.search_requests.as_deref() == Some("1")
}

/// The conditions a summary read and its per-group counts both select on, so a
/// group's total always matches the rows the same filters would return.
fn summary_filter(
    query: &StateQuery,
    alias: &str,
) -> Result<(Vec<String>, Vec<String>), HttpError> {
    let mut clauses = vec![format!("{alias}kind='delegated'")];
    let mut values = Vec::new();
    match archived_filter(query.archived.as_deref()) {
        ArchivedFilter::Active => clauses.push(format!("{alias}archived_at IS NULL")),
        ArchivedFilter::Only => clauses.push(format!("{alias}archived_at IS NOT NULL")),
        ArchivedFilter::Include => {}
    }
    if let Some(state) = &query.state {
        serde_json::from_value::<TaskState>(Value::String(state.clone()))
            .map_err(|_| HttpError::bad_request(format!("unknown task state: {state}")))?;
        clauses.push(format!("{alias}state=?"));
        values.push(state.clone());
    }
    if let Some(since) = &query.created_since {
        clauses.push(format!("{alias}created_at>=?"));
        values.push(since.clone());
    }
    // A range rather than LIKE, so the lookup stays on the primary key.
    if let Some(prefix) = &query.id_prefix {
        clauses.push(format!("{alias}id>=? AND {alias}id<?"));
        values.extend([prefix.clone(), format!("{prefix}{}", char::MAX)]);
    }
    if let Some(project) = &query.project {
        clauses.push(format!("COALESCE({alias}origin_cwd,{alias}cwd)=?"));
        values.push(project.clone());
    }
    if let Some(pattern) = search_pattern(query) {
        let label = row_label(alias);
        if searches_requests(query) {
            clauses.push(format!(
                "({label} LIKE ? ESCAPE '\\' OR {alias}prompt LIKE ? ESCAPE '\\')"
            ));
            values.push(pattern.clone());
        } else {
            clauses.push(format!("{label} LIKE ? ESCAPE '\\'"));
        }
        values.push(pattern);
    }
    Ok((clauses, values))
}

fn escape_like(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// True totals per group for a summary read's filters, counted in SQL. The
/// parent grouping walks the parent chain with a depth guard and roots each
/// task in the filtered set, matching how the sidebar nests rows.
fn group_counts(store: &Store, query: &StateQuery) -> Result<BTreeMap<String, u64>, HttpError> {
    let (clauses, values) = summary_filter(query, "")?;
    let where_sql = clauses.join(" AND ");
    let (alias_clauses, alias_values) = summary_filter(query, "t.")?;
    let alias_where = alias_clauses.join(" AND ");
    store
        .with_connection(|connection| {
            let mut counts = BTreeMap::new();
            match query.group.as_deref().unwrap_or("none") {
                "status" => {
                    let sql = format!(
                        "SELECT state,COUNT(*) FROM tasks WHERE {where_sql} GROUP BY state"
                    );
                    let mut statement = connection.prepare(&sql)?;
                    let rows = statement.query_map(rusqlite::params_from_iter(&values), |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?.max(0) as u64))
                    })?;
                    for row in rows {
                        let (id, count) = row?;
                        counts.insert(id, count);
                    }
                }
                "project" => {
                    let sql = format!(
                        "SELECT COALESCE(origin_cwd,cwd),COUNT(*) FROM tasks WHERE {where_sql} GROUP BY COALESCE(origin_cwd,cwd)"
                    );
                    let mut statement = connection.prepare(&sql)?;
                    let rows = statement.query_map(rusqlite::params_from_iter(&values), |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?.max(0) as u64))
                    })?;
                    for row in rows {
                        let (id, count) = row?;
                        counts.insert(id, count);
                    }
                }
                "parent" => {
                    let sql = format!(
                        "WITH RECURSIVE tree(id,root_id,depth) AS (\
                           SELECT t.id,t.id,0 FROM tasks t WHERE {alias_where} \
                           AND (t.parent_task_id IS NULL OR t.parent_task_id NOT IN (SELECT id FROM tasks WHERE {where_sql})) \
                           UNION ALL \
                           SELECT t.id,tree.root_id,tree.depth+1 FROM tasks t JOIN tree ON t.parent_task_id=tree.id \
                           WHERE {alias_where} AND tree.depth<32\
                         ) SELECT root_id,COUNT(*) FROM tree GROUP BY root_id"
                    );
                    let mut parent_values = alias_values.clone();
                    parent_values.extend(values.iter().cloned());
                    parent_values.extend(alias_values);
                    let mut statement = connection.prepare(&sql)?;
                    let rows =
                        statement.query_map(rusqlite::params_from_iter(&parent_values), |row| {
                            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?.max(0) as u64))
                        })?;
                    for row in rows {
                        let (id, count) = row?;
                        counts.insert(id, count);
                    }
                }
                _ => {
                    let sql = format!("SELECT COUNT(*) FROM tasks WHERE {where_sql}");
                    let count: i64 = connection.query_row(
                        &sql,
                        rusqlite::params_from_iter(&values),
                        |row| row.get(0),
                    )?;
                    counts.insert("all".into(), count.max(0) as u64);
                }
            }
            Ok(counts)
        })
        .map_err(HttpError::from)
}

/// The SQL form of `needs_you`.
const NEEDS_YOU: &str = "(archived_at IS NULL AND state IN ('needs_input','blocked','failed'))";

/// Whether an unarchived task waits on the owner: a question, or a stop.
fn needs_you(task: &Task) -> bool {
    task.archived_at.is_none()
        && matches!(
            task.state,
            TaskState::NeedsInput | TaskState::Blocked | TaskState::Failed
        )
}

fn list_tasks(
    store: &Store,
    query: &StateQuery,
    summary: bool,
    limit: u64,
) -> Result<(Value, bool), HttpError> {
    let (clauses, mut values) = summary_filter(query, "")?;
    let filter = clauses.join(" AND ");
    let include_needs_you = summary && query.include_needs_you.as_deref() == Some("1");
    let row_limit = if summary { limit + 1 } else { 200 };
    let columns = if summary {
        LIST_COLUMNS.replace("{prompt}", "prompt")
    } else {
        TASK_COLUMNS.to_owned()
    };
    let newest_first = "ORDER BY updated_at DESC,id DESC";
    let sql = if include_needs_you {
        values.extend(values.clone());
        // One statement, so a task that changes state meanwhile is read once.
        format!(
            "SELECT * FROM (SELECT {columns} FROM tasks WHERE {filter} AND NOT {NEEDS_YOU} {newest_first} LIMIT {row_limit}) \
             UNION ALL SELECT {columns} FROM tasks WHERE {filter} AND {NEEDS_YOU} {newest_first}"
        )
    } else if let Some(pattern) = search_pattern(query).filter(|_| searches_requests(query)) {
        values.push(pattern);
        // Ranked before the limit, so newer request matches never push out an older title.
        format!(
            "SELECT {columns} FROM tasks WHERE {filter} \
             ORDER BY archived_at IS NOT NULL,{} LIKE ? ESCAPE '\\' DESC,updated_at DESC,id DESC LIMIT {row_limit}",
            row_label("")
        )
    } else {
        format!("SELECT {columns} FROM tasks WHERE {filter} {newest_first} LIMIT {row_limit}")
    };
    store
        .with_connection(|connection| {
            let mut statement = connection.prepare(&sql)?;
            let rows = statement
                .query_map(rusqlite::params_from_iter(&values), task_from_row)?
                .collect::<Result<Vec<_>, _>>()?;
            let mut tasks = Vec::with_capacity(rows.len());
            let mut room = limit;
            let mut has_more = false;
            for task in rows {
                if include_needs_you && needs_you(&task) {
                    tasks.push(task);
                } else if room > 0 {
                    room -= 1;
                    tasks.push(task);
                } else {
                    has_more = summary;
                }
            }
            attach_task_read_fields(connection, &mut tasks)?;
            let selected = tasks.into_iter();
            let value = if summary {
                Value::Array(
                    selected
                        .map(|task| serde_json::to_value(task_summary(&task)).unwrap())
                        .map(|mut value| {
                            if let Some(object) = value.as_object_mut() {
                                object.remove("sessionId");
                            }
                            value
                        })
                        .collect(),
                )
            } else {
                Value::Array(
                    selected
                        .map(|task| serde_json::to_value(task).unwrap())
                        .collect(),
                )
            };
            Ok((value, has_more))
        })
        .map_err(HttpError::from)
}

pub(crate) fn load_task(store: &Store, id: &str) -> Result<Option<Task>, HttpError> {
    store
        .with_connection(|connection| Ok(load_task_with_connection(connection, id)?))
        .map_err(HttpError::from)
}

fn load_task_with_connection(connection: &Connection, id: &str) -> rusqlite::Result<Option<Task>> {
    let mut task = connection
        .query_row(
            &format!("SELECT {TASK_COLUMNS} FROM tasks WHERE id=?"),
            [id],
            task_from_row,
        )
        .optional()?;
    if let Some(task) = &mut task {
        attach_task_read_fields(connection, std::slice::from_mut(task))?;
        attach_task_timing(connection, task)?;
        attach_task_dependencies(connection, task)?;
        task.queued_follow_up_items = follow_up_items(connection, &task.id)?;
    }
    Ok(task)
}

/// The instructions waiting behind one task, oldest first. The task view shows
/// them; the list view carries only the count.
fn follow_up_items(
    connection: &Connection,
    task_id: &str,
) -> rusqlite::Result<Option<Vec<String>>> {
    let mut statement = connection
        .prepare("SELECT instruction FROM task_follow_ups WHERE task_id=? ORDER BY id")?;
    let items = statement
        .query_map([task_id], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok((!items.is_empty()).then_some(items))
}

/// `TASK_COLUMNS` with output, shipped prompt, attempts, transport, and
/// attachments read as empty; `{prompt}` becomes the prompt, its opening, or an
/// empty string.
const LIST_COLUMNS: &str = "id,kind,profile_id,model,{prompt},NULL,cwd,branch,origin_cwd,worktree_path,worktree_branch,NULL,state,'',error,question,parent_task_id,orchestrator_id,caller_id,scope_json,grant_id,allow_questions,timeout_ms,effort,effort_actual,tldr,title,session_id,completion_json,NULL,cost_usd,cost_usd_estimated,turns,archived_at,created_at,updated_at,can_delegate,NULL,NULL,worktree_from,worktree_base";

/// Tasks for a list view, read through `LIST_COLUMNS`.
pub fn list_task_rows(
    store: &Store,
    query: &TaskListQuery,
    prompt_chars: usize,
) -> Result<Vec<Task>, HttpError> {
    let (clauses, values) = oga_store::task_list_filter(query);
    let order = if query.order == Some(ListOrder::Oldest) {
        "ASC"
    } else {
        "DESC"
    };
    let limit = query
        .limit
        .map_or_else(String::new, |limit| format!(" LIMIT {limit}"));
    task_rows(
        store,
        &format!(
            "{} ORDER BY updated_at {order},id {order}{limit}",
            clauses.join(" AND ")
        ),
        &values,
        prompt_chars,
    )
}

/// The same rows as `list_task_rows` for tasks picked by id, in the order given.
pub fn task_rows_by_id(
    store: &Store,
    ids: &[String],
    prompt_chars: usize,
) -> Result<Vec<Task>, HttpError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut rows = task_rows(
        store,
        &format!(
            "id IN ({})",
            std::iter::repeat_n("?", ids.len())
                .collect::<Vec<_>>()
                .join(",")
        ),
        ids,
        prompt_chars,
    )?;
    rows.sort_by_key(|task| ids.iter().position(|id| *id == task.id));
    Ok(rows)
}

fn task_rows(
    store: &Store,
    condition: &str,
    values: &[String],
    prompt_chars: usize,
) -> Result<Vec<Task>, HttpError> {
    let prompt = if prompt_chars == 0 {
        "''".to_owned()
    } else {
        format!("substr(prompt,1,{prompt_chars})")
    };
    let sql = format!(
        "SELECT {} FROM tasks WHERE {condition}",
        LIST_COLUMNS.replace("{prompt}", &prompt)
    );
    store
        .with_connection(|connection| {
            let mut statement = connection.prepare(&sql)?;
            let mut tasks = statement
                .query_map(rusqlite::params_from_iter(values), task_from_row)?
                .collect::<Result<Vec<_>, _>>()?;
            attach_task_read_fields(connection, &mut tasks)?;
            Ok(tasks)
        })
        .map_err(HttpError::from)
}

/// Reads the follow-up counts and holds for a whole page of tasks in two
/// queries rather than two per task. Both tables hold a handful of rows —
/// a page of two hundred tasks was costing four hundred round trips to read
/// them.
fn attach_task_read_fields(
    connection: &rusqlite::Connection,
    tasks: &mut [Task],
) -> rusqlite::Result<()> {
    if tasks.is_empty() {
        return Ok(());
    }
    let mut counts = BTreeMap::<String, u64>::new();
    let mut statement =
        connection.prepare("SELECT task_id,COUNT(*) FROM task_follow_ups GROUP BY task_id")?;
    for row in statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?))
    })? {
        let (task_id, count) = row?;
        counts.insert(task_id, count);
    }

    let mut holds = BTreeMap::<String, TaskHoldView>::new();
    let mut statement = connection.prepare(
        "SELECT task_id,verb,start_at,await_profile,await_model,args_json,note,expires_at,next_check_at FROM task_holds",
    )?;
    for row in statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, hold_view_from_row_offset(row, 1)?))
    })? {
        let (task_id, hold) = row?;
        holds.insert(task_id, hold);
    }

    for task in tasks {
        task.queued_follow_ups = counts.get(&task.id).copied().filter(|count| *count > 0);
        task.hold = holds.get(&task.id).cloned();
        attach_task_timing(connection, task)?;
    }
    Ok(())
}

/// `first` is the column the hold's own fields start at, so a query that
/// selects the task id alongside them can share this reader.
fn hold_view_from_row_offset(row: &Row<'_>, first: usize) -> rusqlite::Result<TaskHoldView> {
    let verb: String = row.get(first)?;
    let start_at: Option<String> = row.get(first + 1)?;
    let await_profile: Option<String> = row.get(first + 2)?;
    let await_model: Option<String> = row.get(first + 3)?;
    let args: String = row.get(first + 4)?;
    let note: String = row.get(first + 5)?;
    let expires_at: String = row.get(first + 6)?;
    let next_check_at: String = row.get(first + 7)?;
    let args: Value = serde_json::from_str(&args).unwrap_or_default();
    let kind = if args.get("scheduled") == Some(&Value::Bool(true)) {
        oga_domain::HoldViewKind::Time
    } else if verb == "delegate" || args.get("rearm").is_some() {
        oga_domain::HoldViewKind::Dependency
    } else if args.get("restart").is_some() {
        oga_domain::HoldViewKind::Restart
    } else if args.get("network").is_some() {
        oga_domain::HoldViewKind::Network
    } else if await_profile.is_some() || await_model.is_some() {
        oga_domain::HoldViewKind::ProfileAvailable
    } else {
        oga_domain::HoldViewKind::Time
    };
    let waiting_on = if kind == oga_domain::HoldViewKind::Dependency {
        // A title can hold the closing words itself, so the last ones end the names.
        let (note, ending) = match note.strip_prefix("rearmed: ") {
            Some(note) => (note, " to complete again"),
            None => (note.as_str(), " to finish"),
        };
        note.strip_prefix("waiting for ")
            .map(|names| names.rsplit_once(ending).map_or(names, |(names, _)| names))
            .map(str::to_owned)
    } else {
        match (await_profile, await_model) {
            (Some(profile), Some(model)) => Some(format!("{profile}/{model}")),
            (Some(profile), None) => Some(profile),
            (None, Some(model)) => Some(model),
            (None, None) => None,
        }
    };
    Ok(TaskHoldView {
        kind,
        // A wait without a scheduled start still has an expected pick-up: the
        // next look. Callers show one time either way.
        until: start_at.or(Some(next_check_at)),
        waiting_on,
        note,
        expires_at,
    })
}

fn task_from_row(row: &Row<'_>) -> rusqlite::Result<Task> {
    let kind = decode_json::<TaskKind>(&format!("\"{}\"", row.get::<_, String>(1)?), 1)?;
    let state = decode_json::<TaskState>(&format!("\"{}\"", row.get::<_, String>(12)?), 12)?;
    let scope = decode_json::<oga_domain::TaskScope>(&row.get::<_, String>(19)?, 19)?;
    let completion = row
        .get::<_, Option<String>>(28)?
        .map(|value| decode_json::<TaskCompletion>(&value, 28))
        .transpose()?;
    let attempts = row
        .get::<_, Option<String>>(29)?
        .map(|value| decode_json(&value, 29))
        .transpose()?
        .unwrap_or_default();
    let worktree = match (
        row.get::<_, Option<String>>(8)?,
        row.get::<_, Option<String>>(9)?,
        row.get::<_, Option<String>>(10)?,
    ) {
        (Some(origin_cwd), Some(path), Some(branch)) => Some(TaskWorktree {
            origin_cwd,
            path,
            branch,
            links: row
                .get::<_, Option<String>>(11)?
                .map(|value| decode_json(&value, 11))
                .transpose()?,
            from: row.get(39)?,
            base: row.get(40)?,
        }),
        _ => None,
    };
    let worktree_label = worktree.as_ref().map(|worktree| {
        oga_worktree::worktree_label(Path::new(&worktree.origin_cwd), Path::new(&worktree.path))
    });
    Ok(Task {
        id: row.get(0)?,
        kind: Some(kind),
        profile_id: row.get(2)?,
        model: row.get(3)?,
        prompt: row.get(4)?,
        shipped_prompt: row.get(5)?,
        cwd: row.get(6)?,
        branch: row.get(7)?,
        worktree,
        worktree_label,
        state,
        output: row.get(13)?,
        error: row.get(14)?,
        question: row.get(15)?,
        parent_task_id: row.get(16)?,
        orchestrator_id: row.get(17)?,
        scope,
        grant_id: row.get(20)?,
        can_delegate: row.get::<_, i64>(36)? != 0,
        timeout_ms: row.get(22)?,
        effort: row.get(23)?,
        effort_actual: row.get(24)?,
        tldr: row.get(25)?,
        title: row.get(26)?,
        session_id: row.get(27)?,
        transport: row
            .get::<_, Option<String>>(37)?
            .map(|value| decode_json(&value, 37))
            .transpose()?,
        completion,
        attachments: row
            .get::<_, Option<String>>(38)?
            .map(|value| decode_json(&value, 38))
            .transpose()?
            .unwrap_or_default(),
        attempts,
        cost_usd: row.get(30)?,
        cost_usd_estimated: row.get::<_, Option<i64>>(31)?.unwrap_or(0) != 0,
        turns: row.get(32)?,
        archived_at: row.get(33)?,
        created_at: row.get(34)?,
        updated_at: row.get(35)?,
        duration_ms: 0,
        running_since: None,
        ..Task::default()
    })
}

fn decode_json<T: DeserializeOwned>(value: &str, column: usize) -> rusqlite::Result<T> {
    serde_json::from_str(value).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

fn task_summary(task: &Task) -> TaskSummary {
    TaskSummary {
        id: task.id.clone(),
        profile_id: task.profile_id.clone(),
        model: task.model.clone(),
        cwd: task.cwd.clone(),
        origin_cwd: task
            .worktree
            .as_ref()
            .map(|worktree| worktree.origin_cwd.clone()),
        branch: task.effective_branch().map(str::to_owned),
        worktree_label: task.worktree_label.clone(),
        state: task.state,
        prompt_preview: task
            .prompt
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(240)
            .collect(),
        tldr: task.tldr.clone(),
        title: task.title.clone(),
        created_at: task.created_at.clone(),
        updated_at: task.updated_at.clone(),
        duration_ms: task.duration_ms,
        running_since: task.running_since.clone(),
        error: task
            .error
            .as_ref()
            .map(|error| error.chars().take(500).collect()),
        question: task.question.clone(),
        parent_task_id: task.parent_task_id.clone(),
        orchestrator_id: task.orchestrator_id.clone(),
        grant_id: task.grant_id.clone(),
        session_id: task.session_id.clone(),
        scope: task
            .completion
            .as_ref()
            .and_then(|completion| completion.suggested_scope.as_ref())
            .map(|_| task.scope.clone()),
        completion: task.completion.clone(),
        cost_usd: task.cost_usd,
        cost_usd_estimated: task.cost_usd_estimated,
        archived_at: task.archived_at.clone(),
        hold: task.hold.clone(),
    }
}

fn read_events_with_connection(
    connection: &Connection,
    task_id: &str,
    query: &EventQuery,
) -> rusqlite::Result<Vec<TaskEvent>> {
    let tail = query.last.is_some() || query.before.is_some();
    let limit = query.limit.unwrap_or(5_000).clamp(1, 5_000) as i64;
    let rows = if tail {
        let before = query.before.unwrap_or(0);
        let count = query.last.unwrap_or(5_000).clamp(1, 5_000) as i64;
        let mut statement = if before > 0 {
            connection.prepare(
                "SELECT id,task_id,event_type,state,payload,created_at,turn_id FROM task_events WHERE task_id=? AND id<? ORDER BY id DESC LIMIT ?",
            )?
        } else {
            connection.prepare(
                "SELECT id,task_id,event_type,state,payload,created_at,turn_id FROM task_events WHERE task_id=? ORDER BY id DESC LIMIT ?",
            )?
        };
        let rows = if before > 0 {
            statement
                .query_map(params![task_id, before, count], event_from_row)?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            statement
                .query_map(params![task_id, count], event_from_row)?
                .collect::<Result<Vec<_>, _>>()?
        };
        rows.into_iter().rev().collect()
    } else {
        let after = query.after.unwrap_or(0);
        let count = limit + 1;
        let mut statement = connection.prepare(
            "SELECT id,task_id,event_type,state,payload,created_at,turn_id FROM task_events WHERE task_id=? AND id>? ORDER BY id LIMIT ?",
        )?;
        statement
            .query_map(params![task_id, after, count], event_from_row)?
            .collect::<Result<Vec<_>, _>>()?
    };
    Ok(rows)
}

/// Earlier events of the tool calls a page updates but does not open. An ACP
/// update names only what changed, so it cannot be read without them.
fn earlier_call_events_with_connection(
    connection: &Connection,
    task_id: &str,
    events: &[TaskEvent],
) -> rusqlite::Result<Vec<TaskEvent>> {
    let Some(first_id) = events.first().map(|event| event.id) else {
        return Ok(Vec::new());
    };
    let call_id = |event: &TaskEvent| {
        event
            .payload
            .get("toolCallId")
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let opened: HashSet<String> = events
        .iter()
        .filter(|event| event.kind == "agent.tool_call")
        .filter_map(call_id)
        .collect();
    let unopened: BTreeSet<String> = events
        .iter()
        .filter(|event| event.kind == "agent.tool_call_update")
        .filter_map(call_id)
        .filter(|id| !opened.contains(id))
        .collect();
    let mut opener = connection.prepare_cached(
        "SELECT id FROM task_events WHERE task_id=? AND id<? AND event_type='agent.tool_call' AND json_extract(payload,'$.toolCallId')=? ORDER BY id DESC LIMIT 1",
    )?;
    let mut rest = connection.prepare_cached(
        "SELECT id,task_id,event_type,state,payload,created_at,turn_id FROM task_events WHERE task_id=? AND id>=? AND id<? AND event_type IN ('agent.tool_call','agent.tool_call_update') AND json_extract(payload,'$.toolCallId')=? ORDER BY id",
    )?;
    let mut earlier = Vec::new();
    for id in unopened {
        let Some(opened_at) = opener
            .query_row(params![task_id, first_id, id], |row| row.get::<_, i64>(0))
            .optional()?
        else {
            continue;
        };
        for event in rest.query_map(params![task_id, opened_at, first_id, id], event_from_row)? {
            earlier.push(event?);
        }
    }
    earlier.sort_by_key(|event| event.id);
    Ok(earlier)
}

/// The Codex subagent items recorded before a page in the turn it starts in.
/// Codex only counts its subagents, so a row that settles them needs them all.
fn earlier_subagent_events_with_connection(
    connection: &Connection,
    task_id: &str,
    provider: Provider,
    events: &[TaskEvent],
) -> rusqlite::Result<Vec<TaskEvent>> {
    let Some(first_id) = events.first().map(|event| event.id) else {
        return Ok(Vec::new());
    };
    // A task handed off since still shows the items Codex recorded.
    let ran_on_codex = provider == Provider::Codex
        || events
            .iter()
            .any(|event| event.kind.starts_with("agent.item."));
    if !ran_on_codex || !events.iter().any(oga_events::settles_subagents) {
        return Ok(Vec::new());
    }
    let turn_id = connection
        .prepare_cached(
            "SELECT turn_id FROM task_events WHERE task_id=? AND id<? AND turn_id IS NOT NULL ORDER BY id DESC LIMIT 1",
        )?
        .query_row(params![task_id, first_id], |row| row.get::<_, i64>(0))
        .optional()?;
    connection
        .prepare_cached(
            "SELECT id,task_id,event_type,state,payload,created_at,turn_id FROM task_events WHERE task_id=? AND id<? AND turn_id=? AND event_type='agent.item.completed' AND json_extract(payload,'$.item.type') IN ('collab_tool_call','sub_agent_activity') ORDER BY id",
        )?
        .query_map(params![task_id, first_id, turn_id], event_from_row)?
        .collect()
}

fn event_from_row(row: &Row<'_>) -> rusqlite::Result<TaskEvent> {
    let state = decode_json::<TaskState>(&format!("\"{}\"", row.get::<_, String>(3)?), 3)?;
    let payload = decode_json::<BTreeMap<String, Value>>(&row.get::<_, String>(4)?, 4)?;
    Ok(TaskEvent {
        id: row.get(0)?,
        task_id: row.get(1)?,
        kind: row.get(2)?,
        state,
        payload,
        created_at: row.get(5)?,
        turn_id: row.get(6)?,
    })
}

fn has_event_before_with_connection(
    connection: &Connection,
    task_id: &str,
    id: i64,
) -> rusqlite::Result<bool> {
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_events WHERE task_id=? AND id<?)",
        params![task_id, id],
        |row| row.get(0),
    )
}

pub(crate) fn list_profile_failures(store: &Store) -> Result<Vec<ProfileFailure>, HttpError> {
    store
        .with_connection(|connection| {
            let mut statement = connection.prepare(
                "SELECT profile_id,code,message,failed_at,consecutive_failures,retry_at,model FROM profile_failures ORDER BY profile_id,model",
            )?;
            Ok(statement
                .query_map([], |row| {
                    let code = decode_json::<FailureCode>(
                        &format!("\"{}\"", row.get::<_, String>(1)?),
                        1,
                    )?;
                    let model = row.get::<_, String>(6)?;
                    let model = (!model.is_empty()).then_some(model);
                    Ok(ProfileFailure {
                        profile_id: row.get(0)?,
                        code,
                        message: row.get(2)?,
                        failed_at: row.get(3)?,
                        consecutive_failures: row.get(4)?,
                        retry_at: row.get(5)?,
                        model,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .map_err(HttpError::from)
}

fn list_grants(store: &Store) -> Result<Vec<ScopeGrant>, HttpError> {
    store
        .with_connection(|connection| {
            let mut statement = connection.prepare(
                "SELECT id,cwd,profile_id,scope_json,created_at,last_used_at,use_count FROM scope_grants ORDER BY last_used_at DESC,id",
            )?;
            Ok(statement
                .query_map([], |row| {
                    Ok(ScopeGrant {
                        id: row.get(0)?,
                        cwd: row.get(1)?,
                        profile_id: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        scope: decode_json(&row.get::<_, String>(3)?, 3)?,
                        created_at: row.get(4)?,
                        last_used_at: row.get(5)?,
                        use_count: row.get(6)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .map_err(HttpError::from)
}

fn list_memory_projects(store: &Store) -> Result<Vec<MemoryProject>, HttpError> {
    store
        .with_connection(|connection| {
            let mut statement = connection.prepare(
                "SELECT cwd,COUNT(*),COALESCE(SUM(length(value)),0),MAX(updated_at) FROM memories WHERE cwd <> '' GROUP BY cwd ORDER BY cwd",
            )?;
            Ok(statement
                .query_map([], |row| {
                    Ok(MemoryProject {
                        cwd: row.get(0)?,
                        count: row.get(1)?,
                        chars: row.get(2)?,
                        updated_at: row.get(3)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .map_err(HttpError::from)
}

fn spend_totals(store: &Store) -> Result<SpendTotals, HttpError> {
    let now = now_iso();
    let since_ms = oga_routing::now_ms().saturating_sub(24 * 60 * 60 * 1_000);
    let since = oga_routing::format_rfc3339_ms(since_ms);
    store
        .repositories()
        .spend()
        .totals(&since, &now, 24 * 60 * 60 * 1_000)
        .map_err(HttpError::from)
}

fn now_iso() -> String {
    oga_routing::format_rfc3339_ms(oga_routing::now_ms())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::http::StatusCode;

    use super::run_read_with_timeout;

    #[tokio::test]
    async fn a_stuck_read_times_out_instead_of_hanging_forever() {
        let result: Result<(), super::HttpError> =
            run_read_with_timeout(Duration::from_millis(20), || {
                std::thread::sleep(Duration::from_millis(200));
                Ok(())
            })
            .await;

        let error = result.expect_err("a read stuck behind the connection lock must fail");
        assert_eq!(error.status, StatusCode::GATEWAY_TIMEOUT);
    }
}
