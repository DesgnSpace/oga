//! `oga watch` follows a task to its ending even when the event socket drops.

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    path::Path,
    process::{Command, Output},
    thread,
    time::Duration,
};

use oga_domain::{Profile, Provider, Task, TaskKind, TaskState};
use oga_store::Store;
use tempfile::TempDir;

const TASK_ID: &str = "0b8263f2-0000-4000-8000-000000000000";
const HELLO: &str =
    r#"{"hello":{"version":"test","mcpContractVersion":1,"initialCursor":0,"streamFloor":0}}"#;

fn seed_running_task(database: &Path) -> Store {
    let store = Store::open_writable(database).expect("store");
    store
        .repositories()
        .profiles()
        .insert(
            &Profile {
                id: "main".into(),
                label: "Main".into(),
                provider: Provider::Claude,
                default_model: "sonnet".into(),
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
        .tasks()
        .insert(&Task {
            id: TASK_ID.into(),
            kind: Some(TaskKind::Delegated),
            profile_id: "main".into(),
            model: "sonnet".into(),
            prompt: "work".into(),
            cwd: "/project".into(),
            state: TaskState::Running,
            created_at: "2026-01-01T00:00:00.000Z".into(),
            updated_at: "2026-01-01T00:00:00.000Z".into(),
            ..Task::default()
        })
        .expect("task");
    store
}

/// An event socket that greets the watcher and then hangs up, as a broker
/// does when it restarts.
fn socket_that_hangs_up(path: &Path) -> thread::JoinHandle<()> {
    let listener = UnixListener::bind(path).expect("socket");
    thread::spawn(move || {
        let (stream, _) = listener.accept().expect("watcher connected");
        let mut subscribe = String::new();
        BufReader::new(stream.try_clone().expect("clone"))
            .read_line(&mut subscribe)
            .expect("subscribe frame");
        let mut stream = stream;
        writeln!(stream, "{HELLO}").expect("hello");
    })
}

fn complete(store: &Store) {
    store
        .transaction(|tx| {
            tx.execute(
                "UPDATE tasks SET state='completed',updated_at='2026-01-01T00:01:00.000Z' WHERE id=?",
                [TASK_ID],
            )?;
            Ok(())
        })
        .expect("task completes");
}

/// An event socket that greets the watcher and then says nothing, so only the
/// watch's own deadline can end the wait.
fn socket_that_goes_quiet(path: &Path) -> thread::JoinHandle<()> {
    let listener = UnixListener::bind(path).expect("socket");
    thread::spawn(move || {
        let (stream, _) = listener.accept().expect("watcher connected");
        let mut subscribe = String::new();
        BufReader::new(stream.try_clone().expect("clone"))
            .read_line(&mut subscribe)
            .expect("subscribe frame");
        let mut stream = stream;
        writeln!(stream, "{HELLO}").expect("hello");
        thread::sleep(Duration::from_secs(4));
    })
}

fn watch(home: &Path, socket: &Path, task_ids: &[&str], timeout: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oga-cli"))
        .arg("watch")
        .args(task_ids)
        .args(["--timeout", timeout])
        .env("HOME", home)
        .env("OGA_DB", home.join("oga.db"))
        .env("OGA_SOCK", socket)
        .env_remove("OGA_TASK_ID")
        .output()
        .expect("oga ran")
}

#[test]
fn watch_keeps_following_a_task_after_the_event_socket_drops() {
    let home = TempDir::new().expect("temporary home");
    let store = seed_running_task(&home.path().join("oga.db"));
    let socket = home.path().join("e.sock");
    let hung_up = socket_that_hangs_up(&socket);

    let finisher = thread::spawn(move || {
        thread::sleep(Duration::from_millis(1_500));
        complete(&store);
        store
    });

    let output = watch(home.path(), &socket, &[TASK_ID], "30s");
    hung_up.join().expect("socket thread");
    let _store = finisher.join().expect("finisher thread");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(r#""type":"settled""#) && stdout.contains(r#""state":"completed""#),
        "watch should report the ending, got stdout {stdout:?}, stderr {:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn watch_that_runs_out_of_time_says_so_instead_of_blaming_the_socket() {
    let home = TempDir::new().expect("temporary home");
    let _store = seed_running_task(&home.path().join("oga.db"));
    let socket = home.path().join("e.sock");
    let silent = socket_that_goes_quiet(&socket);

    let output = watch(home.path(), &socket, &[TASK_ID], "1s");
    silent.join().expect("socket thread");

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("event socket lost"),
        "a timeout is not a lost socket: {stderr:?}"
    );
}

#[test]
fn watch_reports_a_task_that_ended_while_the_event_socket_said_nothing() {
    let home = TempDir::new().expect("temporary home");
    let store = seed_running_task(&home.path().join("oga.db"));
    let socket = home.path().join("e.sock");
    let silent = socket_that_goes_quiet(&socket);
    complete(&store);

    let output = watch(home.path(), &socket, &[TASK_ID], "1s");
    silent.join().expect("socket thread");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(r#""state":"completed""#),
        "a finished task is reported even when no event said so, got {stdout:?}"
    );
    assert_eq!(output.status.code(), Some(0));
}

const SECOND_ID: &str = "134c73ce-0000-4000-8000-000000000000";

fn park_in_needs_input(store: &Store) {
    store
        .transaction(|tx| {
            tx.execute(
                "UPDATE tasks SET state='needs_input',question='Which branch?',updated_at='2026-01-01T00:01:00.000Z' WHERE id=?",
                [TASK_ID],
            )?;
            Ok(())
        })
        .expect("task parks");
}

/// The second task waits on the first, so it cannot end until the first is
/// answered. The watch must still wake its caller.
#[test]
fn watch_exits_when_one_task_needs_input_while_another_still_waits_on_it() {
    let home = TempDir::new().expect("temporary home");
    let store = seed_running_task(&home.path().join("oga.db"));
    let mut waiting = store
        .repositories()
        .tasks()
        .get(TASK_ID)
        .expect("read")
        .expect("task");
    waiting.id = SECOND_ID.into();
    waiting.state = TaskState::Queued;
    store
        .repositories()
        .tasks()
        .insert(&waiting)
        .expect("second task");
    let socket = home.path().join("e.sock");
    let hung_up = socket_that_hangs_up(&socket);

    let parker = thread::spawn(move || {
        thread::sleep(Duration::from_millis(1_500));
        park_in_needs_input(&store);
        store
    });

    let output = watch(home.path(), &socket, &[TASK_ID, SECOND_ID], "20s");
    hung_up.join().expect("socket thread");
    let _store = parker.join().expect("parker thread");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(TASK_ID) && stdout.contains("Which branch?"),
        "watch should name the task and its question, got {stdout:?}"
    );
    assert_eq!(
        output.status.code(),
        Some(3),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

const CHAIN: [&str; 3] = [
    TASK_ID,
    "2c4f1a90-0000-4000-8000-000000000000",
    "3d5e2b01-0000-4000-8000-000000000000",
];

/// The first task runs; each later one is pending on the one before it.
fn seed_chain(database: &Path) -> Store {
    let store = seed_running_task(database);
    let mut task = store
        .repositories()
        .tasks()
        .get(TASK_ID)
        .expect("read")
        .expect("task");
    task.state = TaskState::Pending;
    for pair in CHAIN.windows(2) {
        task.id = pair[1].into();
        store.repositories().tasks().insert(&task).expect("task");
        store
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO task_dependencies(task_id,blocker_id) VALUES(?,?)",
                    [pair[1], pair[0]],
                )?;
                Ok(())
            })
            .expect("dependency");
    }
    store
}

/// Completes `count` tasks one at a time and starts the next, as a released
/// dependency does.
fn settle_chain(store: Store, count: usize) -> thread::JoinHandle<Store> {
    thread::spawn(move || {
        for (index, id) in CHAIN.iter().enumerate().take(count) {
            thread::sleep(Duration::from_millis(400));
            store
                .transaction(|tx| {
                    tx.execute("UPDATE tasks SET state='completed' WHERE id=?", [id])?;
                    if let Some(next) = CHAIN.get(index + 1) {
                        tx.execute("UPDATE tasks SET state='running' WHERE id=?", [next])?;
                    }
                    Ok(())
                })
                .expect("chain step");
        }
        store
    })
}

/// Guards against a timeout exiting 0 ("all ended") because some tasks settled
/// while later ones in the chain still run or wait.
#[test]
fn watch_that_times_out_mid_chain_does_not_report_the_chain_done() {
    let home = TempDir::new().expect("temporary home");
    let store = seed_chain(&home.path().join("oga.db"));
    let socket = home.path().join("e.sock");
    let hung_up = socket_that_hangs_up(&socket);
    let settler = settle_chain(store, 2);

    let output = watch(home.path(), &socket, &CHAIN, "3s");
    hung_up.join().expect("socket thread");
    let _store = settler.join().expect("settler thread");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.matches(r#""type":"settled""#).count(),
        2,
        "the first 2 tasks ended, the last still runs: {stdout:?}"
    );
    assert_eq!(output.status.code(), Some(1), "stdout: {stdout}");
}

/// Guards against a task pending on a dependency counting as ended.
#[test]
fn watch_on_a_chain_exits_once_the_last_task_settles() {
    let home = TempDir::new().expect("temporary home");
    let store = seed_chain(&home.path().join("oga.db"));
    let socket = home.path().join("e.sock");
    let hung_up = socket_that_hangs_up(&socket);
    let settler = settle_chain(store, CHAIN.len());

    let output = watch(home.path(), &socket, &CHAIN, "20s");
    hung_up.join().expect("socket thread");
    let _store = settler.join().expect("settler thread");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let last = stdout.lines().last().unwrap_or_default();
    assert!(
        last.contains(r#""type":"settled""#) && last.contains(CHAIN[2]),
        "the watch ends on the last task's settle: {stdout:?}"
    );
    assert_eq!(output.status.code(), Some(0), "stdout: {stdout}");
}
