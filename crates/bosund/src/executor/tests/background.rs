//! The background tasks a session left running at its exit (#201): counted from every line of
//! its stdout, written on its run row at its end, shown on its attempt's line of the item
//! report, and named in the next attempt's prompt.

use super::*;

/// A background command starts, the main conversation takes a turn, and the session ends with
/// a successful result and no notification: the command is still out.
const LINES: [&str; 3] = [
    r#"{"type":"system","subtype":"task_started","task_id":"a0000000005700001","tool_use_id":"toolu_000000000000000057090001","description":"cargo test -p demo","task_type":"local_bash","is_backgrounded":true}"#,
    r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"The tests run in the background."}]},"parent_tool_use_id":null}"#,
    r#"{"type":"result","subtype":"success","is_error":false,"result":"done","permission_denials":[]}"#,
];

/// Card 1's verdict never passes, so both attempts fail and the item ends Needs you
/// (`attempts_exhausted`). Each session leaves one background task out: attempt 1's run rows
/// count it, the item report's line of attempt 1 says so, and the second attempt's prompt names
/// it. `mutant_loop_background_not_written` leaves the rows unread (`None`), and the report and
/// the prompt lose the count with them; `mutant_runner_background_uncounted` counts zero.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_work_left_at_exit_reaches_the_run_the_report_and_the_next_prompt() {
    let scene = Scene::new().await;
    let prompt = scene.path("prompt");
    scene.write_board(&[card(1, "Background", "test -f never.txt", "Item one.")]);
    let mut script = vec![format!("stdin {}", prompt.display())];
    script.extend(LINES.iter().map(|line| format!("print {line}")));
    script.push("git commit --allow-empty -q -m one".to_owned());
    scene.script(1, &script);
    let (task, watcher) = scene.start(None);
    let state = ended(&scene, 1, Duration::from_secs(120)).await;
    task.abort();
    watcher.abort();
    assert_eq!(state, State::NeedsYou(Reason::AttemptsExhausted));

    let id = ItemId::new("demo#1");
    let reader = scene.store.reader();
    let runs = reader.runs(&id).await.unwrap();
    let first: Vec<Option<u32>> = runs
        .iter()
        .filter(|r| r.attempt == 1)
        .map(|r| r.background_out)
        .collect();
    assert!(
        !first.is_empty() && first.iter().all(|&n| n == Some(1)),
        "{runs:?}"
    );

    let facts = super::outbox::report_facts(reader, &id, "Background".to_owned(), "demo", None)
        .await
        .unwrap();
    let report = bosun_core::publish::render_report(
        &facts,
        bosun_core::publish::ReportOptions::for_repository(false),
    );
    let line = report
        .lines()
        .find(|l| l.starts_with("- Attempt 1:"))
        .unwrap_or_else(|| panic!("no attempt line in {report}"));
    assert!(
        line.contains("; 1 background task still running at exit"),
        "{line}"
    );

    // The second attempt's prompt (the script copies each prompt to the same file).
    let prompt = std::fs::read_to_string(&prompt).unwrap();
    assert!(prompt.contains("This is attempt 2 of 2."), "{prompt}");
    assert!(
        prompt.contains("Your previous attempt's session ended with 1 background task"),
        "{prompt}"
    );
}

/// E22 and #201: the session starts a background task, then the loop stops gracefully and a
/// new one re-attaches it. What it read before the stop (the start) is folded back from the
/// kept tail, so the run's end still counts the task that never ended
/// (`mutant_loop_background_lost_on_reattach` counts it from zero and writes 0).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reattached_session_keeps_the_background_count_it_read_before_the_restart() {
    use super::shim::{LIMIT, Reap, causes, processes};
    use bosun_proc::shim::Record;

    let scene = Scene::with_worktrees(None).await;
    let p = |name: &str| scene.path(name).display().to_string();
    scene.write_board(&[card(1, "Detached", "test -f one.txt", "Item one.")]);
    scene.script(
        1,
        &[
            format!("print {}", LINES[0]),
            format!("write {} started", p("started")),
            format!("wait {}", p("release")),
            format!("print {}", LINES[1]),
            format!("print {}", LINES[2]),
            "commit one.txt one".to_owned(),
        ],
    );
    let (task, watcher) = scene.start(None);
    wait_file(&scene.path("started")).await;
    let mut row = None;
    wait_for("the shim's row with its offsets", LIMIT, async || {
        row = processes(&scene, 1).await.into_iter().next();
        row.as_ref()
            .is_some_and(|r| r.pid != 0 && r.stdout_offset > 0)
    })
    .await;
    let record = Record::read(Path::new(&row.unwrap().record_path)).unwrap();
    let _reap = Reap(record.child);

    // The graceful stop: the configuration's sender goes, the loop leaves its `while`.
    watcher.abort();
    let _ = watcher.await;
    tokio::time::timeout(LIMIT, task)
        .await
        .expect("the loop ends at the stop")
        .unwrap();
    assert_eq!(scene.runs(1).await[0].background_out, None);

    let (task, watcher) = scene.start(None);
    wait_for("the re-attach", LIMIT, async || {
        scene.state(1).await == Some(State::Running)
            && causes(&scene, 1).await.iter().any(|c| c == "reattached")
    })
    .await;
    std::fs::write(scene.path("release"), "").unwrap();
    let state = ended(&scene, 1, LIMIT).await;
    task.abort();
    watcher.abort();
    assert!(matches!(state, State::Done(_)), "{state:?}");
    let runs = scene.runs(1).await;
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].background_out, Some(1), "{runs:?}");
}
