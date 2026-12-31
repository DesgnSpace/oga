//! Tool commands through the `oga` binary against a real broker: what a
//! caller types reaches the saved task, and refusals say what to run instead.

use std::{
    fs,
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

use oga_domain::{Profile, Provider, Task, TaskKind, TaskState};
use oga_store::Store;
use serde_json::{Value, json};
use tempfile::TempDir;

/// Held until then, so no provider ever runs in these tests.
const LATER: &str = "2099-01-01T00:00:00Z";

struct Broker(Child);

impl Drop for Broker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Oga {
    home: TempDir,
    port: u16,
    _broker: Broker,
}

impl Oga {
    /// A broker with one account, `main`, that may run the model `fake`.
    fn start() -> Self {
        let home = TempDir::new().expect("temporary home");
        let store = Store::open_writable(home.path().join("oga.db")).expect("store");
        store
            .repositories()
            .profiles()
            .insert(
                &Profile {
                    id: "main".into(),
                    label: "Main".into(),
                    provider: Provider::Antigravity,
                    default_model: "fake".into(),
                    enabled: true,
                    env: Default::default(),
                    capabilities: Vec::new(),
                    command: None,
                },
                "2026-01-01T00:00:00.000Z",
            )
            .expect("profile");
        store
            .repositories()
            .settings()
            .put(
                &oga_config::canonical_cwd(home.path()).display().to_string(),
                oga_config::MODEL_SETTINGS_KEY,
                &json!({ "profiles": { "main": { "modelEnabled": { "fake": true } } } })
                    .to_string(),
                "2026-01-01T00:00:00.000Z",
            )
            .expect("model settings");
        drop(store);
        Self::serve(home)
    }

    fn serve(home: TempDir) -> Self {
        fs::create_dir_all(home.path().join("project")).expect("project");
        let shell = home.path().join("shell");
        fs::write(
            &shell,
            "#!/bin/sh\nprintf '__OGA_PATH__/usr/bin:/bin__OGA_END__'\n",
        )
        .expect("shell script");
        fs::set_permissions(&shell, fs::Permissions::from_mode(0o755)).expect("executable");
        let port = TcpListener::bind(("127.0.0.1", 0))
            .and_then(|listener| listener.local_addr())
            .expect("free port")
            .port();
        let broker = Broker(
            Command::new(env!("CARGO_BIN_EXE_oga-cli"))
                .args(["serve", "--port", &port.to_string()])
                .env("HOME", home.path())
                .env("OGA_DB", home.path().join("oga.db"))
                .env("SHELL", &shell)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("broker started"),
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        while TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(Instant::now() < deadline, "the broker never listened");
            std::thread::sleep(Duration::from_millis(20));
        }
        Self {
            home,
            port,
            _broker: broker,
        }
    }

    fn project(&self) -> PathBuf {
        oga_config::canonical_cwd(self.home.path().join("project"))
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_oga-cli"));
        command
            .args(args)
            .current_dir(self.project())
            .env("HOME", self.home.path())
            .env("OGA_DB", self.home.path().join("oga.db"))
            .env("OGA_PORT", self.port.to_string())
            .env("USER", "dana")
            .env_remove("OGA_TASK_ID");
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("oga ran")
    }

    fn json(&self, args: &[&str]) -> Value {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "oga {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("JSON output")
    }

    /// A task held until far off, delegated with these extra flags.
    fn delegate(&self, extra: &[&str]) -> String {
        let mut args = vec![
            "delegate",
            "restyle the button",
            "--worker",
            "main",
            "--model",
            "fake",
            "--start-at",
            LATER,
            "--json",
        ];
        args.extend_from_slice(extra);
        self.json(&args)["id"].as_str().expect("task id").to_owned()
    }

    fn inspect(&self, id: &str) -> Value {
        self.json(&["inspect", id, "--json", "--fields", "all"])
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Bug caught: a scope or other option given on the command line never
/// reaches the task, so a worker meant to be read-only can change anything.
#[test]
fn delegate_flags_reach_the_saved_task() {
    let oga = Oga::start();
    let first = oga.delegate(&[]);

    let id = oga.delegate(&[
        "--read",
        "src",
        "--write",
        "none",
        "--title",
        "Button colours",
        "--depends-on",
        &first,
        "--on-blocker-failure",
        "run",
        "--timeout",
        "45m",
    ]);

    let task = oga.inspect(&id);
    assert_eq!(
        task["scope"],
        json!({ "read": ["src"], "write": [] }),
        "{task}"
    );
    assert_eq!(task["title"], "Button colours");
    assert_eq!(task["dependsOn"], json!([first]));
    assert_eq!(task["onBlockerFailure"], "run");
    assert_eq!(task["timeoutMs"], 45 * 60 * 1000);
}

/// Bug caught: a worker that may not hand work onward runs `oga delegate` in
/// its shell and starts a task anyway, getting around the MCP refusal.
#[test]
fn a_worker_without_delegate_rights_cannot_delegate_from_its_shell() {
    let oga = Oga::start();
    let store = Store::open_writable(oga.home.path().join("oga.db")).expect("store");
    let worker = "11111111-0000-4000-8000-000000000000";
    store
        .repositories()
        .tasks()
        .insert(&Task {
            id: worker.into(),
            kind: Some(TaskKind::Delegated),
            profile_id: "main".into(),
            model: "fake".into(),
            prompt: "fix it".into(),
            cwd: oga.project().display().to_string(),
            state: TaskState::Running,
            can_delegate: false,
            created_at: "2026-01-01T00:00:00.000Z".into(),
            updated_at: "2026-01-01T00:00:00.000Z".into(),
            ..Task::default()
        })
        .expect("worker task");
    drop(store);

    let refused = oga
        .command(&["delegate", "more work", "--start-at", LATER])
        .env("OGA_TASK_ID", worker)
        .output()
        .expect("oga ran");
    let listed = oga.json(&["tasks", "--with-archived", "--json"]);

    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("cannot hand work onward"),
        "{}",
        stderr(&refused)
    );
    assert_eq!(listed.as_array().map(Vec::len), Some(1), "{listed}");
}

/// Bug caught: a refused call names MCP tools the reader cannot type, or
/// none, so they are left guessing what to run instead.
#[test]
fn a_refusal_names_the_command_that_fits() {
    let oga = Oga::start();
    let id = oga.delegate(&[]);

    let refused = oga.run(&["steer", &id, "-m", "use the blue token"]);

    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains(&format!("oga edit {id}")),
        "{}",
        stderr(&refused)
    );
}

/// Bug caught: `restore` sends the archive call without `archived: false`,
/// so restoring a task archives it again and it stays hidden.
#[test]
fn restore_brings_an_archived_task_back() {
    let oga = Oga::start();
    let id = oga.delegate(&[]);

    let archived = oga.run(&["archive", &id[..8]]);
    let hidden = oga.json(&["tasks", "--json"]);
    let restored = oga.run(&["restore", &id[..8]]);
    let shown = oga.json(&["tasks", "--json"]);

    assert!(
        stdout(&archived).starts_with(&format!("Archived {id}")),
        "{}",
        stdout(&archived)
    );
    assert_eq!(hidden, json!([]));
    assert!(
        stdout(&restored).starts_with(&format!("Restored {id}")),
        "{}",
        stdout(&restored)
    );
    assert_eq!(shown[0]["id"], id);
}

/// Bug caught: `complete` records no reason or no checker, so nobody can
/// later tell why a run that never finished counts as done.
#[test]
fn complete_records_who_checked_and_why() {
    let oga = Oga::start();
    let id = oga.delegate(&[]);

    let without_reason = oga.run(&["complete", &id]);
    let completed = oga.run(&["complete", &id, "-m", "merged in #164"]);
    let task = oga.inspect(&id);

    assert!(stderr(&without_reason).contains("complete needs -m"));
    assert!(completed.status.success(), "{}", stderr(&completed));
    assert_eq!(task["state"], "completed");
    let completion = task["completion"].to_string();
    assert!(completion.contains("dana"), "{completion}");
    assert!(completion.contains("merged in #164"), "{completion}");
}

/// Bug caught: `oga models` reads the global settings instead of the
/// broker's, or drops rows, so a caller cannot see what it may run.
#[test]
fn models_lists_what_each_worker_may_run() {
    let oga = Oga::start();

    let listed = oga.run(&["models", "--no-usage"]);

    assert!(listed.status.success(), "{}", stderr(&listed));
    let line = stdout(&listed)
        .lines()
        .find(|line| line.starts_with("main"))
        .map(str::to_owned);
    assert!(
        line.as_deref().is_some_and(|line| line.contains("fake")),
        "{}",
        stdout(&listed)
    );
}

/// Bug caught: `oga health` reports the local binary instead of asking the
/// broker, so it says all is well while no broker runs.
#[test]
fn health_fails_when_no_broker_runs() {
    let oga = Oga::start();
    let unused = TcpListener::bind(("127.0.0.1", 0))
        .and_then(|listener| listener.local_addr())
        .expect("free port")
        .port();

    let up = oga.json(&["health", "--json"]);
    let down = oga
        .command(&["health"])
        .env("OGA_PORT", unused.to_string())
        .output()
        .expect("oga ran");

    assert_eq!(up["status"], "ok");
    assert!(!down.status.success());
    assert!(stderr(&down).contains("not running"), "{}", stderr(&down));
}

/// Bug caught: a project with nothing to clean is reported as an error, so
/// scripts that tidy up after every run fail.
#[test]
fn worktree_remove_on_a_clean_project_says_nothing_is_there() {
    let oga = Oga::start();
    let project = oga.project().display().to_string();

    let output = oga.run(&["worktree", "remove", "--project", &project]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("no settled checkouts"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn models_recovers_without_refresh_and_keeps_the_last_complete_catalog() {
    let home = TempDir::new().unwrap();
    let binary = home.path().join("opencode2");
    let answer = home.path().join("answer");
    fs::write(
        &binary,
        r#"#!/bin/sh
if [ "$1" = models ]; then
    echo opencode/a-free
    echo opencode/b-free
else
    cat "$HOME/answer"
fi
"#,
    )
    .unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    let store = Store::open_writable(home.path().join("oga.db")).unwrap();
    let now = "2026-01-01T00:00:00.000Z";
    store
        .repositories()
        .profiles()
        .insert(
            &Profile {
                id: "opencode2".into(),
                label: "OpenCode".into(),
                provider: Provider::OpenCode2,
                default_model: "openai/default".into(),
                enabled: true,
                env: [("OPENCODE2_BIN".into(), binary.display().to_string())].into(),
                capabilities: vec![],
                command: None,
            },
            now,
        )
        .unwrap();
    store
        .repositories()
        .settings()
        .put(
            &oga_config::canonical_cwd(home.path()).display().to_string(),
            oga_config::MODEL_SETTINGS_KEY,
            &json!({"profiles":{"opencode2":{"models":{
                "openai/default":true, "opencode/a-free":true, "opencode/b-free":true
            }}}})
            .to_string(),
            now,
        )
        .unwrap();
    drop(store);
    let oga = Oga::serve(home);
    let list = || oga.json(&["models", "--json", "--worker", "opencode2"]);
    let first = list();
    assert_eq!(first["models"][0]["model"], "openai/default");
    let a = json!({"providerID":"opencode","id":"a-free"});
    let b = json!({"providerID":"opencode","id":"b-free"});
    let wait_for_model = |id: &str| {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let result = list();
            if result["models"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["model"] == id)
            {
                return result;
            }
            assert!(Instant::now() < deadline, "still missing {id}: {result}");
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    fs::write(&answer, json!({"data":[a]}).to_string()).unwrap();
    let partial = wait_for_model("opencode/a-free");
    assert!(partial["warnings"].is_array());
    fs::write(&answer, json!({"data":[a,b]}).to_string()).unwrap();
    let recovered = wait_for_model("opencode/b-free");
    assert_eq!(recovered["usage"]["opencode2"]["known"], false);
    assert!(recovered.get("warnings").is_none());
    assert!(first["warnings"].is_array());
    let subset = json!({"data":[a]}).to_string();
    for incomplete in [subset.clone(), subset, "{".into()] {
        fs::write(&answer, incomplete).unwrap();
        let result = oga.json(&["models", "--json", "--refresh"]);
        assert_eq!(result["models"][0]["model"], "opencode/a-free");
        assert_eq!(result["models"][1]["model"], "opencode/b-free");
        assert!(result["warnings"].is_array());
    }
    let disabled = json!({"providerID":"opencode","id":"b-free","enabled":false});
    fs::write(&answer, json!({"data":[a,disabled]}).to_string()).unwrap();
    let result = oga.json(&["models", "--json", "--refresh"]);
    assert_eq!(result["models"].as_array().unwrap().len(), 1);
    assert_eq!(result["models"][0]["model"], "opencode/a-free");
}
