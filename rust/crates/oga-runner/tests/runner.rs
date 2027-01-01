use std::{collections::BTreeMap, fs, path::Path, time::Duration};

use oga_domain::Provider;
use oga_runner::{
    Liveness, OutputStream, ProviderRunner, RunRequest, RunResult, RunnerConfig, RunnerEvent,
    Termination,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::time::sleep;

fn fake(mode: &str, cwd: &Path) -> RunRequest {
    fake_for(Provider::Claude, mode, cwd)
}

fn fake_for(provider: Provider, mode: &str, cwd: &Path) -> RunRequest {
    RunRequest::new(
        provider,
        vec![
            std::env::var("CARGO_BIN_EXE_fake-provider").expect("fake provider binary"),
            mode.into(),
        ],
        cwd,
    )
}

#[tokio::test]
async fn codex_events_arrive_before_the_process_exits() {
    let temp = TempDir::new().expect("temporary directory");
    let process = runner(8 * 1024, 64 * 1024)
        .spawn(
            fake_for(Provider::Codex, "codex-stream", temp.path())
                .with_env(env(&[("FAKE_PROVIDER_DELAY_MS", "100")]))
                .with_live_events(),
        )
        .await
        .expect("provider spawned");
    let mut events = process
        .take_provider_events()
        .expect("provider event stream");

    let first = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .expect("first Codex event before process exit")
        .expect("Codex event");
    assert_eq!(first.provider, Provider::Codex);
    assert_eq!(first.payload["type"], "thread.started");
    assert!(matches!(process.liveness(), Liveness::Alive));

    let second = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .expect("second Codex event before process exit")
        .expect("Codex event");
    assert_eq!(second.payload["type"], "item.started");

    let result = process.wait().await.expect("provider result");
    assert_eq!(result.events.len(), 4);
}

fn runner(max_output_bytes: usize, max_line_bytes: usize) -> ProviderRunner {
    ProviderRunner::new(RunnerConfig {
        max_output_bytes,
        max_line_bytes,
        max_events: 64,
        event_buffer: 64,
        interrupt_grace: Duration::from_millis(20),
        terminate_grace: Duration::from_millis(20),
    })
    .expect("runner configuration")
}

fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).into(), (*value).into()))
        .collect()
}

#[tokio::test]
async fn captures_provider_events_session_usage_and_liveness() {
    let temp = TempDir::new().expect("temporary directory");
    let process = runner(8 * 1024, 64 * 1024)
        .spawn(fake("basic", temp.path()))
        .await
        .expect("provider spawned");
    assert_eq!(process.identity().pgid, process.identity().pid as i32);
    assert!(matches!(process.liveness(), Liveness::Alive));

    let result = process.wait().await.expect("provider result");

    assert_eq!(result.termination, Termination::Exited);
    assert_eq!(result.exit_code, Some(0));
    assert_eq!(result.session_id.as_deref(), Some("fake-session"));
    assert_eq!(result.usage.tokens_in, Some(11.0));
    assert_eq!(result.usage.tokens_out, Some(7.0));
    assert_eq!(result.usage.cost_usd, Some(0.25));
    assert_eq!(result.usage.turns, Some(1.0));
    assert!(result.stdout.contains("fake provider completed"));
    assert!(
        matches!(process.liveness(), Liveness::Gone),
        "{:?}",
        process.liveness()
    );
}

#[tokio::test]
async fn provider_event_stream_keeps_burst_events() {
    let temp = TempDir::new().expect("temporary directory");
    let process = ProviderRunner::default()
        .spawn(
            fake("burst", temp.path())
                .with_env(env(&[("FAKE_PROVIDER_LINES", "1000")]))
                .with_live_events(),
        )
        .await
        .expect("provider spawned");
    let mut events = process
        .take_provider_events()
        .expect("provider event stream");
    let mut observed = 0;
    while events.recv().await.is_some() {
        observed += 1;
    }
    let result = process.wait().await.expect("provider result");

    assert_eq!(observed, 1002);
    assert_eq!(observed, result.events.len());
    assert_eq!(result.events_dropped, 0);
}

#[tokio::test]
async fn streams_stderr_and_bounds_malformed_and_oversized_output() {
    let temp = TempDir::new().expect("temporary directory");
    let process = runner(512, 512)
        .spawn(fake("oversized", temp.path()).with_env(env(&[
            ("FAKE_PROVIDER_SIZE", "4096"),
            ("FAKE_PROVIDER_DELAY_MS", "50"),
        ])))
        .await
        .expect("provider spawned");
    let mut events = process.subscribe();
    let result = process.wait().await.expect("provider result");

    assert!(result.stdout.len() <= 512);
    assert!(result.stdout_truncated);
    assert_eq!(result.oversized_lines, 1);
    assert!(result.events.len() >= 2);
    let mut saw_truncation = false;
    while let Ok(event) = events.try_recv() {
        if matches!(
            event,
            RunnerEvent::OutputTruncated {
                stream: OutputStream::Stdout,
                ..
            }
        ) {
            saw_truncation = true;
        }
    }
    assert!(saw_truncation);

    let malformed = runner(512, 512)
        .run(fake("malformed", temp.path()))
        .await
        .expect("malformed provider result");
    assert_eq!(malformed.malformed_lines, 1);

    let stderr = runner(512, 512)
        .run(fake("stderr", temp.path()))
        .await
        .expect("stderr provider result");
    assert!(stderr.stderr.contains("fake provider warning"));
    assert!(stderr.stdout.contains("fake provider completed"));
}

fn codex_command(text: &str) -> Value {
    json!({
        "type": "item.completed",
        "item": {
            "id": "item-7",
            "type": "command_execution",
            "command": "make report",
            "aggregated_output": text,
            "exit_code": 3,
            "status": "failed",
        },
    })
}

/// What a default runner makes of a Codex process that prints `lines`: the
/// settled result, and the payloads handed over live.
async fn replay_codex(lines: &[Value]) -> (RunResult, Vec<Value>) {
    let temp = TempDir::new().expect("temporary directory");
    let file = temp.path().join("stdout.jsonl");
    let printed: String = lines.iter().map(|line| format!("{line}\n")).collect();
    fs::write(&file, printed).expect("provider output");
    let replayed = file.to_str().expect("utf-8 path");
    let process = ProviderRunner::default()
        .spawn(
            fake_for(Provider::Codex, "replay", temp.path())
                .with_env(env(&[("FAKE_PROVIDER_REPLAY", replayed)]))
                .with_live_events(),
        )
        .await
        .expect("provider spawned");
    let mut events = process
        .take_provider_events()
        .expect("provider event stream");
    let mut live = Vec::new();
    while let Some(event) = events.recv().await {
        live.push(event.payload);
    }
    (process.wait().await.expect("provider result"), live)
}

const EVENT_LIMIT: usize = 64 * 1024;
const MARKER: &str = "…[truncated: kept ";

#[tokio::test]
async fn a_command_with_a_huge_output_still_completes_with_its_ends_kept() {
    // Every byte of color codes takes 6 in JSON, so 64 KiB of output is a line of about 390 KiB.
    let middle = "\u{1b}".repeat(EVENT_LIMIT);
    let small = codex_command(&"é".repeat(EVENT_LIMIT / 2 - 200));
    let completed = codex_command(&format!("first line\n{middle}\nerror: 2 failed"));
    assert!(small.to_string().len() < EVENT_LIMIT);
    assert!(completed.to_string().len() > 390_000);

    let (result, live) = replay_codex(&[
        small.clone(),
        completed.clone(),
        json!({"type": "turn.completed", "usage": {"input_tokens": 2, "output_tokens": 3}}),
    ])
    .await;

    assert_eq!(result.oversized_lines, 0);
    assert_eq!(live.len(), 3, "the completed command is not lost");
    assert_eq!(live[0], small, "a row under the limit is left alone");
    let item = &live[1]["item"];
    assert!(live[1].to_string().len() <= EVENT_LIMIT);
    assert_eq!(item["id"], "item-7");
    assert_eq!(item["status"], "failed");
    assert_eq!(item["exit_code"], 3);
    let output = item["aggregated_output"].as_str().expect("output");
    assert!(output.starts_with("first line\n"));
    assert!(output.ends_with("\nerror: 2 failed"));
    assert_eq!(output.matches(MARKER).count(), 1);
    assert_eq!(result.usage.tokens_out, Some(3.0));
    assert_eq!(
        result.events[1].payload, live[1],
        "stored as it was sent live"
    );
}

#[tokio::test]
async fn several_equally_large_texts_are_all_trimmed_to_fit() {
    let text = format!("start {} end", "日本\n".repeat(20_000));
    let completed = json!({
        "type": "item.completed",
        "item": {
            "id": "item-8",
            "type": "mcp_tool_call",
            "status": "completed",
            "result": {"content": [{"text": text}, {"text": text}, {"text": text}]},
        },
    });

    let (_, live) = replay_codex(&[completed]).await;

    let size = live[0].to_string().len();
    assert!(
        (EVENT_LIMIT * 9 / 10..=EVENT_LIMIT).contains(&size),
        "{size}"
    );
    assert_eq!(live[0]["item"]["status"], "completed");
    let content = live[0]["item"]["result"]["content"].as_array();
    for part in content.expect("content") {
        let kept = part["text"].as_str().expect("text");
        assert!(kept.starts_with("start ") && kept.ends_with(" end"));
        assert!(kept.contains(MARKER));
    }
}

#[tokio::test]
async fn a_row_of_many_small_texts_fits_and_still_says_how_it_ended() {
    let changes: Vec<Value> = (0..20_000).map(changed_file).collect();
    let completed = json!({
        "type": "item.completed",
        "item": {
            "changes": changes,
            "exit_code": 3,
            "id": "item-9",
            "status": "failed",
            "type": "file_change",
        },
    });

    let (_, live) = replay_codex(&[completed]).await;

    assert!(live[0].to_string().len() <= EVENT_LIMIT);
    assert_eq!(live[0]["type"], "item.completed");
    let item = &live[0]["item"];
    assert_eq!(item["id"], "item-9");
    assert_eq!(item["status"], "failed");
    assert_eq!(item["exit_code"], 3);
    let kept = item["changes"].as_array().expect("the first changes");
    assert!(kept.len() > 500, "{}", kept.len());
    assert_eq!(kept[0], changed_file(0));
    assert_eq!(item["changes_omitted"], 20_000 - kept.len());
}

fn changed_file(file: usize) -> Value {
    json!({"path": format!("src/part-{file}.rs"), "kind": "update"})
}

#[tokio::test]
async fn a_line_past_the_read_limit_is_still_dropped_and_counted() {
    let (result, live) = replay_codex(&[
        codex_command(&"x".repeat(4 * 1024 * 1024)),
        json!({"type": "turn.completed"}),
    ])
    .await;

    assert_eq!(result.oversized_lines, 1);
    assert_eq!(live, [json!({"type": "turn.completed"})]);
}

/// Some providers read meaning from whether a variable exists at all, so a
/// value the broker exports has to be taken away from the child rather than
/// overwritten.
#[tokio::test]
async fn env_remove_takes_an_inherited_variable_away_from_the_child() {
    let temp = TempDir::new().expect("temporary directory");
    // SAFETY: test-only env mutation; only the fake provider reads this.
    unsafe { std::env::set_var("FAKE_PROVIDER_PROBE", "from-the-broker") };

    let inherited = runner(512, 512)
        .run(fake("probe-env", temp.path()))
        .await
        .expect("probe result");
    assert!(
        inherited
            .stderr
            .contains("FAKE_PROVIDER_PROBE=from-the-broker")
    );

    let mut request = fake("probe-env", temp.path());
    request.env_remove.insert("FAKE_PROVIDER_PROBE".into());
    let removed = runner(512, 512).run(request).await.expect("probe result");
    assert!(removed.stderr.contains("FAKE_PROVIDER_PROBE=<absent>"));
}

#[tokio::test]
async fn timeout_escalates_and_returns_a_timed_out_result() {
    let temp = TempDir::new().expect("temporary directory");
    let result = runner(512, 128)
        .run(
            fake("sleep", temp.path())
                .with_env(env(&[("FAKE_PROVIDER_SLEEP_MS", "10_000")]))
                .with_timeout(Some(Duration::from_millis(40))),
        )
        .await
        .expect("timed out provider result");

    assert_eq!(result.termination, Termination::TimedOut);
    assert!(result.elapsed < Duration::from_secs(2));
    assert!(result.signal.is_some() || result.exit_code.is_some());
}

#[cfg(unix)]
#[tokio::test]
async fn cancellation_kills_grandchildren_in_the_detached_group() {
    let temp = TempDir::new().expect("temporary directory");
    let child_pid_file = temp.path().join("child.pid");
    let process = runner(512, 128)
        .spawn(fake("child", temp.path()).with_env(env(&[(
            "FAKE_PROVIDER_CHILD_PID_FILE",
            child_pid_file.to_str().expect("pid path"),
        )])))
        .await
        .expect("provider spawned");

    let child_pid = wait_for_pid(&child_pid_file).await;
    process.cancel().await;
    let result = process.wait().await.expect("cancelled provider result");

    assert_eq!(result.termination, Termination::Cancelled);
    assert!(wait_for_gone(child_pid).await);
    assert!(
        matches!(process.liveness(), Liveness::Gone),
        "{:?}",
        process.liveness()
    );
}

async fn wait_for_pid(path: &Path) -> u32 {
    for _ in 0..100 {
        if let Ok(value) = fs::read_to_string(path)
            && let Ok(pid) = value.trim().parse()
        {
            return pid;
        }
        sleep(Duration::from_millis(10)).await;
    }
    panic!("fake provider did not write a child pid");
}

async fn wait_for_gone(pid: u32) -> bool {
    for _ in 0..100 {
        let alive = unsafe { libc::kill(pid as libc::pid_t, 0) == 0 };
        if !alive {
            return true;
        }
        sleep(Duration::from_millis(10)).await;
    }
    false
}
