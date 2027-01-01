use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode},
};
use http_body_util::BodyExt;
use oga_domain::{
    MemoryEntry, Profile, Provider, Task, TaskEvent, TaskKind, TaskScope, TaskState, VERSION,
};
use oga_http::{HttpState, router};
use oga_runner::ProviderRunner;
use oga_service::{DispatchRequest, Dispatcher};
use oga_store::Store;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

/// A model is unavailable until someone turns it on. These routes are about
/// what happens once one is, so the fixtures switch theirs on everywhere.
fn switch_on(store: &Store, profile_id: &str, model: &str) {
    store
        .repositories()
        .settings()
        .put(
            &oga_config::canonical_cwd(oga_config::global_cwd())
                .display()
                .to_string(),
            oga_config::MODEL_SETTINGS_KEY,
            &json!({ "profiles": { profile_id: { "modelEnabled": { model: true } } } }).to_string(),
            "2026-01-01T00:00:00.000Z",
        )
        .expect("model settings");
}

struct Fixture {
    _directory: TempDir,
    cwd: String,
    store: Arc<Store>,
    router: Router,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().expect("temporary directory");
        let database = directory.path().join("oga.db");
        let store = Arc::new(Store::open_writable(database).expect("store"));
        let cwd = directory.path().display().to_string();
        let profile = Profile {
            id: "profile".into(),
            label: "Test Profile".into(),
            provider: Provider::Antigravity,
            default_model: "fake".into(),
            enabled: true,
            env: BTreeMap::from([
                (String::from("SECRET_TOKEN"), String::from("secret")),
                (String::from("PATH"), String::from("/missing")),
            ]),
            capabilities: vec!["review".into()],
            command: None,
        };
        store
            .repositories()
            .profiles()
            .insert(&profile, "2026-01-01T00:00:00.000Z")
            .expect("profile insert");
        store
            .repositories()
            .tasks()
            .insert(&Task {
                id: "task".into(),
                kind: Some(TaskKind::Delegated),
                profile_id: profile.id,
                model: "fake".into(),
                prompt: "inspect the fixture".into(),
                cwd: cwd.clone(),
                state: TaskState::Completed,
                created_at: "2026-01-01T00:00:00.000Z".into(),
                updated_at: "2026-01-01T00:01:00.000Z".into(),
                output: "finished".into(),
                scope: TaskScope {
                    read: vec!["**".into()],
                    write: vec!["**".into()],
                },
                can_delegate: false,
                tldr: Some("fixture task".into()),
                title: Some("Fixture task".into()),
                session_id: Some("session".into()),
                ..Task::default()
            })
            .expect("task insert");
        store
            .repositories()
            .events()
            .append(&TaskEvent {
                id: 0,
                task_id: "task".into(),
                kind: "created".into(),
                state: TaskState::Completed,
                payload: BTreeMap::from([(String::from("title"), json!("Task queued"))]),
                created_at: "2026-01-01T00:00:30.000Z".into(),
                turn_id: None,
            })
            .expect("event insert");
        store
            .repositories()
            .turns()
            .start("task", 1, "2026-01-01T00:00:00.000Z")
            .expect("turn insert");
        switch_on(&store, "profile", "fake");
        Self {
            _directory: directory,
            cwd,
            store: store.clone(),
            router: router(HttpState::new(store)),
        }
    }

    fn insert_task(&self, task: &Task) {
        self.store
            .repositories()
            .tasks()
            .insert(task)
            .expect("task insert");
    }

    fn canonical_cwd(&self) -> String {
        std::fs::canonicalize(&self.cwd)
            .expect("canonicalize fixture cwd")
            .display()
            .to_string()
    }

    /// The fixture's folder as a git repository, which is what a lookup
    /// answers for.
    fn repository_cwd(&self) -> String {
        git_init(std::path::Path::new(&self.cwd));
        self.canonical_cwd()
    }

    fn write_source(&self, path: &str, body: &str) {
        let absolute = std::path::Path::new(&self.cwd).join(path);
        std::fs::create_dir_all(absolute.parent().expect("source parent"))
            .expect("source directory is creatable");
        std::fs::write(absolute, body).expect("source fixture writes");
    }

    fn router_recording_opens(&self, opened: &Arc<Mutex<Vec<PathBuf>>>) -> Router {
        let opened = opened.clone();
        router(
            HttpState::new(self.store.clone()).with_opener(Arc::new(move |path: &Path| {
                opened.lock().expect("opened lock").push(path.to_path_buf());
                Ok(())
            })),
        )
    }

    fn opened(&self, opened: &Arc<Mutex<Vec<PathBuf>>>) -> Vec<PathBuf> {
        opened.lock().expect("opened lock").clone()
    }
}

fn git_init(path: &std::path::Path) {
    let output = Command::new("git")
        .arg("-C")
        .arg(path)
        .args(["init", "--quiet"])
        .output()
        .expect("git is installed");
    assert!(output.status.success(), "git init: {output:?}");
}

async fn request(
    router: &Router,
    method: Method,
    uri: &str,
    body: Body,
) -> axum::response::Response {
    router
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .body(body)
                .expect("request"),
        )
        .await
        .expect("response")
}

async fn json_response(response: axum::response::Response) -> (StatusCode, Value) {
    assert_eq!(
        response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("application/json;charset=utf-8")
    );
    let status = response.status();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (status, serde_json::from_slice(&body).expect("JSON body"))
}

async fn sse_frames(response: axum::response::Response, count: usize) -> Vec<(String, Value)> {
    let mut body = response.into_body();
    let mut buffer = String::new();
    let mut frames = Vec::new();
    while frames.len() < count {
        let Some(frame) = body.frame().await else {
            break;
        };
        let frame = frame.expect("SSE frame");
        let Ok(data) = frame.into_data() else {
            continue;
        };
        buffer.push_str(&String::from_utf8_lossy(&data));
        while let Some(end) = buffer.find("\n\n") {
            let block = buffer[..end].to_owned();
            buffer.drain(..end + 2);
            let event = block
                .lines()
                .find_map(|line| line.strip_prefix("event: "))
                .expect("SSE event")
                .to_owned();
            let data = block
                .lines()
                .find_map(|line| line.strip_prefix("data: "))
                .map(|value| serde_json::from_str(value).expect("SSE JSON"))
                .expect("SSE data");
            frames.push((event, data));
            if frames.len() == count {
                break;
            }
        }
    }
    frames
}

#[tokio::test]
async fn read_routes() {
    let fixture = Fixture::new();
    fixture
        .store
        .repositories()
        .memories()
        .upsert(
            &MemoryEntry {
                cwd: fixture.cwd.clone(),
                key: "rule".into(),
                value: "value".into(),
                version: 1,
                created_at: "2026-01-01T00:00:00.000Z".into(),
                updated_at: "2026-01-01T00:00:00.000Z".into(),
            },
            None,
        )
        .expect("memory insert");

    let (status, health) =
        json_response(request(&fixture.router, Method::GET, "/health", Body::empty()).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        health,
        json!({
            "status": "ok",
            "version": VERSION,
            "mcpContractVersion": oga_domain::MCP_CONTRACT_VERSION,
            "build": "dev",
            "stale": false
        })
    );

    let (status, task) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/tasks/task",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(task["id"], "task");
    assert_eq!(task["kind"], "delegated");
    assert_eq!(task["state"], "completed");
    assert_eq!(task["output"], "finished");
    assert!(task.get("queuedFollowUps").is_none());

    let (status, turns) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/tasks/task/turns",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(turns["turns"].as_array().expect("turns").len(), 1);

    let (status, events) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/tasks/task/events",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(events.as_array().expect("event list").len(), 1);
    assert_eq!(events[0]["type"], "created");
    assert_eq!(events[0]["title"], "Task queued");

    let (status, combined) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/tasks/task/events?last=1&includeTask=1",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(combined["task"]["id"], "task");
    assert_eq!(combined["taskUpdatedAt"], "2026-01-01T00:01:00.000Z");

    let (status, unchanged) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/tasks/task/events?last=1&includeTask=1&taskUpdatedAt=2026-01-01T00:01:00.000Z",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(unchanged.get("task").is_none());
    assert_eq!(unchanged["taskUpdatedAt"], "2026-01-01T00:01:00.000Z");

    let (status, state) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/state?view=summary&compact=1",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(state["profiles"][0]["env"]["SECRET_TOKEN"], "••••••••");
    assert_eq!(state["tasks"][0]["promptPreview"], "inspect the fixture");
    assert_eq!(state["tasksHasMore"], false);
    assert!(state.get("profileFailures").is_none());
    assert_eq!(state["memoryProjects"][0]["count"], 1);
    assert!(state["spend"].is_object());

    let (status, sidebar_state) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/state?view=summary&compact=1&skipSummaryAggregates=1",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(sidebar_state["profiles"], state["profiles"]);
    assert_eq!(sidebar_state["tasks"], state["tasks"]);
    assert_eq!(sidebar_state["memoryProjects"], json!([]));
    assert_eq!(sidebar_state["spend"], Value::Null);

    let (status, missing) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/tasks/does-not-exist",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing, json!({ "error": "unknown task" }));
}

#[tokio::test]
async fn the_task_read_carries_queued_follow_ups_in_order() {
    let fixture = Fixture::new();
    let now = "2026-01-01T00:02:00.000Z";
    oga_service::queue_follow_up(
        &fixture.store,
        "task",
        TaskState::Running,
        "first follow-up",
        None,
        now,
    )
    .expect("queue first");
    oga_service::queue_follow_up(
        &fixture.store,
        "task",
        TaskState::Running,
        "second follow-up",
        None,
        now,
    )
    .expect("queue second");

    let (status, task) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/tasks/task",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(task["queuedFollowUps"], 2);
    assert_eq!(
        task["queuedFollowUpItems"],
        json!(["first follow-up", "second follow-up"])
    );
}

#[tokio::test]
async fn summary_group_counts_cover_the_filter_not_just_the_page() {
    let fixture = Fixture::new();
    let here = fixture.cwd.clone();
    let elsewhere = "/work/elsewhere".to_owned();
    let running = |id: &str, cwd: &str, updated_at: &str| Task {
        id: id.into(),
        kind: Some(TaskKind::Delegated),
        profile_id: "profile".into(),
        model: "fake".into(),
        prompt: format!("prompt {id}"),
        cwd: cwd.into(),
        state: TaskState::Running,
        created_at: "2026-01-01T00:00:00.000Z".into(),
        updated_at: updated_at.into(),
        output: String::new(),
        scope: TaskScope {
            read: vec!["**".into()],
            write: vec!["**".into()],
        },
        can_delegate: false,
        ..Task::default()
    };
    fixture.insert_task(&running("run-1", &here, "2026-01-02T00:00:00.000Z"));
    fixture.insert_task(&running("run-2", &here, "2026-01-03T00:00:00.000Z"));
    fixture.insert_task(&running("run-3", &elsewhere, "2026-01-04T00:00:00.000Z"));

    let (status, page) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/state?view=summary&compact=1&skipSummaryAggregates=1&group=status&limit=2",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["tasks"].as_array().expect("tasks").len(), 2);
    assert_eq!(page["tasksHasMore"], true);
    assert_eq!(page["groupCounts"]["running"], 3);
    assert_eq!(page["groupCounts"]["completed"], 1);

    let (status, filtered) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/state?view=summary&compact=1&skipSummaryAggregates=1&group=project&project=/work/elsewhere",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(filtered["tasks"].as_array().expect("tasks").len(), 1);
    assert_eq!(filtered["groupCounts"]["/work/elsewhere"], 1);
    assert_eq!(
        filtered["groupCounts"].as_object().expect("counts").len(),
        1
    );

    let (status, searched) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/state?view=summary&compact=1&skipSummaryAggregates=1&group=status&search=run-2",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(searched["groupCounts"]["running"], 1);
    assert_eq!(
        searched["groupCounts"].as_object().expect("counts").len(),
        1
    );
}

#[tokio::test]
async fn the_summary_lists_every_task_that_needs_the_owner_however_old() {
    let fixture = Fixture::new();
    let here = fixture.cwd.clone();
    let task = |id: &str, cwd: &str, state: TaskState, updated_at: String| Task {
        id: id.into(),
        kind: Some(TaskKind::Delegated),
        profile_id: "profile".into(),
        model: "fake".into(),
        prompt: format!("prompt {id}"),
        cwd: cwd.into(),
        state,
        created_at: "2025-01-01T00:00:00.000Z".into(),
        updated_at,
        scope: TaskScope {
            read: vec!["**".into()],
            write: vec!["src/**".into()],
        },
        ..Task::default()
    };
    let old = |minute: u32| format!("2025-01-01T00:{minute:02}:00.000Z");
    fixture.insert_task(&task("ask", &here, TaskState::NeedsInput, old(1)));
    let mut blocked = task("stuck", &here, TaskState::Blocked, old(2));
    blocked.completion = Some(oga_domain::TaskCompletion {
        blocked: true,
        code: oga_domain::CompletionCode::PermissionDenied,
        suggested_scope: Some(TaskScope {
            read: vec!["**".into()],
            write: vec!["src/**".into(), "docs/**".into()],
        }),
        exit_code: None,
        reason: None,
        stop_reason: None,
        resets_at: None,
        asserted_completion: None,
        dependency_blocked: None,
    });
    fixture.insert_task(&blocked);
    fixture.insert_task(&task(
        "broken",
        "/work/elsewhere",
        TaskState::Failed,
        old(3),
    ));
    let mut archived = task("archived", &here, TaskState::Failed, old(4));
    archived.archived_at = Some(old(5));
    fixture.insert_task(&archived);
    // One recent task needs the owner too, so it must not be listed twice.
    fixture.insert_task(&task(
        "new-ask",
        &here,
        TaskState::NeedsInput,
        "2026-02-02T00:00:00.000Z".into(),
    ));
    // With the fixture's own finished task, 61 tasks that need nobody.
    for minute in 0..60 {
        fixture.insert_task(&task(
            &format!("done-{minute:02}"),
            &here,
            TaskState::Completed,
            format!("2026-02-01T00:{minute:02}:00.000Z"),
        ));
    }

    let read = async |query: &str| {
        let (status, body) = json_response(
            request(
                &fixture.router,
                Method::GET,
                &format!("/api/state?view=summary&compact=1&skipSummaryAggregates=1&{query}"),
                Body::empty(),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        body
    };
    let ids = |body: &Value| {
        body["tasks"]
            .as_array()
            .expect("tasks")
            .iter()
            .map(|task| task["id"].as_str().expect("id").to_owned())
            .collect::<Vec<_>>()
    };

    let first = read("includeNeedsYou=1&group=status&limit=50").await;
    let listed = ids(&first);
    assert_eq!(listed.len(), 54);
    assert_eq!(listed[0], "new-ask");
    assert_eq!(listed[1], "done-59");
    assert_eq!(listed[50], "done-10");
    assert_eq!(listed[51..], ["broken", "stuck", "ask"]);
    assert_eq!(first["tasksHasMore"], true);
    assert_eq!(first["groupCounts"]["needs_input"], 2);
    assert_eq!(first["groupCounts"]["completed"], 61);
    assert_eq!(first["tasks"][52]["scope"]["write"], json!(["src/**"]));
    assert!(first["tasks"][0].get("scope").is_none());

    let second = read("includeNeedsYou=1&limit=100").await;
    let all = ids(&second);
    assert_eq!(all.len(), 65);
    assert_eq!(all.iter().collect::<BTreeSet<_>>().len(), 65);
    assert_eq!(second["tasksHasMore"], false);

    let project = read("includeNeedsYou=1&limit=50&project=/work/elsewhere").await;
    assert_eq!(ids(&project), ["broken"]);
    assert_eq!(project["tasksHasMore"], false);

    let search = read("includeNeedsYou=1&limit=1&search=stuck").await;
    assert_eq!(ids(&search), ["stuck"]);

    let archive = read("includeNeedsYou=1&limit=50&archived=only").await;
    assert_eq!(ids(&archive), ["archived"]);

    // A caller that asks for a number of tasks still gets that number.
    assert_eq!(ids(&read("limit=2").await), ["new-ask", "done-59"]);
}

#[tokio::test]
async fn searching_requests_ranks_titles_first_and_archived_tasks_last() {
    let fixture = Fixture::new();
    let task = |id: &str, prompt: &str, day: u32| Task {
        id: id.into(),
        kind: Some(TaskKind::Delegated),
        profile_id: "profile".into(),
        model: "fake".into(),
        prompt: prompt.into(),
        cwd: fixture.cwd.clone(),
        state: TaskState::Completed,
        created_at: "2025-01-01T00:00:00.000Z".into(),
        updated_at: format!("2026-02-{day:02}T00:00:00.000Z"),
        ..Task::default()
    };
    fixture.insert_task(&task("old-title", "go", 1));
    fixture.insert_task(&task("no-title", "Read the lease", 2));
    fixture.insert_task(&task("request-1", "check the LEASE", 3));
    fixture.insert_task(&task("request-2", "the lease again", 4));
    fixture.insert_task(&task("other", "nothing here", 5));
    let mut archived = task("archived", "go", 6);
    archived.archived_at = Some("2026-02-07T00:00:00.000Z".into());
    fixture.insert_task(&archived);
    // The store writes a title apart from the rest of the task.
    for (id, title) in [
        ("old-title", "Renew the lease"),
        ("request-1", "Ship it"),
        ("request-2", "Fix it"),
        ("other", "100% done"),
        ("archived", "Lease terms"),
    ] {
        fixture
            .store
            .transaction(|connection| {
                connection.execute("UPDATE tasks SET title=?1 WHERE id=?2", [title, id])?;
                Ok(())
            })
            .expect("task title");
    }

    let read = async |query: &str| {
        let (status, body) = json_response(
            request(
                &fixture.router,
                Method::GET,
                &format!("/api/state?view=summary&compact=1&skipSummaryAggregates=1&{query}"),
                Body::empty(),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let ids = body["tasks"]
            .as_array()
            .expect("tasks")
            .iter()
            .map(|task| task["id"].as_str().expect("id").to_owned())
            .collect::<Vec<_>>();
        (ids, body["tasksHasMore"].clone())
    };

    let every = "archived=include&searchRequests=1&search=lease";
    let (ids, _) = read(every).await;
    assert_eq!(
        ids,
        [
            "no-title",
            "old-title",
            "request-2",
            "request-1",
            "archived"
        ]
    );

    // Newer request matches must not push an older title off a short page.
    let (ids, has_more) = read(&format!("{every}&limit=2")).await;
    assert_eq!(ids, ["no-title", "old-title"]);
    assert_eq!(has_more, true);

    let (ids, _) = read("archived=include&searchRequests=1&search=100%25").await;
    assert_eq!(ids, ["other"]);

    // The sidebar filters by title, so its own search still reads titles only.
    let (ids, _) = read("search=lease").await;
    assert_eq!(ids, ["no-title", "old-title"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archive_returns_while_a_worktree_copy_is_preparing() {
    let fixture = Fixture::new();
    let project = fixture._directory.path().join("project");
    fs::create_dir_all(&project).expect("project directory");
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .args(args)
            .output()
            .expect("git is installed");
        assert!(
            output.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-b", "main"]);
    fs::write(project.join("tracked.txt"), "tracked\n").expect("tracked file");
    fs::write(project.join(".gitignore"), "slow/\n").expect("ignore file");
    git(&["add", "tracked.txt", ".gitignore"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "-m",
        "fixture",
    ]);
    let slow = project.join("slow");
    fs::create_dir_all(&slow).expect("slow directory");
    for index in 0..50_000 {
        fs::write(slow.join(format!("file-{index}")), "fixture\n").expect("ignored file");
    }

    fixture.insert_task(&Task {
        id: "archive-target".into(),
        kind: Some(TaskKind::Delegated),
        profile_id: "profile".into(),
        model: "fake".into(),
        prompt: "archive me".into(),
        cwd: fixture.cwd.clone(),
        state: TaskState::Completed,
        created_at: "2026-01-01T00:00:00.000Z".into(),
        updated_at: "2026-01-01T00:01:00.000Z".into(),
        scope: TaskScope {
            read: vec!["**".into()],
            write: vec!["**".into()],
        },
        ..Task::default()
    });

    let previous_db = std::env::var_os("OGA_DB");
    unsafe {
        std::env::set_var("OGA_DB", fixture._directory.path().join("oga.db"));
    }
    let delegate_router = fixture.router.clone();
    let delegate = tokio::spawn(async move {
        request(
            &delegate_router,
            Method::POST,
            "/api/tasks",
            Body::from(
                json!({
                    "profile": "profile",
                    "model": "fake",
                    "prompt": "copy the ignored directory",
                    "cwd": project,
                    "tldr": "copy the ignored directory",
                    "title": "Slow checkout",
                    "worktree": { "link": ["slow"] }
                })
                .to_string(),
            ),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    let archive_started = Instant::now();
    let archive_response = tokio::time::timeout(
        Duration::from_secs(30),
        request(
            &fixture.router,
            Method::PATCH,
            "/api/tasks/archive-target",
            Body::from(r#"{"archived":true}"#),
        ),
    )
    .await
    .expect("archive response");
    let archive_elapsed = archive_started.elapsed();
    let (archive_status, archive_body) = json_response(archive_response).await;
    let delegate_response = delegate.await.expect("delegate response");
    let (delegate_status, delegate_body) = json_response(delegate_response).await;
    println!(
        "archive_wait_ms={} delegate_status={} archive_status={} delegate_state={} archive_state={}",
        archive_elapsed.as_millis(),
        delegate_status,
        archive_status,
        delegate_body["state"],
        archive_body["state"]
    );
    assert_eq!(delegate_status, StatusCode::ACCEPTED);
    assert_eq!(archive_status, StatusCode::OK);
    assert!(archive_elapsed < Duration::from_millis(500));
    assert_eq!(delegate_body["state"], "preparing_checkout");
    assert_eq!(archive_body["state"], "completed");

    unsafe {
        match previous_db {
            Some(value) => std::env::set_var("OGA_DB", value),
            None => std::env::remove_var("OGA_DB"),
        }
    }
}

#[tokio::test]
async fn task_branch_route_falls_back_when_checkout_is_gone() {
    let fixture = Fixture::new();
    fixture.insert_task(&Task {
        id: "gone-checkout".into(),
        kind: Some(TaskKind::Delegated),
        profile_id: "profile".into(),
        model: "fake".into(),
        prompt: "read branch".into(),
        cwd: fixture._directory.path().join("gone").display().to_string(),
        branch: Some("worker/recorded".into()),
        state: TaskState::Completed,
        created_at: "2026-01-01T00:00:00.000Z".into(),
        updated_at: "2026-01-01T00:00:00.000Z".into(),
        ..Task::default()
    });

    let (status, body) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/tasks/gone-checkout/branch",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({ "branch": "worker/recorded", "source": "recorded" })
    );
}

#[tokio::test]
async fn a_file_opens_only_from_inside_the_task_checkout() {
    let fixture = Fixture::new();
    // A checkout of its own inside the fixture's folder, so there is a file on
    // either side of it to ask for.
    let checkout = fixture._directory.path().join("checkout");
    std::fs::create_dir_all(checkout.join("src")).expect("checkout is creatable");
    std::fs::write(checkout.join("src/auth.ts"), "export const check = true;\n")
        .expect("file in the checkout");
    let secret = fixture._directory.path().join("secret.txt");
    fs::write(&secret, "not yours").expect("file outside the checkout");
    std::os::unix::fs::symlink(&secret, checkout.join("escape.txt"))
        .expect("link out of the checkout");
    let cwd = std::fs::canonicalize(&checkout).expect("canonical checkout");
    fixture.insert_task(&Task {
        id: "checkout-task".into(),
        kind: Some(TaskKind::Delegated),
        profile_id: "profile".into(),
        model: "fake".into(),
        prompt: "edit the checkout".into(),
        cwd: cwd.display().to_string(),
        state: TaskState::Completed,
        created_at: "2026-01-01T00:00:00.000Z".into(),
        updated_at: "2026-01-01T00:01:00.000Z".into(),
        ..Task::default()
    });

    let opened = Arc::new(Mutex::new(Vec::new()));
    let router = fixture.router_recording_opens(&opened);
    let open = |path: &str| {
        let router = router.clone();
        let body = Body::from(json!({ "path": path }).to_string());
        async move {
            json_response(
                request(&router, Method::POST, "/api/tasks/checkout-task/open", body).await,
            )
            .await
        }
    };

    let (status, body) = open("src/auth.ts").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));
    assert_eq!(fixture.opened(&opened), vec![cwd.join("src/auth.ts")]);

    for refused in ["../secret.txt", "escape.txt", "/etc/hosts", "src"] {
        let (status, body) = open(refused).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{refused} should be refused: {body}"
        );
    }
    assert_eq!(fixture.opened(&opened).len(), 1, "nothing else opened");

    let (status, _) = open("src/gone.ts").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn profile_routes_mutate_store_profiles() {
    let fixture = Fixture::new();
    let (status, created) = json_response(
        request(
            &fixture.router,
            Method::POST,
            "/api/profiles",
            Body::from(
                json!({
                    "label": "New worker",
                    "provider": "codex",
                    "model": "",
                    "env": {
                        "API_TOKEN": "created",
                        "PATH": "$HOME/bin"
                    },
                    "capabilities": ["build"]
                })
                .to_string(),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["id"], "new-worker");
    assert_eq!(created["model"], "gpt-5");
    assert_eq!(created["env"]["API_TOKEN"], "••••••••");
    assert_eq!(created["env"]["PATH"], "$HOME/bin");

    let (status, updated) = json_response(
        request(
            &fixture.router,
            Method::PUT,
            "/api/profiles/new-worker",
            Body::from(
                json!({
                    "enabled": false,
                    "label": "Updated worker",
                    "model": "",
                    "env": {
                        "API_TOKEN": "••••••••",
                        "PATH": "/tmp/bin"
                    }
                })
                .to_string(),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["enabled"], false);
    assert_eq!(updated["label"], "Updated worker");
    assert_eq!(updated["model"], "gpt-5");
    assert_eq!(updated["env"]["API_TOKEN"], "••••••••");
    assert_eq!(updated["env"]["PATH"], "/tmp/bin");

    let response = request(
        &fixture.router,
        Method::DELETE,
        "/api/profiles/new-worker",
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(
        fixture
            .store
            .repositories()
            .profiles()
            .get("new-worker")
            .unwrap()
            .is_none()
    );

    let (status, recreated) = json_response(
        request(
            &fixture.router,
            Method::POST,
            "/api/profiles",
            Body::from(
                json!({
                    "id": "new-worker",
                    "label": "New worker again",
                    "provider": "codex"
                })
                .to_string(),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_ne!(recreated["id"], "new-worker");
    assert!(recreated["id"].as_str().unwrap().starts_with("new-worker-"));
}

#[tokio::test]
async fn profile_provider_change_resets_an_omitted_model() {
    let fixture = Fixture::new();
    let (status, updated) = json_response(
        request(
            &fixture.router,
            Method::PUT,
            "/api/profiles/profile",
            Body::from(json!({ "provider": "claude" }).to_string()),
        )
        .await,
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["model"], "sonnet");
}

#[tokio::test]
async fn sse_routes_replay_and_filter_events() {
    let fixture = Fixture::new();
    let first = fixture
        .store
        .repositories()
        .events()
        .append(&TaskEvent {
            id: 0,
            task_id: "task".into(),
            kind: "agent.message".into(),
            state: TaskState::Completed,
            payload: BTreeMap::from([(String::from("kind"), json!("message"))]),
            created_at: "2026-01-01T00:01:00.000Z".into(),
            turn_id: None,
        })
        .expect("message event");
    let second = fixture
        .store
        .repositories()
        .events()
        .append(&TaskEvent {
            id: 0,
            task_id: "task".into(),
            kind: "failed".into(),
            state: TaskState::Failed,
            payload: BTreeMap::from([
                (String::from("kind"), json!("error")),
                (String::from("detail"), json!("private failure")),
            ]),
            created_at: "2026-01-01T00:02:00.000Z".into(),
            turn_id: None,
        })
        .expect("error event");

    let response = request(
        &fixture.router,
        Method::GET,
        &format!("/api/events?after={first}&task=task&kinds=error"),
        Body::empty(),
    )
    .await;
    if response.status() != StatusCode::OK {
        let status = response.status();
        let body = response
            .into_body()
            .collect()
            .await
            .expect("error body")
            .to_bytes();
        panic!(
            "SSE request failed with {status}: {}",
            String::from_utf8_lossy(&body)
        );
    }
    assert!(
        response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream"))
    );
    let frames = sse_frames(response, 3).await;
    assert_eq!(frames[0].0, "ready");
    assert_eq!(frames[0].1["cursor"], first);
    assert_eq!(frames[1].0, "task");
    assert_eq!(frames[1].1["id"], second);
    assert_eq!(frames[1].1["taskId"], "task");
    assert_eq!(frames[1].1["kind"], "error");
    assert!(frames[1].1.get("payload").is_none());
    assert_eq!(
        frames[2],
        (String::from("cursor"), json!({ "cursor": second }))
    );
}

/// A reader folds a pointer into a list it already holds, so the frame has to
/// say where the task stands now. History pruning writes its marker under the
/// states it removed, which would otherwise put a settled task back to work.
#[tokio::test]
async fn sse_pointers_carry_the_task_state_not_the_one_stamped_on_the_row() {
    let fixture = Fixture::new();
    let dropped = fixture
        .store
        .repositories()
        .events()
        .append(&TaskEvent {
            id: 0,
            task_id: "task".into(),
            kind: "history_dropped".into(),
            state: TaskState::Running,
            payload: BTreeMap::from([(String::from("dropped"), json!(12))]),
            created_at: "2026-01-01T00:03:00.000Z".into(),
            turn_id: None,
        })
        .expect("history event");

    let response = request(
        &fixture.router,
        Method::GET,
        &format!("/api/events?after={}&task=task", dropped - 1),
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let frames = sse_frames(response, 2).await;
    assert_eq!(frames[1].0, "task");
    assert_eq!(frames[1].1["type"], "history_dropped");
    assert_eq!(frames[1].1["state"], "completed");
}

/// A notification is written from the pointer alone, so the frame has to carry
/// what the person must know, and nothing for a run Oga starts again itself.
#[tokio::test]
async fn sse_pointers_say_why_a_task_stopped() {
    let fixture = Fixture::new();
    let question = "Stopped when Oga restarted. The step did not happen. How should it go on?";
    let mut last = 0;
    for (kind, state, payload) in [
        (
            "run_interrupted",
            TaskState::NeedsInput,
            json!({"reason": "Stopped when Oga restarted.", "trigger": "broker_start", "question": question}),
        ),
        (
            "run_interrupted",
            TaskState::Cancelled,
            json!({"reason": "Stopped when Oga restarted.", "trigger": "broker_start"}),
        ),
        (
            "run_interrupted",
            TaskState::Cancelled,
            json!({"reason": "Stopped when Oga restarted.", "trigger": "broker_start", "attempt": 1}),
        ),
        (
            "checkout_preparation_failed",
            TaskState::Failed,
            json!({"error": "could not prepare checkout: the branch is gone"}),
        ),
    ] {
        last = fixture
            .store
            .repositories()
            .events()
            .append(&TaskEvent {
                id: 0,
                task_id: "task".into(),
                kind: kind.into(),
                state,
                payload: serde_json::from_value(payload).expect("payload"),
                created_at: "2026-01-01T00:03:00.000Z".into(),
                turn_id: None,
            })
            .expect("event");
    }

    let response = request(
        &fixture.router,
        Method::GET,
        &format!("/api/events?after={}&task=task", last - 4),
        Body::empty(),
    )
    .await;
    let frames = sse_frames(response, 5).await;
    let reasons: Vec<Option<&str>> = frames[1..]
        .iter()
        .map(|(_, frame)| frame["reason"].as_str())
        .collect();
    assert_eq!(
        reasons,
        [
            Some(question),
            Some("Stopped when Oga restarted."),
            None,
            Some("could not prepare checkout: the branch is gone"),
        ]
    );
}

#[tokio::test]
async fn a_waiting_task_names_everything_it_waits_for() {
    let fixture = Fixture::new();
    let now = "2026-01-01T00:02:00.000Z";
    let task = |id: &str, title: Option<&str>, state| Task {
        id: id.into(),
        kind: Some(TaskKind::Delegated),
        profile_id: "profile".into(),
        model: "fake".into(),
        cwd: fixture.cwd.clone(),
        state,
        created_at: now.into(),
        updated_at: now.into(),
        title: title.map(str::to_owned),
        ..Task::default()
    };
    let blockers = [
        task(
            "menu",
            Some("Get the menu to finish on one page"),
            TaskState::Running,
        ),
        task("photos", None, TaskState::Queued),
        task("prices", Some("Check the prices"), TaskState::Completed),
    ];
    let waiting = task("print", Some("Print the menu"), TaskState::Queued);
    for task in blockers.iter().chain([&waiting]) {
        fixture.insert_task(task);
        fixture
            .store
            .transaction(|tx| {
                tx.execute(
                    "UPDATE tasks SET title=? WHERE id=?",
                    rusqlite::params![task.title, task.id],
                )?;
                Ok(())
            })
            .expect("title");
    }
    oga_service::add_dependencies(
        &fixture.store,
        "print",
        &blockers.each_ref().map(|task| task.id.clone()),
        now,
    )
    .expect("dependencies");
    let hold = oga_service::dependency_hold(
        "print",
        &blockers[..1],
        oga_domain::OnBlockerFailure::Run,
        None,
        now,
    );
    assert!(oga_service::arm_hold(&fixture.store, &hold, &waiting).expect("hold"));

    let (status, body) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/tasks/print",
            Body::empty(),
        )
        .await,
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["prerequisites"],
        json!([
            {"id": "menu", "title": "Get the menu to finish on one page", "state": "running", "awaited": true},
            {"id": "photos", "state": "queued", "awaited": true},
            {"id": "prices", "title": "Check the prices", "state": "completed", "awaited": false},
        ])
    );
    assert_eq!(
        body["hold"]["waitingOn"],
        "Get the menu to finish on one page"
    );

    // Set to run again after both, of which only "prices" has finished since.
    let rearmed_at = "2026-07-20T12:00:00.000Z";
    fixture
        .store
        .transaction(|tx| {
            tx.execute(
                "DELETE FROM task_dependencies WHERE blocker_id='photos'",
                [],
            )?;
            tx.execute("DELETE FROM task_holds", [])?;
            tx.execute("UPDATE tasks SET state='completed' WHERE id='menu'", [])?;
            for (id, ended_at) in [
                ("menu", "2026-07-20T11:00:00.000Z"),
                ("prices", "2026-07-20T13:00:00.000Z"),
            ] {
                let state = TaskState::Completed;
                oga_store::append_event(tx, id, "completed", state, &json!({}), ended_at, None)?;
            }
            Ok(())
        })
        .expect("finished prerequisites");
    let rearm = oga_service::dependencies::rearm_hold(
        "print",
        &blockers,
        oga_domain::OnBlockerFailure::Hold,
        None,
        TaskState::Completed,
        rearmed_at,
    );
    let finished = task("print", Some("Print the menu"), TaskState::Pending);
    assert!(oga_service::arm_hold(&fixture.store, &rearm, &finished).expect("rearm"));

    let print = request(
        &fixture.router,
        Method::GET,
        "/api/tasks/print",
        Body::empty(),
    )
    .await;
    let (_, body) = json_response(print).await;

    let awaited = body["prerequisites"].as_array().expect("prerequisites");
    let awaited = awaited.iter().map(|task| (&task["id"], &task["awaited"]));
    assert_eq!(
        awaited.collect::<Vec<_>>(),
        [
            (&json!("menu"), &json!(true)),
            (&json!("prices"), &json!(false))
        ]
    );
}

#[tokio::test]
async fn activity_still_loads_after_its_worker_account_is_deleted() {
    let fixture = Fixture::new();
    let event = fixture
        .store
        .repositories()
        .events()
        .append(&TaskEvent {
            id: 0,
            task_id: "task".into(),
            kind: "agent.assistant".into(),
            state: TaskState::Completed,
            payload: BTreeMap::from([(String::from("type"), json!("assistant"))]),
            created_at: "2026-01-01T00:01:00.000Z".into(),
            turn_id: None,
        })
        .expect("worker event");
    let deleted = request(
        &fixture.router,
        Method::DELETE,
        "/api/profiles/profile",
        Body::empty(),
    )
    .await;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);

    let (status, activity) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/tasks/task/events",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{activity}");
    assert!(activity.to_string().contains("Task queued"), "{activity}");

    // The live feed reads the row as the worker's own kind of update too.
    let live = request(
        &fixture.router,
        Method::GET,
        &format!("/api/events?after={}&task=task", event - 1),
        Body::empty(),
    )
    .await;
    let frames = sse_frames(live, 2).await;
    assert_eq!(frames[1].1["id"], event);
    assert_eq!(frames[1].1["kind"], "raw");
}

#[tokio::test]
async fn sse_route_reports_stale_cursors_and_invalid_queries() {
    let fixture = Fixture::new();
    let saved_cursor = fixture
        .store
        .repositories()
        .events()
        .append(&TaskEvent {
            id: 0,
            task_id: "task".into(),
            kind: "created".into(),
            state: TaskState::Completed,
            payload: BTreeMap::new(),
            created_at: "2026-01-01T00:01:00.000Z".into(),
            turn_id: None,
        })
        .expect("saved event");
    let survivor = Task {
        id: "survivor".into(),
        kind: Some(TaskKind::Delegated),
        profile_id: "profile".into(),
        model: "fake".into(),
        prompt: "survive".into(),
        cwd: fixture.cwd.clone(),
        state: TaskState::Running,
        created_at: "2026-01-01T00:00:00.000Z".into(),
        updated_at: "2026-01-01T00:00:00.000Z".into(),
        ..Task::default()
    };
    fixture.insert_task(&survivor);
    let floor = fixture
        .store
        .repositories()
        .events()
        .append(&TaskEvent {
            id: 0,
            task_id: survivor.id.clone(),
            kind: "started".into(),
            state: TaskState::Running,
            payload: BTreeMap::new(),
            created_at: "2026-01-01T00:02:00.000Z".into(),
            turn_id: None,
        })
        .expect("survivor event");

    let response = request(
        &fixture.router,
        Method::GET,
        &format!("/api/events?after={saved_cursor}&task=survivor"),
        Body::empty(),
    )
    .await;
    let frames = sse_frames(response, 1).await;
    assert_eq!(frames[0].1["stale"], true);
    assert!(frames[0].1["cursor"].as_i64().expect("head cursor") >= floor);
    assert_eq!(frames[0].1["streamFloor"], floor);

    let (status, error) =
        json_response(request(&fixture.router, Method::GET, "/api/events", Body::empty()).await)
            .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"], "after must be a non-negative integer");
}

#[tokio::test]
async fn sse_task_event_long_poll_wakes_on_a_new_event() {
    let fixture = Fixture::new();
    let task = Task {
        id: "running".into(),
        kind: Some(TaskKind::Delegated),
        profile_id: "profile".into(),
        model: "fake".into(),
        prompt: "wait for progress".into(),
        cwd: fixture.cwd.clone(),
        state: TaskState::Running,
        created_at: "2026-01-01T00:00:00.000Z".into(),
        updated_at: "2026-01-01T00:00:00.000Z".into(),
        ..Task::default()
    };
    fixture.insert_task(&task);
    let initial = fixture
        .store
        .repositories()
        .events()
        .append(&TaskEvent {
            id: 0,
            task_id: task.id.clone(),
            kind: "started".into(),
            state: TaskState::Running,
            payload: BTreeMap::new(),
            created_at: "2026-01-01T00:00:01.000Z".into(),
            turn_id: None,
        })
        .expect("initial event");
    let store = fixture.store.clone();
    let append = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        store
            .repositories()
            .events()
            .append(&TaskEvent {
                id: 0,
                task_id: "running".into(),
                kind: "progress".into(),
                state: TaskState::Running,
                payload: BTreeMap::new(),
                created_at: "2026-01-01T00:00:02.000Z".into(),
                turn_id: None,
            })
            .expect("progress event")
    });

    let (status, body) = json_response(
        request(
            &fixture.router,
            Method::GET,
            &format!("/api/tasks/running/events?after={initial}&waitMs=500"),
            Body::empty(),
        )
        .await,
    )
    .await;
    append.await.expect("append task");
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["events"].as_array().expect("events").len(), 1);
    assert_eq!(body["cursor"], initial + 1);
}

#[tokio::test]
async fn sse_route_receives_antigravity_events_before_worker_settles() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Arc::new(Store::open_writable(directory.path().join("oga.db")).expect("store"));
    store
        .repositories()
        .profiles()
        .insert(
            &Profile {
                id: "streaming".into(),
                label: "Streaming".into(),
                 provider: Provider::Antigravity,
                default_model: "fake".into(),
                enabled: true,
                env: BTreeMap::new(),
                capabilities: vec![],
                command: Some(vec![
                    "sh".into(),
                    "-c".into(),
                    r#"printf '%s\n' '{"type":"message","part":{"text":"live"}}'; sleep 0.25; printf '%s\n' '{"type":"event","text":"OGA_RESULT: completed"}'"#.into(),
                ]),
            },
            "2026-01-01T00:00:00.000Z",
        )
        .expect("profile");
    switch_on(&store, "streaming", "fake");
    let dispatcher = Arc::new(Dispatcher::new(store.clone(), ProviderRunner::default()));
    let app = router(HttpState::new(store.clone()).with_dispatcher(dispatcher.clone()));
    let task = dispatcher
        .dispatch(DispatchRequest::new(
            "streaming",
            "stream one event",
            directory.path(),
        ))
        .await
        .expect("dispatch")
        .task;
    let cursor = 'cursor: {
        for _ in 0..100 {
            if let Some(event) = store
                .repositories()
                .events()
                .list(&task.id)
                .expect("initial events")
                .into_iter()
                .find(|event| event.kind == "worker_spawned")
            {
                break 'cursor event.id;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("worker did not spawn");
    };

    let response = request(
        &app,
        Method::GET,
        &format!("/api/events?after={cursor}&task={}", task.id),
        Body::empty(),
    )
    .await;
    let frames = sse_frames(response, 2).await;

    assert_eq!(frames[0].0, "ready");
    assert_eq!(frames[1].0, "task");
    assert_eq!(frames[1].1["type"], "agent.message");
    assert_eq!(
        dispatcher.task(&task.id).expect("live task").state,
        TaskState::Running
    );

    for _ in 0..100 {
        if dispatcher.task(&task.id).expect("task").state.settled() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        dispatcher.task(&task.id).expect("settled task").state,
        TaskState::Completed
    );
    let events = store
        .repositories()
        .events()
        .list(&task.id)
        .expect("events");
    let live_event = events
        .iter()
        .find(|event| event.kind == "agent.message")
        .expect("live event");
    let completed = events
        .iter()
        .find(|event| event.kind == "completed")
        .expect("completed event");
    assert!(live_event.created_at < completed.created_at);
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "agent.message")
            .count(),
        1
    );
}

#[tokio::test]
async fn task_routes() {
    let fixture = Fixture::new();

    let (status, missing_tldr) = json_response(
        request(
            &fixture.router,
            Method::POST,
            "/api/tasks",
            Body::from(json!({ "prompt": "inspect", "cwd": fixture.cwd.clone() }).to_string()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        missing_tldr["error"],
        "tldr: Invalid input: expected string, received undefined"
    );

    let (status, timeout) = json_response(
        request(
            &fixture.router,
            Method::POST,
            "/api/tasks",
            Body::from(
                json!({
                    "prompt": "inspect",
                    "cwd": fixture.cwd.clone(),
                    "tldr": "inspect the fixture",
                    "timeoutMs": 86_400_001
                })
                .to_string(),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(timeout["error"], "timeoutMs must be between 1 and 86400000");

    let (status, preview) = json_response(
        request(
            &fixture.router,
            Method::POST,
            "/api/routing/preview",
            Body::from(
                json!({ "cwd": fixture.cwd.clone(), "prompt": "inspect the fixture" }).to_string(),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(preview["profileId"], "profile");
    assert_eq!(preview["model"], "fake");

    let (status, invalid_branch_delete) = json_response(
        request(
            &fixture.router,
            Method::PATCH,
            "/api/tasks/task",
            Body::from(json!({ "archived": true, "deleteBranch": true }).to_string()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        invalid_branch_delete["error"],
        "Error: deleteBranch only applies to worktree tasks"
    );

    let (status, archived) = json_response(
        request(
            &fixture.router,
            Method::PATCH,
            "/api/tasks/task",
            Body::from(json!({ "archived": true }).to_string()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(archived["id"], "task");
    assert_eq!(archived["state"], "completed");
    assert!(archived["archivedAt"].is_string());

    let (status, hook) = json_response(
        request(
            &fixture.router,
            Method::POST,
            "/api/hooks/task",
            Body::from(json!({ "source": "test" }).to_string()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(hook, json!({}));

    let (status, invalid_hook) = json_response(
        request(
            &fixture.router,
            Method::POST,
            "/api/hooks/task",
            Body::from("[]"),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(invalid_hook["error"], "hook payload must be an object");
}

async fn dispatch_over_http(app: &Router, cwd: &str, prompt: &str, depends_on: &[&str]) -> String {
    let (status, task) = json_response(
        request(
            app,
            Method::POST,
            "/api/tasks",
            Body::from(
                json!({
                    "profile": "gated",
                    "model": "fake",
                    "prompt": prompt,
                    "cwd": cwd,
                    "tldr": prompt,
                    "dependsOn": depends_on,
                })
                .to_string(),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{task}");
    task["id"].as_str().expect("task id").to_owned()
}

#[tokio::test]
async fn edit_changes_a_waiting_task_and_refuses_a_cycle() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let gate = directory.path().join("gate");
    let store = Arc::new(Store::open_writable(directory.path().join("oga.db")).expect("store"));
    store
        .repositories()
        .profiles()
        .insert(
            &Profile {
                id: "gated".into(),
                label: "Gated".into(),
                provider: Provider::Claude,
                default_model: "fake".into(),
                enabled: true,
                env: BTreeMap::new(),
                capabilities: vec![],
                command: Some(vec![
                    "sh".into(),
                    "-c".into(),
                    format!(
                        "while [ ! -e '{}' ]; do sleep 0.02; done; printf 'finished\\nOGA_RESULT: completed\\n'",
                        gate.display()
                    ),
                ]),
            },
            "2026-01-01T00:00:00.000Z",
        )
        .expect("profile");
    switch_on(&store, "gated", "fake");
    let dispatcher = Arc::new(Dispatcher::new(store.clone(), ProviderRunner::default()));
    let app = router(HttpState::new(store.clone()).with_dispatcher(dispatcher.clone()));
    let cwd = directory.path().display().to_string();

    let blocker = dispatch_over_http(&app, &cwd, "build the parser", &[]).await;
    let other = dispatch_over_http(&app, &cwd, "build the lexer", &[]).await;
    let dependent = dispatch_over_http(&app, &cwd, "wire the parser in", &[&blocker]).await;
    let follower = dispatch_over_http(&app, &cwd, "document it", &[&dependent]).await;

    let (status, edited) = json_response(
        request(
            &app,
            Method::POST,
            &format!("/api/tasks/{dependent}/edit"),
            Body::from(
                json!({ "instruction": "keep the old entry point", "addDependsOn": [other] })
                    .to_string(),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{edited}");
    assert_eq!(edited["id"], dependent.as_str());
    assert_eq!(edited["state"], "pending");
    let task = dispatcher.task(&dependent).expect("edited task");
    assert!(task.prompt.contains("keep the old entry point"));
    let mut waits_on =
        oga_service::dependencies::dependency_ids(&store, &dependent).expect("prerequisites");
    waits_on.sort();
    let mut expected = [blocker.clone(), other.clone()];
    expected.sort();
    assert_eq!(waits_on, expected);

    let (status, refused) = json_response(
        request(
            &app,
            Method::POST,
            &format!("/api/tasks/{dependent}/edit"),
            Body::from(json!({ "addDependsOn": [follower] }).to_string()),
        )
        .await,
    )
    .await;
    assert!(status.is_client_error(), "{status}: {refused}");
    assert!(
        refused["error"]
            .as_str()
            .is_some_and(|error| error.contains("dependency cycle")),
        "{refused}"
    );

    std::fs::write(&gate, "").expect("open the gate");
    for id in [&blocker, &other, &dependent, &follower] {
        for _ in 0..500 {
            if dispatcher.task(id).expect("task").state.settled() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[tokio::test]
async fn agent_routes() {
    let fixture = Fixture::new();
    fixture.insert_task(&Task {
        id: "agent".into(),
        kind: Some(TaskKind::Orchestrator),
        profile_id: "profile".into(),
        model: "fake".into(),
        prompt: "orchestrate the fixture".into(),
        cwd: fixture.cwd.clone(),
        state: TaskState::Completed,
        created_at: "2026-01-01T00:00:00.000Z".into(),
        updated_at: "2026-01-01T00:01:00.000Z".into(),
        ..Task::default()
    });

    let (status, agent) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/agents/agent",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(agent["kind"], "orchestrator");

    let (status, turns) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/agents/agent/turns",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(turns, json!({ "turns": [] }));

    let (status, events) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/agents/agent/events",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(events, json!([]));

    let (status, settled_stop) = json_response(
        request(
            &fixture.router,
            Method::POST,
            "/api/agents/agent/stop",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        settled_stop["error"],
        "Error: task cannot be cancelled from state completed: agent"
    );

    fixture.insert_task(&Task {
        id: "live-agent".into(),
        kind: Some(TaskKind::Orchestrator),
        profile_id: "profile".into(),
        model: "fake".into(),
        prompt: "orchestrate the fixture".into(),
        cwd: fixture.cwd.clone(),
        state: TaskState::Running,
        created_at: "2026-01-01T00:00:00.000Z".into(),
        updated_at: "2026-01-01T00:01:00.000Z".into(),
        ..Task::default()
    });

    let (status, stopped) = json_response(
        request(
            &fixture.router,
            Method::POST,
            "/api/agents/live-agent/stop",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stopped, json!({ "stopped": true }));

    let (status, removed) = json_response(
        request(
            &fixture.router,
            Method::DELETE,
            "/api/agents/agent",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(removed, json!({ "removed": true }));

    let (status, missing_stop) = json_response(
        request(
            &fixture.router,
            Method::POST,
            "/api/agents/agent/stop",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(missing_stop["error"], "Error: unknown orchestrator: agent");
}

#[tokio::test]
async fn consumer_routes() {
    let fixture = Fixture::new();

    let (status, cursor) = json_response(
        request(
            &fixture.router,
            Method::POST,
            "/api/consumers/client/cursor",
            Body::from(json!({ "cursor": 0 }).to_string()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cursor["consumerId"], "client");
    assert_eq!(cursor["cursor"], 0);

    let (status, _) = json_response(
        request(
            &fixture.router,
            Method::POST,
            "/api/hooks/task",
            Body::from(json!({ "source": "consumer-test" }).to_string()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, inbox) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/consumers/client/inbox?channel=app",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "inbox response: {inbox}");
    let deliveries = inbox["deliveries"].as_array().expect("deliveries");
    assert!(deliveries.len() >= 2);
    let delivery = deliveries.last().expect("latest delivery");
    assert_eq!(delivery["status"], "sent");
}

#[tokio::test]
async fn settings_routes() {
    let fixture = Fixture::new();
    let cwd = &fixture.cwd;

    let (status, memory) = json_response(
        request(
            &fixture.router,
            Method::PUT,
            "/api/memories",
            Body::from(
                json!({
                    "cwd": cwd,
                    "key": "decision",
                    "value": "keep the route thin"
                })
                .to_string(),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(memory["key"], "decision");
    assert_eq!(memory["version"], 1);

    let (status, memories) = json_response(
        request(
            &fixture.router,
            Method::GET,
            &format!("/api/memories?cwd={cwd}"),
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(memories["memories"].as_array().expect("memories").len(), 1);

    let (status, models) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/models?profile=profile",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(models.as_array().expect("models").len(), 1);
    assert_eq!(models[0]["id"], "fake");

    let (status, usage) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/provider-usage?profile=profile",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(usage.as_array().expect("usage").len(), 1);
    assert_eq!(usage[0]["profile"], "profile");

    let (status, settings) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/model-settings",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(settings["workers"][0]["id"], "profile");
    assert_eq!(settings["workers"][0]["enabled"], true);
    assert_eq!(settings["workers"][0]["models"][0]["enabled"], true);

    let (status, settings) = json_response(
        request(
            &fixture.router,
            Method::PUT,
            "/api/model-settings",
            Body::from(
                json!({ "profileId": "profile", "modelId": "fake", "enabled": false }).to_string(),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(settings["workers"][0]["enabled"], true);
    assert_eq!(settings["workers"][0]["models"][0]["enabled"], false);

    let (status, gone) = json_response(
        request(
            &fixture.router,
            Method::PUT,
            "/api/model-settings",
            Body::from(
                json!({ "profileId": "profile", "modelId": "fake", "enabled": true }).to_string(),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(gone["workers"][0]["models"][0]["enabled"], true);
}

#[tokio::test(start_paused = true)]
async fn stale_usage_is_served_at_once_and_replaced_behind_the_caller() {
    let fixture = Fixture::new();
    let codex_home = tempfile::tempdir().expect("codex home");
    let rollout = codex_home.path().join("sessions").join("rollout-1.jsonl");
    fs::create_dir_all(rollout.parent().expect("sessions")).expect("sessions dir");
    let write_used = |percent: u32| {
        fs::write(
            &rollout,
            format!(
                r#"{{"timestamp":"2026-08-25T00:00:00Z","payload":{{"rate_limits":{{"primary":{{"used_percent":{percent}.0,"window_minutes":300}}}}}}}}"#
            ),
        )
        .expect("rollout")
    };
    fixture
        .store
        .repositories()
        .profiles()
        .insert(
            &Profile {
                id: "stale-usage-codex".into(),
                label: "Codex".into(),
                provider: Provider::Codex,
                default_model: "gpt".into(),
                enabled: true,
                env: BTreeMap::from([(
                    String::from("CODEX_HOME"),
                    codex_home.path().display().to_string(),
                )]),
                capabilities: Vec::new(),
                command: None,
            },
            "2026-01-01T00:00:00.000Z",
        )
        .expect("profile insert");
    let used = || async {
        let (status, usage) = json_response(
            request(
                &fixture.router,
                Method::GET,
                "/api/provider-usage?profile=stale-usage-codex",
                Body::empty(),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        usage[0]["windows"][0]["usedPercent"].as_f64()
    };

    write_used(40);
    assert_eq!(used().await, Some(40.0));

    write_used(70);
    tokio::time::advance(Duration::from_secs(61)).await;
    assert_eq!(
        used().await,
        Some(40.0),
        "a stale read answers from cache instead of waiting on the provider"
    );

    let mut refreshed = None;
    for _ in 0..200 {
        tokio::time::sleep(Duration::from_millis(10)).await;
        refreshed = used().await;
        if refreshed == Some(70.0) {
            break;
        }
    }
    assert_eq!(refreshed, Some(70.0), "the background read replaces it");
}

#[tokio::test]
async fn model_settings_leave_a_fresh_catalog_alone() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    let bin = tempfile::tempdir().expect("fake provider directory");
    let calls = bin.path().join("calls");
    let program = bin.path().join("fx");
    fs::write(
        &program,
        format!("#!/bin/sh\necho listed >> '{}'\n", calls.display()),
    )
    .expect("fake fx");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("executable");
    fixture
        .store
        .repositories()
        .profiles()
        .insert(
            &Profile {
                id: "catalog-refresh-fx".into(),
                label: "Fx".into(),
                provider: Provider::Fx,
                default_model: "fx-model".into(),
                enabled: true,
                env: BTreeMap::from([(String::from("PATH"), bin.path().display().to_string())]),
                capabilities: Vec::new(),
                command: None,
            },
            "2026-01-01T00:00:00.000Z",
        )
        .expect("profile insert");
    let listings = || {
        fs::read_to_string(&calls)
            .map(|text| text.lines().count())
            .unwrap_or(0)
    };
    let open_settings = || async {
        let (status, _) = json_response(
            request(
                &fixture.router,
                Method::GET,
                "/api/model-settings",
                Body::empty(),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    };

    open_settings().await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while listings() == 0 {
        assert!(
            Instant::now() < deadline,
            "the first open never read the catalog"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    open_settings().await;
    open_settings().await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    assert_eq!(listings(), 1);
}

async fn appearance(fixture: &Fixture, method: Method, body: Value) -> (StatusCode, Value) {
    let body = if method == Method::GET {
        Body::empty()
    } else {
        Body::from(body.to_string())
    };
    json_response(request(&fixture.router, method, "/api/appearance", body).await).await
}

#[tokio::test]
async fn appearance_reads_the_default_font_until_one_is_saved() {
    let fixture = Fixture::new();

    let (status, shown) = appearance(&fixture, Method::GET, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        shown,
        json!({ "font": null, "showTechnicalDetails": false })
    );

    let (status, saved) = appearance(&fixture, Method::PUT, json!({ "font": "system" })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        saved,
        json!({ "font": "system", "showTechnicalDetails": false })
    );
    let (_, shown) = appearance(&fixture, Method::GET, Value::Null).await;
    assert_eq!(
        shown,
        json!({ "font": "system", "showTechnicalDetails": false })
    );

    let (status, saved) = appearance(&fixture, Method::PUT, json!({ "font": null })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        saved,
        json!({ "font": null, "showTechnicalDetails": false })
    );
    let (_, shown) = appearance(&fixture, Method::GET, Value::Null).await;
    assert_eq!(
        shown,
        json!({ "font": null, "showTechnicalDetails": false })
    );
}

#[tokio::test]
async fn appearance_remembers_showing_technical_details() {
    let fixture = Fixture::new();

    let (status, saved) = appearance(
        &fixture,
        Method::PUT,
        json!({ "font": "system", "showTechnicalDetails": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        saved,
        json!({ "font": "system", "showTechnicalDetails": true })
    );
    let (_, shown) = appearance(&fixture, Method::GET, Value::Null).await;
    assert_eq!(
        shown,
        json!({ "font": "system", "showTechnicalDetails": true })
    );
}

#[tokio::test]
async fn appearance_keeps_a_font_this_build_does_not_offer() {
    let fixture = Fixture::new();

    let (status, _) = appearance(
        &fixture,
        Method::PUT,
        json!({ "font": "future-serif-2", "theme": "dusk" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (_, shown) = appearance(&fixture, Method::GET, Value::Null).await;
    assert_eq!(
        shown,
        json!({ "font": "future-serif-2", "showTechnicalDetails": false })
    );
}

#[tokio::test]
async fn appearance_refuses_a_malformed_font_and_keeps_the_saved_one() {
    let fixture = Fixture::new();
    appearance(&fixture, Method::PUT, json!({ "font": "system" })).await;

    for font in ["", "System", "font id", "../etc", &"a".repeat(65)] {
        let (status, refusal) = appearance(&fixture, Method::PUT, json!({ "font": font })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{font:?}");
        assert!(refusal["error"].is_string(), "{refusal}");
    }
    let (_, shown) = appearance(&fixture, Method::GET, Value::Null).await;
    assert_eq!(
        shown,
        json!({ "font": "system", "showTechnicalDetails": false })
    );

    let (status, _) = appearance(&fixture, Method::PUT, json!({ "font": "a".repeat(64) })).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn appearance_reads_a_stored_value_that_no_longer_parses_as_the_default() {
    let fixture = Fixture::new();
    fixture
        .store
        .repositories()
        .settings()
        .put(
            &oga_config::global_cwd().display().to_string(),
            "appearance",
            &json!({ "font": 42 }).to_string(),
            "2026-01-01T00:00:00.000Z",
        )
        .expect("garbage appearance");

    let (status, shown) = appearance(&fixture, Method::GET, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        shown,
        json!({ "font": null, "showTechnicalDetails": false })
    );
}

/// Which models are on is one answer for the machine, so a project folder's own
/// file cannot turn one on for it.
#[tokio::test]
async fn a_project_file_cannot_switch_a_model_on_for_the_machine() {
    let fixture = Fixture::new();
    fixture.write_source(
        ".oga.yaml",
        "models:\n  profile:\n    fake:\n      enabled: false\n",
    );

    let (status, settings) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/model-settings",
            Body::empty(),
        )
        .await,
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        settings["workers"][0]["models"][0]["enabled"], true,
        "the switch a project file carries is not the machine's switch"
    );
}

#[tokio::test]
async fn brief_rules_saved_for_the_machine_reach_a_project_that_has_its_own_file() {
    let fixture = Fixture::new();
    let cwd = fixture.canonical_cwd();
    fixture.write_source(
        ".oga.yaml",
        "version: 1\ncaller:\n  prompt: |\n    Name the entry file.\n",
    );
    switch_on(&fixture.store, "profile", "fake");

    let (status, saved) = json_response(
        request(
            &fixture.router,
            Method::PUT,
            "/api/caller-prompts",
            Body::from(json!({ "written": true, "value": "Saved for every project." }).to_string()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["value"], "Saved for every project.");

    let (status, shown) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/caller-prompts",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(shown["value"], "Saved for every project.");

    assert_eq!(
        oga_http::settings::caller_prompt(&fixture.store, &cwd).unwrap(),
        "Saved for every project.",
        "the caller in a project that keeps its own file still reads the machine's rules"
    );

    let (status, enabled) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/model-settings?enabled=true",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        enabled["workers"][0]["models"][0]["id"], "fake",
        "the model a project switched on still runs, from the machine's switch"
    );
}

/// The prompt a worker would get for a new task started in the fixture folder.
async fn new_task_prompt(fixture: &Fixture) -> String {
    let dispatcher = Dispatcher::new(fixture.store.clone(), ProviderRunner::default());
    let plan = dispatcher
        .plan(DispatchRequest::new("profile", "do the work", &fixture.cwd))
        .await
        .expect("plan");
    oga_service::prompt::assemble_worker_message(&plan.prompt)
}

#[tokio::test]
async fn the_attribution_switch_decides_new_task_prompts_unless_the_project_says_otherwise() {
    let fixture = Fixture::new();
    let attribution = |enabled: bool| {
        request(
            &fixture.router,
            Method::PUT,
            "/api/attribution",
            Body::from(json!({ "enabled": enabled }).to_string()),
        )
    };

    let (_, shown) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/attribution",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(
        shown,
        json!({ "enabled": true }),
        "on until somebody saves it off"
    );
    assert!(new_task_prompt(&fixture).await.contains("## Attribution"));

    let (status, saved) = json_response(attribution(false).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved, json!({ "enabled": false }));
    assert!(!new_task_prompt(&fixture).await.contains("## Attribution"));

    fixture.write_source(".oga.yaml", "version: 1\nworker:\n  attribution: true\n");
    assert!(
        new_task_prompt(&fixture).await.contains("## Attribution"),
        "a project that turns it on keeps it on while the app switch is off"
    );

    attribution(true).await;
    fixture.write_source(".oga.yaml", "version: 1\nworker:\n  attribution: false\n");
    assert!(
        !new_task_prompt(&fixture).await.contains("## Attribution"),
        "a project that turns it off keeps it off while the app switch is on"
    );
}

#[tokio::test]
async fn saved_brief_rules_are_returned_and_capped() {
    let fixture = Fixture::new();

    let (status, fresh) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/caller-prompts",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fresh["value"], oga_config::DEFAULT_CALLER_PROMPT);
    assert_eq!(fresh["inherited"], oga_config::DEFAULT_CALLER_PROMPT);

    let (status, unchanged) = json_response(
        request(
            &fixture.router,
            Method::PUT,
            "/api/caller-prompts",
            Body::from(
                json!({ "written": true, "value": oga_config::DEFAULT_CALLER_PROMPT }).to_string(),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(unchanged["written"], false);
    assert_eq!(unchanged["value"], oga_config::DEFAULT_CALLER_PROMPT);

    let (status, saved) = json_response(
        request(
            &fixture.router,
            Method::PUT,
            "/api/caller-prompts",
            Body::from(
                json!({ "written": true, "value": "{{default}}\n\nName the entry file." })
                    .to_string(),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["written"], true);
    assert_eq!(saved["value"], "{{default}}\n\nName the entry file.");
    assert_eq!(
        oga_http::settings::caller_prompt(&fixture.store, &fixture.cwd).unwrap(),
        "\n\nName the entry file."
    );

    let (status, cleared) = json_response(
        request(
            &fixture.router,
            Method::DELETE,
            "/api/caller-prompts",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cleared["written"], false);
    assert_eq!(cleared["value"], oga_config::DEFAULT_CALLER_PROMPT);

    let (status, refused) = json_response(
        request(
            &fixture.router,
            Method::PUT,
            "/api/caller-prompts",
            Body::from(json!({ "written": true, "value": "x".repeat(8_001) }).to_string()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        refused["error"],
        "invalid prompt config at caller_prompt: must be at most 8000 characters"
    );
}

#[tokio::test]
async fn plain_language_lookup_names_the_place_and_carries_source_when_asked() {
    let fixture = Fixture::new();
    fixture.write_source(
        "src/auth.ts",
        "export function checkAuth(token: string): boolean { return !!token; }\n",
    );
    let cwd = fixture.repository_cwd();

    let (status, body) = json_response(
        request(
            &fixture.router,
            Method::GET,
            &format!("/api/query?cwd={cwd}&q=where%20is%20checkAuth%20handled"),
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let anchors_only = body["markdown"].as_str().expect("markdown");
    assert!(anchors_only.contains("src/auth.ts:1#checkAuth"));
    assert!(!anchors_only.contains("return !!token"), "{anchors_only}");

    let (status, body) = json_response(
        request(
            &fixture.router,
            Method::GET,
            &format!("/api/query?cwd={cwd}&q=where%20is%20checkAuth%20handled&code=true"),
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let with_source = body["markdown"].as_str().expect("markdown");
    assert!(with_source.contains("src/auth.ts:1#checkAuth"));
    assert!(with_source.contains("return !!token"), "{with_source}");
}

#[tokio::test]
async fn plain_language_lookup_indexes_on_first_use_and_follows_edits() {
    let fixture = Fixture::new();
    fixture.write_source(
        "src/auth.ts",
        "export function checkAuth(token: string): boolean { return !!token; }\n",
    );
    let cwd = fixture.repository_cwd();

    let (status, body) = json_response(
        request(
            &fixture.router,
            Method::GET,
            &format!("/api/query?cwd={cwd}&q=where%20is%20checkAuth%20handled"),
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body["markdown"]
            .as_str()
            .expect("markdown")
            .contains("src/auth.ts:1#checkAuth")
    );

    fixture.write_source(
        "src/auth.ts",
        "import { log } from './log';\n\nlog('auth');\n\nexport function checkAuth(token: string): boolean { return !!token; }\n",
    );
    // Past the reconcile debounce window, so this question walks the tree
    // again instead of answering from the first question's stale index.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (status, body) = json_response(
        request(
            &fixture.router,
            Method::GET,
            &format!("/api/query?cwd={cwd}&q=where%20is%20checkAuth%20handled"),
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body["markdown"]
            .as_str()
            .expect("markdown")
            .contains("src/auth.ts:5#checkAuth")
    );
}

#[tokio::test]
async fn a_question_sees_an_edit_made_since_the_last_one() {
    let fixture = Fixture::new();
    fixture.write_source(
        "src/auth.ts",
        "export function checkAuth(token: string): boolean { return !!token; }\n",
    );
    let cwd = fixture.canonical_cwd();
    Command::new("git")
        .arg("-C")
        .arg(&cwd)
        .arg("init")
        .output()
        .expect("git is installed");

    let (status, _) = json_response(
        request(
            &fixture.router,
            Method::GET,
            &format!("/api/query?cwd={cwd}&q=where%20is%20checkAuth%20handled"),
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    fixture.write_source(
        "src/auth.ts",
        "import { log } from './log';\n\nlog('auth');\n\nexport function checkAuth(token: string): boolean { return !!token; }\n",
    );

    // A question right after an edit reads the edited file again rather than
    // answering from where the symbol used to be.
    let (status, body) = json_response(
        request(
            &fixture.router,
            Method::GET,
            &format!("/api/query?cwd={cwd}&q=where%20is%20checkAuth%20handled"),
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body["markdown"]
            .as_str()
            .expect("markdown")
            .contains("src/auth.ts:5#checkAuth")
    );

    // `oga query --init` walks too, and says what it found.
    let (status, _) = json_response(
        request(
            &fixture.router,
            Method::POST,
            &format!("/api/query/init?cwd={cwd}"),
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = json_response(
        request(
            &fixture.router,
            Method::GET,
            &format!("/api/query?cwd={cwd}&q=where%20is%20checkAuth%20handled"),
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body["markdown"]
            .as_str()
            .expect("markdown")
            .contains("src/auth.ts:5#checkAuth")
    );
}

#[tokio::test]
async fn a_question_right_after_a_branch_switch_answers_from_the_new_branch() {
    let fixture = Fixture::new();
    fixture.write_source(
        "src/auth.ts",
        "export function checkAuth(token: string): boolean { return !!token; }\n",
    );
    let cwd = fixture.canonical_cwd();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(&cwd)
            .args([
                "-c",
                "user.name=Oga",
                "-c",
                "user.email=oga@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .expect("git is installed");
        assert!(output.status.success(), "git {args:?}: {output:?}");
    };
    git(&["init", "--quiet", "--initial-branch=main"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "main"]);
    git(&["switch", "--quiet", "--create", "refunds"]);
    fixture.write_source(
        "src/billing.ts",
        "export function refundCard(): boolean { return true; }\n",
    );
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "refunds"]);
    git(&["switch", "--quiet", "main"]);

    let ask = || async {
        let (status, body) = json_response(
            request(
                &fixture.router,
                Method::GET,
                &format!("/api/query?cwd={cwd}&q=refundCard"),
                Body::empty(),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        body["markdown"].as_str().expect("markdown").to_owned()
    };
    let on_main = ask().await;
    assert!(!on_main.contains("src/billing.ts"), "{on_main}");

    git(&["switch", "--quiet", "refunds"]);
    let on_branch = ask().await;
    assert!(
        on_branch.contains("src/billing.ts:1#refundCard"),
        "a question asked straight after the switch answered from the old branch: {on_branch}"
    );
}

#[tokio::test]
async fn plain_language_lookup_inside_a_worktree_answers_from_the_checkout() {
    let fixture = Fixture::new();
    fixture.write_source(
        "src/auth.ts",
        "export function checkAuth(token: string): boolean { return !!token; }\n",
    );
    let origin = fixture.repository_cwd();

    // The checkout carries the same file on its own branch, moved down the
    // page, so the line in the answer says which tree it was read from.
    let checkout = tempfile::tempdir().expect("worktree directory");
    git_init(checkout.path());
    std::fs::create_dir_all(checkout.path().join("src")).expect("checkout source directory");
    std::fs::write(
        checkout.path().join("src/auth.ts"),
        "import { log } from './log';\n\nlog('auth');\n\nexport function checkAuth(token: string): boolean { return !!token; }\n",
    )
    .expect("checkout source writes");
    let checkout_cwd = std::fs::canonicalize(checkout.path())
        .expect("canonicalize worktree")
        .display()
        .to_string();
    fixture
        .store
        .repositories()
        .tasks()
        .insert(&Task {
            id: "worktree-task".into(),
            kind: Some(TaskKind::Delegated),
            profile_id: "profile".into(),
            model: "fake".into(),
            prompt: "work in a checkout".into(),
            cwd: checkout_cwd.clone(),
            state: TaskState::Running,
            created_at: "2026-01-01T00:00:00.000Z".into(),
            updated_at: "2026-01-01T00:00:00.000Z".into(),
            ..Task::default()
        })
        .expect("worktree task insert");
    // The task repository does not carry the checkout columns, so set them here.
    fixture
        .store
        .transaction(|tx| {
            tx.execute(
                "UPDATE tasks SET origin_cwd=?,worktree_path=?,worktree_branch=? WHERE id=?",
                rusqlite::params![&origin, &checkout_cwd, "task/checkout", "worktree-task"],
            )?;
            Ok(())
        })
        .expect("worktree columns");

    for cwd in [checkout_cwd.clone(), format!("{checkout_cwd}/")] {
        let (status, body) = json_response(
            request(
                &fixture.router,
                Method::GET,
                &format!("/api/query?cwd={cwd}&q=where%20is%20checkAuth%20handled"),
                Body::empty(),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "cwd {cwd}");
        assert!(
            body["markdown"]
                .as_str()
                .expect("markdown")
                .contains("src/auth.ts:5#checkAuth"),
            "cwd {cwd}"
        );
    }
}

/// A checkout's first lookup starts from its origin's index, and still
/// answers with what the checkout itself holds.
#[tokio::test]
async fn a_first_lookup_in_a_worktree_answers_from_the_checkout_after_its_origin_is_indexed() {
    let fixture = Fixture::new();
    fixture.write_source(
        "src/auth.ts",
        "export function checkAuth(token: string): boolean { return !!token; }\n",
    );
    fixture.write_source(
        "src/billing.ts",
        "export function chargeCard(): boolean { return true; }\n",
    );
    let origin = fixture.repository_cwd();
    let ask = |cwd: String, question: &'static str| {
        let router = fixture.router.clone();
        async move {
            let (status, body) = json_response(
                request(
                    &router,
                    Method::GET,
                    &format!("/api/query?cwd={cwd}&q={question}"),
                    Body::empty(),
                )
                .await,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            body["markdown"].as_str().expect("markdown").to_owned()
        }
    };
    assert!(
        ask(origin.clone(), "chargeCard")
            .await
            .contains("src/billing.ts:1#chargeCard")
    );

    let checkout = tempfile::tempdir().expect("worktree directory");
    git_init(checkout.path());
    std::fs::create_dir_all(checkout.path().join("src")).expect("checkout source directory");
    std::fs::write(
        checkout.path().join("src/auth.ts"),
        "import { log } from './log';\n\nlog('auth');\n\nexport function checkAuth(token: string): boolean { return !!token; }\n",
    )
    .expect("checkout source writes");
    std::fs::write(
        checkout.path().join("src/refund.ts"),
        "export function refundCard(): boolean { return true; }\n",
    )
    .expect("checkout source writes");
    let checkout_cwd = std::fs::canonicalize(checkout.path())
        .expect("canonicalize worktree")
        .display()
        .to_string();
    fixture
        .store
        .repositories()
        .tasks()
        .insert(&Task {
            id: "worktree-task".into(),
            kind: Some(TaskKind::Delegated),
            profile_id: "profile".into(),
            model: "fake".into(),
            prompt: "work in a checkout".into(),
            cwd: checkout_cwd.clone(),
            state: TaskState::Running,
            created_at: "2026-01-01T00:00:00.000Z".into(),
            updated_at: "2026-01-01T00:00:00.000Z".into(),
            ..Task::default()
        })
        .expect("worktree task insert");
    fixture
        .store
        .transaction(|tx| {
            tx.execute(
                "UPDATE tasks SET origin_cwd=?,worktree_path=?,worktree_branch=? WHERE id=?",
                rusqlite::params![&origin, &checkout_cwd, "task/checkout", "worktree-task"],
            )?;
            Ok(())
        })
        .expect("worktree columns");

    assert!(
        ask(checkout_cwd.clone(), "checkAuth")
            .await
            .contains("src/auth.ts:5#checkAuth")
    );
    assert!(
        ask(checkout_cwd.clone(), "refundCard")
            .await
            .contains("src/refund.ts:1#refundCard")
    );
    let deleted = ask(checkout_cwd, "chargeCard").await;
    assert!(!deleted.contains("src/billing.ts"), "{deleted}");
}

#[tokio::test]
async fn plain_language_lookup_in_an_unindexed_directory_says_so() {
    let fixture = Fixture::new();
    let empty = tempfile::tempdir().expect("empty directory");
    git_init(empty.path());
    let cwd = std::fs::canonicalize(empty.path())
        .expect("canonicalize empty directory")
        .display()
        .to_string();

    let (status, body) = json_response(
        request(
            &fixture.router,
            Method::GET,
            &format!("/api/query?cwd={cwd}&q=where%20is%20checkAuth%20handled"),
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["error"]
            .as_str()
            .expect("error")
            .contains("is not indexed"),
        "unexpected error: {body}"
    );
}

#[tokio::test]
async fn a_lookup_outside_any_repository_is_refused() {
    let fixture = Fixture::new();
    let loose = tempfile::tempdir().expect("loose directory");
    std::fs::write(
        loose.path().join("notes.ts"),
        "export function checkAuth() { return true; }\n",
    )
    .expect("loose source writes");
    let cwd = std::fs::canonicalize(loose.path())
        .expect("canonicalize loose directory")
        .display()
        .to_string();

    let (status, body) = json_response(
        request(
            &fixture.router,
            Method::GET,
            &format!("/api/query?cwd={cwd}&q=checkAuth"),
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]
            .as_str()
            .expect("error")
            .contains("is not a project repository"),
        "{body}"
    );
}

/// A question asked from inside a repository answers from the repository's
/// one index, narrowed to the folder it was asked from.
#[tokio::test]
async fn a_lookup_from_a_subfolder_answers_from_the_repository_index() {
    let fixture = Fixture::new();
    fixture.write_source(
        "src/auth.ts",
        "export function checkAuth(token: string): boolean { return !!token; }\n",
    );
    fixture.write_source(
        "lib/legacy.ts",
        "export function checkAuth(): boolean { return false; }\n",
    );
    let root = fixture.repository_cwd();

    let (status, body) = json_response(
        request(
            &fixture.router,
            Method::GET,
            &format!("/api/query?cwd={root}/src&q=checkAuth"),
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let markdown = body["markdown"].as_str().expect("markdown");
    assert!(markdown.contains("src/auth.ts:1#checkAuth"), "{markdown}");
    assert!(!markdown.contains("lib/legacy.ts"), "{markdown}");
    let indexed = fixture
        .store
        .with_connection(|connection| {
            let mut statement = connection.prepare("SELECT cwd FROM context_index")?;
            Ok(statement
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .expect("indexed folders read");
    assert_eq!(indexed, vec![root]);
}

#[tokio::test]
async fn removing_a_worktree_drops_its_code_index() {
    let fixture = Fixture::new();
    fixture.write_source(
        "src/auth.ts",
        "export function checkAuth(token: string): boolean { return !!token; }\n",
    );
    let origin = fixture.repository_cwd();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(&origin)
            .args([
                "-c",
                "user.name=Oga",
                "-c",
                "user.email=oga@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .expect("git is installed");
        assert!(output.status.success(), "git {args:?}: {output:?}");
    };
    git(&["add", "src"]);
    git(&["commit", "--quiet", "-m", "auth"]);
    let checkouts = tempfile::tempdir().expect("worktrees directory");
    let checkout = std::fs::canonicalize(checkouts.path())
        .expect("canonicalize worktrees")
        .join("auth-task");
    let checkout_cwd = checkout.display().to_string();
    git(&[
        "worktree",
        "add",
        "--quiet",
        "-b",
        "oga/auth",
        &checkout_cwd,
    ]);
    fixture.insert_task(&Task {
        id: "worktree-task".into(),
        kind: Some(TaskKind::Delegated),
        profile_id: "profile".into(),
        model: "fake".into(),
        prompt: "work in a checkout".into(),
        cwd: checkout_cwd.clone(),
        state: TaskState::Completed,
        created_at: "2026-01-01T00:00:00.000Z".into(),
        updated_at: "2026-01-01T00:00:00.000Z".into(),
        ..Task::default()
    });
    fixture
        .store
        .transaction(|tx| {
            tx.execute(
                "UPDATE tasks SET origin_cwd=?,worktree_path=?,worktree_branch=? WHERE id=?",
                rusqlite::params![&origin, &checkout_cwd, "oga/auth", "worktree-task"],
            )?;
            Ok(())
        })
        .expect("worktree columns");
    let indexed_rows = || {
        fixture
            .store
            .with_connection(|connection| {
                Ok(connection.query_row(
                    "SELECT (SELECT COUNT(*) FROM context_index WHERE cwd=?1) \
                     + (SELECT COUNT(*) FROM context_files WHERE cwd=?1) \
                     + (SELECT COUNT(*) FROM context_symbols WHERE cwd=?1)",
                    [&checkout_cwd],
                    |row| row.get::<_, i64>(0),
                )?)
            })
            .expect("index rows count")
    };

    let (status, body) = json_response(
        request(
            &fixture.router,
            Method::GET,
            &format!("/api/query?cwd={checkout_cwd}&q=checkAuth"),
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(indexed_rows() > 0, "the checkout was never indexed");

    let (status, body) = json_response(
        request(
            &fixture.router,
            Method::DELETE,
            "/api/tasks/worktree-task/worktree",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["checkout"], "removed", "{body}");
    assert_eq!(indexed_rows(), 0, "the removed checkout kept its index");
}

/// A task recorded with a trailing slash on its folder asks the same index
/// as a lookup from that folder.
#[tokio::test]
async fn a_task_folder_with_a_trailing_slash_shares_the_folder_index() {
    let fixture = Fixture::new();
    fixture.write_source(
        "src/auth.ts",
        "export function checkAuth(token: string): boolean { return !!token; }\n",
    );
    let cwd = fixture.repository_cwd();
    fixture.insert_task(&Task {
        id: "slashed-task".into(),
        kind: Some(TaskKind::Delegated),
        profile_id: "profile".into(),
        model: "fake".into(),
        prompt: "look something up".into(),
        cwd: format!("{cwd}/"),
        state: TaskState::Running,
        scope: TaskScope {
            read: vec!["**".into()],
            write: Vec::new(),
        },
        created_at: "2026-01-01T00:00:00.000Z".into(),
        updated_at: "2026-01-01T00:00:00.000Z".into(),
        ..Task::default()
    });

    for query in [
        "/api/query?task=slashed-task&q=checkAuth".to_owned(),
        format!("/api/query?cwd={cwd}&q=checkAuth"),
    ] {
        let (status, body) =
            json_response(request(&fixture.router, Method::GET, &query, Body::empty()).await).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            body["markdown"]
                .as_str()
                .expect("markdown")
                .contains("src/auth.ts:1#checkAuth"),
            "{body}"
        );
    }
    let indexed = fixture
        .store
        .with_connection(|connection| {
            let mut statement = connection.prepare("SELECT cwd FROM context_index")?;
            Ok(statement
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .expect("indexed folders read");
    assert_eq!(indexed, vec![cwd]);
}

#[tokio::test]
async fn transport_preference_routes_report_what_a_new_session_would_use() {
    let fixture = Fixture::new();

    let (status, current) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/profiles/profile/transport",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        current,
        json!({
            "preference": "auto",
            "transport": "acp",
            "adapter": "antigravity-acp",
            "reason": null,
        })
    );

    fixture
        .store
        .repositories()
        .profiles()
        .insert(
            &Profile {
                id: "pi".into(),
                label: "Pi".into(),
                provider: Provider::Pi,
                default_model: "fake".into(),
                enabled: true,
                env: BTreeMap::new(),
                capabilities: vec![],
                command: None,
            },
            "2026-01-01T00:00:00.000Z",
        )
        .expect("profile insert");
    let (status, current) = json_response(
        request(
            &fixture.router,
            Method::GET,
            "/api/profiles/pi/transport",
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        current,
        json!({
            "preference": "auto",
            "transport": "acp",
            "adapter": "pi-acp",
            "reason": null,
        })
    );

    let (status, chosen) = json_response(
        request(
            &fixture.router,
            Method::PUT,
            "/api/profiles/pi/transport",
            Body::from(json!({"preference": "cli"}).to_string()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        chosen,
        json!({
            "preference": "cli",
            "transport": "cli",
            "adapter": "pi-acp",
            "reason": "preference",
        })
    );

    let (status, _) = json_response(
        request(
            &fixture.router,
            Method::PUT,
            "/api/profiles/missing/transport",
            Body::from(json!({"preference": "cli"}).to_string()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_save_waiting_on_the_database_leaves_other_requests_answered() {
    let fixture = Fixture::new();
    let store = fixture.store.clone();
    let (locked, holding) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let writer = std::thread::spawn(move || {
        store
            .transaction(|_| {
                locked.send(()).expect("lock held");
                let _ = released.recv_timeout(Duration::from_secs(20));
                Ok(())
            })
            .expect("held write");
    });
    holding.recv().expect("writer holds the lock");

    let (saved, save_status) = std::sync::mpsc::channel();
    let router = fixture.router.clone();
    tokio::spawn(async move {
        let body = Body::from(json!({ "font": "system" }).to_string());
        let response = request(&router, Method::PUT, "/api/appearance", body).await;
        let _ = saved.send(response.status());
    });
    std::thread::sleep(Duration::from_millis(200));
    let (answered, health_status) = std::sync::mpsc::channel();
    let router = fixture.router.clone();
    tokio::spawn(async move {
        let response = request(&router, Method::GET, "/health", Body::empty()).await;
        let _ = answered.send(response.status());
    });
    let health = health_status.recv_timeout(Duration::from_secs(2));
    release.send(()).expect("release the lock");
    writer.join().expect("writer thread");

    assert_eq!(health, Ok(StatusCode::OK));
    assert_eq!(
        save_status.recv_timeout(Duration::from_secs(10)),
        Ok(StatusCode::OK)
    );
}

#[tokio::test]
async fn the_enabled_model_read_lists_only_enabled_workers_and_their_enabled_models() {
    let fixture = Fixture::new();
    fixture
        .store
        .repositories()
        .profiles()
        .insert(
            &Profile {
                id: "enabled-read-claude".into(),
                label: "Claude".into(),
                provider: Provider::Claude,
                default_model: "sonnet".into(),
                enabled: true,
                env: BTreeMap::new(),
                capabilities: Vec::new(),
                command: None,
            },
            "2026-01-01T00:00:00.000Z",
        )
        .expect("profile insert");
    fixture
        .store
        .repositories()
        .settings()
        .put(
            &oga_config::canonical_cwd(oga_config::global_cwd())
                .display()
                .to_string(),
            oga_config::MODEL_SETTINGS_KEY,
            &json!({ "profiles": {
                "profile": { "enabled": false, "modelEnabled": { "fake": true } },
                "enabled-read-claude": { "modelEnabled": { "opus": true, "haiku": false } },
            } })
            .to_string(),
            "2026-01-01T00:00:00.000Z",
        )
        .expect("model settings");
    let read = |query: &'static str| {
        let router = fixture.router.clone();
        let cwd = fixture.cwd.clone();
        async move {
            json_response(
                request(
                    &router,
                    Method::GET,
                    &format!("/api/model-settings?cwd={cwd}{query}"),
                    Body::empty(),
                )
                .await,
            )
            .await
        }
    };
    let model_ids = |worker: &Value| {
        worker["models"]
            .as_array()
            .expect("models")
            .iter()
            .map(|model| model["id"].as_str().expect("model id").to_owned())
            .collect::<Vec<_>>()
    };

    let (status, full) = read("").await;
    assert_eq!(status, StatusCode::OK);
    let (status, enabled) = read("&enabled=true").await;
    assert_eq!(status, StatusCode::OK);

    let full_workers = full["workers"].as_array().expect("workers");
    assert!(full_workers.iter().any(|worker| worker["id"] == "profile"));
    let full_claude = full_workers
        .iter()
        .find(|worker| worker["id"] == "enabled-read-claude")
        .expect("claude in the full read");
    assert!(model_ids(full_claude).contains(&"haiku".to_owned()));

    let workers = enabled["workers"].as_array().expect("workers");
    assert_eq!(
        workers
            .iter()
            .map(|worker| worker["id"].as_str().expect("worker id"))
            .collect::<Vec<_>>(),
        ["enabled-read-claude"]
    );
    let models = model_ids(&workers[0]);
    assert!(models.contains(&"opus".to_owned()));
    assert!(!models.contains(&"haiku".to_owned()));
    assert!(
        workers[0]["models"]
            .as_array()
            .expect("models")
            .iter()
            .all(|model| model["enabled"] == true)
    );
    assert_eq!(enabled["revision"], full["revision"]);
}

#[tokio::test]
async fn a_live_page_shows_the_command_a_shell_call_got_before_the_page() {
    let fixture = Fixture::new();
    let append = |kind: &str, payload: Value| {
        let Value::Object(payload) = payload else {
            panic!("payload is an object")
        };
        fixture
            .store
            .repositories()
            .events()
            .append(&TaskEvent {
                id: 0,
                task_id: "task".into(),
                kind: kind.into(),
                state: TaskState::Running,
                payload: payload.into_iter().collect(),
                created_at: "2026-01-01T00:00:40.000Z".into(),
                turn_id: Some(1),
            })
            .expect("event insert")
    };
    let meta = json!({"claudeCode": {"toolName": "Bash"}});
    append(
        "agent.tool_call",
        json!({
            "sessionUpdate": "tool_call", "toolCallId": "call", "title": "Terminal",
            "kind": "execute", "rawInput": {}, "_meta": meta,
        }),
    );
    let named = append(
        "agent.tool_call_update",
        json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "call",
            "title": "git branch --show-current",
            "rawInput": {"command": "git branch --show-current"}, "_meta": meta,
        }),
    );
    append(
        "agent.tool_call_update",
        json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "call", "status": "completed",
            "content": [{"type": "content", "content": {"type": "text", "text": "main"}}],
            "rawOutput": "main", "_meta": meta,
        }),
    );

    let (status, body) = json_response(
        request(
            &fixture.router,
            Method::GET,
            &format!("/api/tasks/task/events?after={named}"),
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let events = body["events"].as_array().expect("events");
    assert_eq!(events.len(), 1, "only the rows after the cursor come back");
    assert_eq!(
        events[0]["presentation"]["command"],
        "git branch --show-current"
    );
}

#[tokio::test]
async fn a_live_page_counts_the_codex_subagents_that_started_before_the_page() {
    let fixture = Fixture::new();
    fixture
        .store
        .transaction(|tx| Ok(tx.execute("UPDATE profiles SET provider='codex'", [])?))
        .expect("a Codex profile");
    let append = |item: Value| {
        let payload = json!({"type": "item.completed", "item": item});
        fixture
            .store
            .repositories()
            .events()
            .append(&TaskEvent {
                id: 0,
                task_id: "task".into(),
                kind: "agent.item.completed".into(),
                state: TaskState::Running,
                payload: serde_json::from_value(payload).expect("an object"),
                created_at: "2026-01-01T00:00:40.000Z".into(),
                turn_id: Some(1),
            })
            .expect("event insert")
    };
    let spawn = |id: &str| {
        append(json!({
            "id": id, "type": "collab_tool_call", "tool": "spawn_agent",
            "receiver_thread_ids": [format!("thread-{id}")], "status": "completed",
        }))
    };
    let finished =
        |id: &str| append(json!({"id": id, "type": "sub_agent_activity", "kind": "completed"}));
    spawn("one");
    let launched = spawn("two");
    let first = finished("three");
    finished("four");

    let mut ends = Vec::new();
    for after in [launched, first] {
        let path = format!("/api/tasks/task/events?after={after}");
        let response = request(&fixture.router, Method::GET, &path, Body::empty()).await;
        let (_, body) = json_response(response).await;
        let rows = body["events"].as_array().expect("events");
        ends.push(
            rows.iter()
                .map(|row| row["openSubagents"].clone())
                .collect::<Vec<_>>(),
        );
    }

    assert_eq!(
        ends,
        [vec![Value::Null, json!("done")], vec![json!("done")]]
    );
}

#[tokio::test]
async fn global_settings_refuse_duplicate_creates_and_stale_removals() {
    let fixture = Fixture::new();
    let path = "/api/memories/global";
    let mut change = json!({"action":"set","key":"style","value":"plain","expectedVersion":0});
    for (version, value, status) in [
        (0, "plain", StatusCode::OK),
        (0, "other", StatusCode::BAD_REQUEST),
        (1, "short", StatusCode::OK),
    ] {
        change["expectedVersion"] = json!(version);
        change["value"] = json!(value);
        let (actual, body) = json_response(
            request(
                &fixture.router,
                Method::POST,
                path,
                Body::from(change.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(actual, status, "{body}");
    }
    change["action"] = json!("remove");
    let (status, _) = json_response(
        request(
            &fixture.router,
            Method::POST,
            path,
            Body::from(change.to_string()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, entries) =
        json_response(request(&fixture.router, Method::GET, path, Body::empty()).await).await;
    assert_eq!(entries[0]["value"], "short");
    change["expectedVersion"] = entries[0]["version"].clone();
    let (_, entries) = json_response(
        request(
            &fixture.router,
            Method::POST,
            path,
            Body::from(change.to_string()),
        )
        .await,
    )
    .await;
    assert_eq!(entries, json!([]));
}
