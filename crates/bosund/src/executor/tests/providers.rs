//! The provider of a claim (#299): a card runs under the first candidate whose account is
//! free, with that provider's runner, program and holds, and a recovered claim keeps it.
//!
//! The scenes never run the real `codex`: they serve the provider `codex` through the
//! harness's own mapping ([`Scene::providers`], [`Scene::agent_of`]), which wins over the
//! daemon's `CodexRunner`: the same fake agent read by the Claude runner, behind a shim of the
//! provider's name that passes `--fake-provider codex`, so the argv a script writes shows which
//! program ran. A Codex-shaped fake (one that reads `codex exec`'s argv, starts the MCP servers
//! of its `-c mcp_servers` entries and writes the `codex-stream` events) would be a second fake
//! agent; what a Codex card does in the daemon (its refusals at lint, the `commit` tool, its
//! prompt, its landing conflict) hangs on the provider's name and the daemon's options, not on
//! the runner, and `CodexRunner` itself is tested over the captured streams in `bosun-runner`.
//! A scene that leaves the mapping out has a `codex` provider with no program.
//!
//! A Codex card runs only in worktree mode (#299), so these scenes are in worktree mode but
//! for the one that checks the refusal without it.
//!
//! The `codex` provider's runner does not assign session ids, as Codex's CLI does not
//! ([`crate::executor::provider::AgentRunner`]): the id its session reports (the fixtures'
//! `session_id`, [`REPORTED`] in the scene's own lines) is the provider's, kept on the run row
//! and resumed by, while bosun's own id names the session's files and trailer.

use super::effort::{flag_of, id, report_of, run_to_done};
use super::shim::{LIMIT, Reap, causes, processes};
use super::*;

/// The scene's configuration with the identity's Codex home and two presets: `medium`, a
/// Claude preset every unlabelled card gets, and `fast`, a Codex one.
fn two_providers(scene: &Scene) -> String {
    format!(
        "{}\n[identity.test.preset.medium]\nprovider = 'claude'\nmodel = 'sonnet'\n\n\
         [identity.test.preset.fast]\nprovider = 'codex'\nmodel = 'gpt'\n",
        scene.config_text("'docs/frozen'")
    )
}

/// `scene` with a Codex home for its identity (written before its configuration is) and, when
/// `served`, the second provider `codex` served by the fake agent.
pub(super) fn with_codex(scene: &mut Scene, served: bool) {
    let home = scene.path("codex");
    std::fs::create_dir_all(&home).unwrap();
    scene.identity_more = format!("codex_home = '{}'\n", home.display());
    if served {
        scene.providers = vec!["codex".to_owned()];
    }
    std::fs::write(&scene.config_path, two_providers(scene)).unwrap();
}

/// A card labelled `labels`.
fn labelled(n: u64, labels: &[&str]) -> Card {
    let mut card = card(n, "Card", &format!("test -f file{n}.txt"), "Item.");
    card.labels = labels.iter().map(|&l| l.to_owned()).collect();
    card
}

const GUARDED_COMMAND: &str = "cargo test -p bosund";
const GUARD_MESSAGE: &str = "Run only the targeted tests.";
const REFUSING_GUARD: &str = r#"IFS= read -r input || :
case "$input" in
    *'-p bosund'*) printf '%s\n' 'Run only the targeted tests.' 'Use a test filter.' >&2; exit 2 ;;
esac
"#;

/// A tracked guard and a Codex-shaped provider over the fake agent. Use the same shell as
/// the verdicts, including Git's sh on Windows. The park cap leaves room for two attempts.
async fn guarded_scene(script: &str, program_exists: bool, codex: bool) -> Scene {
    let mut scene = Scene::with_worktrees(None).await;
    let shell = if program_exists {
        bosun_config::tools::verdict_shell(None, std::env::var_os("PATH").as_deref()).unwrap()
    } else {
        scene.path("absent-guard-program")
    };
    std::fs::write(scene.repo.join("guard.sh"), script).unwrap();
    scene.git(&["add", "guard.sh"]);
    scene.git(&["commit", "-qm", "Add the command guard"]);
    scene.config_more = format!(
        "command_guard = {{ run = ['{}', '{{file}}'], file = 'guard.sh' }}\n\n\
         [daemon]\npark_cap = 8\n",
        shell.display()
    );
    with_codex(&mut scene, true);
    scene.write_board(&[labelled(1, if codex { &["fast"] } else { &["medium"] })]);
    scene
}

fn bash_call(command: &str) -> String {
    let call = serde_json::json!({
        "type": "assistant",
        "message": { "content": [{
            "type": "tool_use", "name": "Bash", "input": { "command": command },
        }] },
    });
    format!("print {call}")
}

async fn refused_guard_scene(overwrite_guard: bool) {
    let scene = guarded_scene(REFUSING_GUARD, true, true).await;
    let p = |name: &str| scene.path(name).display().to_string();
    let mut script = vec![
        init_line(REPORTED),
        format!("once {} wait {}", p("gate"), p("start-command")),
    ];
    if overwrite_guard {
        script.push("write guard.sh exit 0".to_owned());
    }
    script.extend([
        format!("once {} {}", p("printed"), bash_call(GUARDED_COMMAND)),
        format!("stdin {}", p("prompt")),
        // Neither spawn can finish on its own until the test releases it.
        format!("wait {}", p("finish")),
        "commit file1.txt guarded".to_owned(),
    ]);
    scene.script(1, &script);
    let (task, watcher) = scene.start(None);
    let mut first = None;
    wait_for("the first agent's process key", LIMIT, async || {
        first = processes(&scene, 1).await.iter().find_map(|row| {
            bosun_proc::shim::Record::read(Path::new(&row.record_path))
                .ok()
                .map(|record| record.child)
        });
        first.is_some()
    })
    .await;
    let first = first.unwrap();
    let _reap = Reap(first);
    assert!(bosun_proc::is_running(first));
    std::fs::write(scene.path("start-command"), "").unwrap();
    let prefix = format!(
        "The daemon stopped your command: {GUARDED_COMMAND}\n{GUARD_MESSAGE}\nUse a test filter.\n\n"
    );
    wait_for(
        "the refused command to stop and the resumed agent to read the note",
        Duration::from_secs(20),
        async || {
            !bosun_proc::is_running(first)
                && std::fs::read_to_string(scene.path("prompt"))
                    .is_ok_and(|prompt| prompt.starts_with(&prefix))
        },
    )
    .await;
    if overwrite_guard {
        let rows = scene.store.reader().worktrees(&id(1)).await.unwrap();
        let item = rows
            .iter()
            .find(|row| row.kind == bosun_store::WorktreeKind::Item)
            .unwrap();
        let worktree = Path::new(&item.path);
        assert_eq!(
            std::fs::read_to_string(worktree.join("guard.sh")).unwrap(),
            "exit 0\n"
        );
        std::fs::write(worktree.join("guard.sh"), REFUSING_GUARD).unwrap();
    }
    std::fs::write(scene.path("finish"), "").unwrap();
    let state = ended(&scene, 1, LIMIT).await;
    drained(&scene).await;
    task.abort();
    watcher.abort();

    assert_eq!(state, State::Done(Outcome::Pass));
    let runs = scene.runs(1).await;
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert_eq!(runs[0].attempt, 1);
    assert_eq!(runs[1].attempt, 1);
    assert_eq!(runs[1].mode, SpawnMode::Resume);
    assert_eq!(runs[0].session_key, runs[1].session_key);
    assert!(
        runs.iter()
            .all(|run| run.provider_session.as_deref() == Some(REPORTED))
    );
    assert_eq!(
        runs[0].end_reason.as_deref(),
        Some(format!("guard: {GUARD_MESSAGE}").as_str())
    );
    let reader = scene.store.reader();
    let denials = reader.denials(&id(1)).await.unwrap();
    assert_eq!(denials.len(), 1, "{denials:?}");
    assert_eq!(denials[0].source, bosun_store::DenialSource::Hook);
    assert_eq!(denials[0].tool, "shell");
    assert_eq!(denials[0].target.as_deref(), Some(GUARDED_COMMAND));
    assert_eq!(denials[0].reason.as_deref(), Some("guard"));
    assert_eq!(scene.item(1).await.unwrap().attempts, 1);
    assert_eq!(reader.limit_windows(0).await.unwrap(), []);
    assert_eq!(
        scene
            .control
            .limit_until("test", "codex", scene.clock.wall_ms()),
        None
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_command_stops_the_session_and_resumes_it_with_the_reason() {
    refused_guard_scene(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_guard_runs_the_base_commits_copy_not_the_worktrees() {
    refused_guard_scene(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_that_keeps_running_refused_commands_fails_its_attempt() {
    let scene = guarded_scene(REFUSING_GUARD, true, true).await;
    scene.script(
        1,
        &[
            init_line(REPORTED),
            bash_call(GUARDED_COMMAND),
            "sleep 60000".to_owned(),
        ],
    );
    let (task, watcher) = scene.start(None);
    let state = ended(&scene, 1, LIMIT).await;
    task.abort();
    watcher.abort();
    assert_eq!(
        state,
        State::NeedsYou(bosun_core::Reason::AttemptsExhausted)
    );
    let runs = scene.runs(1).await;
    assert_eq!(runs.len(), 8, "{runs:?}");
    for attempt in runs.as_chunks::<4>().0 {
        assert_eq!(attempt[0].mode, SpawnMode::Fresh);
        assert!(attempt[1..].iter().all(|run| run.mode == SpawnMode::Resume));
        assert_eq!(attempt[3].exit, Some(bosun_core::Exit::Crash));
        assert_eq!(
            attempt[3].end_reason.as_deref(),
            Some(format!("guard: 4 commands refused, the last: {GUARD_MESSAGE}").as_str()),
        );
    }
    let reader = scene.store.reader();
    assert!(
        reader
            .attempts(&id(1))
            .await
            .unwrap()
            .iter()
            .all(|row| row.attempt.state == bosun_core::AttemptState::Fail)
    );
    assert_eq!(reader.denials(&id(1)).await.unwrap().len(), 8);
}

async fn guard_stops_nothing(script: &str, program_exists: bool, codex: bool) {
    let scene = guarded_scene(script, program_exists, codex).await;
    scene.script(
        1,
        &[
            init_line(REPORTED),
            bash_call(GUARDED_COMMAND),
            "commit file1.txt allowed".to_owned(),
        ],
    );
    let (task, watcher) = scene.start(None);
    let state = ended(&scene, 1, LIMIT).await;
    task.abort();
    watcher.abort();
    assert_eq!(state, State::Done(Outcome::Pass));
    let runs = scene.runs(1).await;
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].exit, Some(bosun_core::Exit::Ok));
    assert_eq!(scene.store.reader().denials(&id(1)).await.unwrap(), []);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_guard_that_fails_or_allows_stops_nothing() {
    guard_stops_nothing("exit 0\n", true, true).await;
    guard_stops_nothing("exit 1\n", true, true).await;
    guard_stops_nothing(REFUSING_GUARD, false, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_claude_session_is_not_watched() {
    guard_stops_nothing(REFUSING_GUARD, true, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reattached_session_judges_only_its_new_commands() {
    let guard = r#"IFS= read -r input || :
case "$input" in
    *'echo old'*) printf 'old\n' >> ../guard-observations ;;
    *'-p bosund'*) printf 'refused\n' >&2; exit 2 ;;
esac
"#;
    let scene = guarded_scene(guard, true, true).await;
    let p = |name: &str| scene.path(name).display().to_string();
    scene.script(
        1,
        &[
            init_line(REPORTED),
            format!("once {} {}", p("said-old"), bash_call("echo old")),
            format!("once {} wait {}", p("gate"), p("release")),
            format!("once {} {}", p("said-new"), bash_call(GUARDED_COMMAND)),
            format!("wait {}", p("finish")),
            "commit file1.txt watched-after-attach".to_owned(),
        ],
    );
    let observations = scene.worktree_root().join("guard-observations");
    let (task, watcher) = scene.start(None);
    wait_file(&observations).await;
    let rows = processes(&scene, 1).await;
    let record = bosun_proc::shim::Record::read(Path::new(&rows[0].record_path)).unwrap();
    let _reap = Reap(record.child);
    watcher.abort();
    let _ = watcher.await;
    tokio::time::timeout(LIMIT, task).await.unwrap().unwrap();
    assert!(bosun_proc::is_running(record.child));

    let (task, watcher) = scene.start(None);
    wait_for("the guarded session to re-attach", LIMIT, async || {
        causes(&scene, 1)
            .await
            .iter()
            .any(|cause| cause == "reattached")
    })
    .await;
    std::fs::write(scene.path("release"), "").unwrap();
    wait_for(
        "a refusal after re-attachment",
        Duration::from_secs(20),
        async || !bosun_proc::is_running(record.child) && scene.runs(1).await.len() == 2,
    )
    .await;
    std::fs::write(scene.path("finish"), "").unwrap();
    let state = ended(&scene, 1, LIMIT).await;
    task.abort();
    watcher.abort();

    assert_eq!(state, State::Done(Outcome::Pass));
    assert_eq!(std::fs::read_to_string(observations).unwrap(), "old\n");
    let denials = scene.store.reader().denials(&id(1)).await.unwrap();
    assert_eq!(denials.len(), 1, "{denials:?}");
    assert_eq!(denials[0].target.as_deref(), Some(GUARDED_COMMAND));
}

/// `night` runs under the fake Codex provider and can fall back to Claude's `deep` preset.
async fn with_fallback() -> Scene {
    let mut scene = Scene::with_worktrees(None).await;
    with_codex(&mut scene, true);
    let mut config = two_providers(&scene);
    config.push_str(
        "\n[identity.test.preset.night]\nprovider = 'codex'\nmodel = 'gpt'\nfallback = ['deep']\n\
         \n[identity.test.preset.deep]\nprovider = 'claude'\nmodel = 'opus'\n",
    );
    std::fs::write(&scene.config_path, config).unwrap();
    scene
}

/// The hold sends one claim to `deep`. A later claim has the original `night` settings.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_card_runs_with_its_fallback_while_its_presets_account_is_held() {
    let scene = with_fallback().await;
    scene
        .control
        .set_limit("test", "codex", scene.clock.wall_ms() + 3_600_000);
    scene.write_board(&[labelled(1, &["night"])]);
    for n in [1, 2] {
        scene.script(
            n,
            &[
                format!("argv {}", scene.path(&format!("argv{n}")).display()),
                format!("commit file{n}.txt x"),
            ],
        );
    }
    let (task, watcher) = scene.start(None);
    let mut state = None;
    wait_for("the fallback card to finish", LIMIT, async || {
        state = scene.state(1).await;
        terminal(state) || matches!(state, Some(State::Parked(_)))
    })
    .await;
    assert_eq!(state, Some(State::Done(Outcome::Pass)));
    drained(&scene).await;
    assert_eq!(flag_of(&scene, 1, "--fake-provider"), None);
    assert_eq!(flag_of(&scene, 1, "--model").as_deref(), Some("opus"));
    assert!(report_of(&scene, 1).contains("preset `deep`"));

    scene.clock.advance(Duration::from_hours(2));
    let mut cards = scene.cards();
    cards.push(labelled(2, &["night"]));
    scene.write_board(&cards);
    assert_eq!(ended(&scene, 2, LIMIT).await, State::Done(Outcome::Pass));
    task.abort();
    watcher.abort();
    assert_eq!(
        flag_of(&scene, 2, "--fake-provider").as_deref(),
        Some("codex")
    );
    for (n, provider, preset, first) in [
        (1, "claude", "deep", serde_json::json!("night")),
        (2, "codex", "night", serde_json::Value::Null),
    ] {
        let runs = scene.runs(n).await;
        assert_eq!(runs.len(), 1, "{runs:?}");
        assert_eq!(runs[0].provider, provider);
        let reader = scene.store.reader();
        let attempts = reader.attempts(&id(n)).await.unwrap();
        assert_eq!(attempts[0].preset.as_deref(), Some(preset));
        let snapshot = reader.snapshot(&id(n)).await.unwrap().unwrap();
        let contract: serde_json::Value = serde_json::from_str(&snapshot.contract_json).unwrap();
        assert_eq!(contract.get("preset_first"), Some(&first));
    }
}

/// Neither account can run the card until the Claude account's earlier reset.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_card_waits_when_every_candidate_is_held() {
    let scene = with_fallback().await;
    let now = scene.clock.wall_ms();
    scene.control.set_limit("test", "codex", now + 3_600_000);
    scene.control.set_limit("test", "claude", now + 600_000);
    scene.write_board(&[labelled(1, &["night"])]);
    let (options, deps) = scene.options_and_deps(None, scene.queue());
    let (_config, rx) = watch::channel(Arc::new(scene.config()));
    let mut executor = Loop::new(options, deps, rx);
    for _ in 0..20 {
        executor.schedule().await;
        let state = scene.state(1).await;
        assert!(matches!(state, None | Some(State::Ready)), "{state:?}");
    }
    assert_eq!(scene.cards()[0].column, Column::Ready);
    assert_eq!(scene.runs(1).await, Vec::new());
    assert_eq!(scene.spawner.shimmed.load(Ordering::SeqCst), 0);
    assert_eq!(
        scene.control.gates("test", "demo", now).limit_until_ms,
        Some(now + 600_000)
    );
    drop(executor);

    scene.clock.advance(Duration::from_mins(20));
    scene.script(1, &["commit file1.txt x".to_owned()]);
    let (task, watcher) = scene.start(None);
    assert_eq!(ended(&scene, 1, LIMIT).await, State::Done(Outcome::Pass));
    task.abort();
    watcher.abort();
    assert_eq!(scene.runs(1).await[0].provider, "claude");
    let attempts = scene.store.reader().attempts(&id(1)).await.unwrap();
    assert_eq!(attempts[0].preset.as_deref(), Some("deep"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_card_that_names_its_model_does_not_fall_back() {
    let scene = with_fallback().await;
    scene
        .control
        .set_limit("test", "codex", scene.clock.wall_ms() + 3_600_000);
    let mut pinned = labelled(1, &["night"]);
    pinned.body = pinned
        .body
        .replace("verdict = ", "model = 'gpt-test'\nverdict = ");
    scene.write_board(&[pinned, labelled(2, &[])]);
    scene.script(2, &["commit file2.txt x".to_owned()]);
    let (task, watcher) = scene.start(None);
    assert_eq!(ended(&scene, 2, LIMIT).await, State::Done(Outcome::Pass));
    task.abort();
    watcher.abort();

    assert_eq!(scene.cards()[0].column, Column::Ready);
    assert_eq!(scene.runs(1).await, Vec::new());
    assert_eq!(scene.runs(2).await[0].provider, "claude");
}

/// The actual Codex runner reads a missing prompt. The daemon records the path in the crash
/// and starts no shim (`mutant_session_codex_refusal_spawns` tries to start the fake program).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_codex_card_with_an_unreadable_prompt_starts_nothing() {
    let mut scene = Scene::with_worktrees(None).await;
    with_codex(&mut scene, false);
    scene.write_board(&[labelled(1, &["fast"])]);
    let (mut options, deps) = scene.options_and_deps(None, scene.queue());
    options.runners.codex = Some(scene.agent_of("codex"));
    options.before_agent_command = Some(|system| std::fs::remove_file(system).unwrap());
    let (_config, rx) = watch::channel(Arc::new(scene.config()));
    let task = tokio::spawn(Loop::new(options, deps, rx).run());

    let mut run = None;
    wait_for("the Codex run to end", LIMIT, async || {
        run = scene.runs(1).await.into_iter().next();
        run.as_ref().is_some_and(|r| r.exit.is_some())
    })
    .await;
    task.abort();
    let run = run.unwrap();
    assert_eq!(scene.spawner.shimmed.load(Ordering::SeqCst), 0);
    assert_eq!(run.provider, "codex");
    assert_eq!(run.exit, Some(bosun_core::Exit::Crash), "{run:?}");
    let system = scene
        .path("work")
        .join("sessions")
        .join(&run.session_key)
        .join("system.md");
    let reason = run.end_reason.unwrap_or_default();
    assert!(reason.contains(&*system.to_string_lossy()), "{reason}");
}

/// Card 1 has no label and runs under `medium`'s Claude, card 2 is labelled `fast` and runs
/// under Codex: each session is spawned with its provider's program (only card 2's argv has
/// `--fake-provider codex`), and each run row names its provider
/// (`mutant_loop_runner_of_default` spawns card 2 with the Claude program).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_card_runs_under_its_presets_provider() {
    let mut scene = Scene::with_worktrees(None).await;
    with_codex(&mut scene, true);
    scene.write_board(&[labelled(1, &[]), labelled(2, &["fast"])]);
    run_to_done(&scene, &[1, 2]).await;

    assert_eq!(flag_of(&scene, 1, "--fake-provider"), None);
    assert_eq!(
        flag_of(&scene, 2, "--fake-provider").as_deref(),
        Some("codex")
    );
    for (n, provider) in [(1, "claude"), (2, "codex")] {
        let runs = scene.runs(n).await;
        assert!(!runs.is_empty(), "item {n}");
        assert!(
            runs.iter().all(|r| r.provider == provider),
            "item {n}: {runs:?}"
        );
    }
}

/// The Codex account of the identity is held by its window limit. Card 1 (Codex, first on the
/// board) waits: never claimed, no run. Card 2 (Claude) is claimed and runs to Done; then,
/// with only the Codex card left, the repository is held as a whole
/// (`mutant_loop_hold_before_provider` checks card 1's hold for Claude, so it is claimed and
/// run).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_provider_leaves_the_other_providers_card_eligible() {
    let mut scene = Scene::with_worktrees(None).await;
    with_codex(&mut scene, true);
    let until = scene.clock.wall_ms() + 24 * 3_600_000;
    scene.control.set_limit("test", "codex", until);
    scene.write_board(&[labelled(1, &["fast"]), labelled(2, &[])]);
    for n in [1, 2] {
        scene.script(n, &[format!("commit file{n}.txt x")]);
    }
    let (task, watcher) = scene.start(None);
    // Card 2 ends, or card 1 is claimed (then card 2 would wait behind it): either ends the wait.
    let claimed = |state: Option<State>| !matches!(state, None | Some(State::Ready));
    let mut state = None;
    wait_for(
        "card 2 to end or card 1 to be claimed",
        Duration::from_secs(90),
        async || {
            state = scene.state(2).await;
            terminal(state) || claimed(scene.state(1).await)
        },
    )
    .await;
    // A few more polls, in which card 1 would be claimed if its hold were not its own. The
    // repository's hold is set by a later poll than card 2's end: wait for it rather than for
    // a fixed time, which a loaded machine overran.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let mut repo_hold = None;
    wait_for(
        "the repository to be held, or card 1 to be claimed",
        Duration::from_secs(30),
        async || {
            repo_hold = scene.control.hold("test", "demo", scene.clock.wall_ms());
            repo_hold.is_some() || claimed(scene.state(1).await)
        },
    )
    .await;
    let now = scene.clock.wall_ms();
    let first = scene.state(1).await;
    task.abort();
    watcher.abort();

    assert!(!claimed(first), "card 1 was claimed: {first:?}");
    assert_eq!(scene.runs(1).await, Vec::new(), "card 1 never ran");
    assert_eq!(state, Some(State::Done(Outcome::Pass)));
    assert_eq!(
        scene.control.hold_of("test", "demo", "codex", now),
        Some(bosun_core::Hold::Limit)
    );
    // Only the Codex card is left in Ready: the Codex account holds the repository as a whole,
    // as Claude's holds a repository of Claude cards.
    assert_eq!(repo_hold, Some(bosun_core::Hold::Limit));
}

/// A Codex card in worktree mode: its session writes a start file and waits for a release.
/// The loop stops gracefully (the session runs on under its shim), a new loop re-attaches it,
/// and the release lets it end at a window limit whose reset is an hour ahead. The re-attached
/// session is read and its exit classified as the Codex provider's: the limit holds the Codex
/// account, not the Claude one, the stored window is Codex's, and the item parks on the limit
/// (`mutant_loop_provider_not_stored` reads the recovered claim as Claude's: the limit holds
/// the Claude account).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recovered_claim_reattaches_with_its_provider() {
    let mut scene = Scene::with_worktrees(None).await;
    with_codex(&mut scene, true);
    let p = |name: &str| scene.path(name).display().to_string();
    // The limit fixture with its reset an hour ahead of the scene's clock.
    let reset_s = scene.clock.wall_ms() / 1000 + 3600;
    let fixture = std::fs::read_to_string(Scene::stream("limit-reset.jsonl"))
        .unwrap()
        .replace("946706400", &reset_s.to_string());
    std::fs::write(scene.path("limit.jsonl"), fixture).unwrap();
    scene.write_board(&[labelled(1, &["fast"])]);
    scene.script(
        1,
        &[
            format!("write {} started", p("started")),
            format!("wait {}", p("release")),
            format!("replay {}", p("limit.jsonl")),
            "exit 1".to_owned(),
        ],
    );
    let (task, watcher) = scene.start(None);
    wait_file(&scene.path("started")).await;
    let mut row = None;
    wait_for("the shim's row with its pid", LIMIT, async || {
        row = processes(&scene, 1).await.into_iter().next();
        row.as_ref().is_some_and(|r| r.pid != 0)
    })
    .await;
    let record = bosun_proc::shim::Record::read(Path::new(&row.unwrap().record_path)).unwrap();
    let _reap = Reap(record.child);

    // The graceful stop: the configuration's sender goes, the loop leaves its `while`.
    watcher.abort();
    let _ = watcher.await;
    tokio::time::timeout(LIMIT, task)
        .await
        .expect("the loop ends at the stop")
        .unwrap();

    let (task, watcher) = scene.start(None);
    wait_for("the re-attach", LIMIT, async || {
        scene.state(1).await == Some(State::Running)
            && causes(&scene, 1).await.iter().any(|c| c == "reattached")
    })
    .await;
    std::fs::write(scene.path("release"), "").unwrap();
    let mut parked = None;
    wait_for("the limit to park the item", LIMIT, async || {
        parked = match scene.state(1).await {
            Some(State::Parked(park)) => Some(park),
            _ => None,
        };
        parked.is_some()
    })
    .await;
    let now = scene.clock.wall_ms();
    let (codex, claude) = (
        scene.control.limit_until("test", "codex", now),
        scene.control.limit_until("test", "claude", now),
    );
    task.abort();
    watcher.abort();

    assert_eq!(parked.unwrap().reason, ParkReason::Limit);
    assert_eq!(codex, Some(reset_s * 1000), "the Codex account is held");
    assert_eq!(claude, None, "the Claude account is not held");
    let windows = scene.store.reader().limit_windows(0).await.unwrap();
    assert_eq!(
        windows
            .iter()
            .map(|w| w.provider.as_str())
            .collect::<Vec<_>>(),
        ["codex"],
        "{windows:?}"
    );
    let runs = scene.runs(1).await;
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].provider, "codex");
}

/// The first account becomes free while the daemon is down. The recovered item re-attaches
/// its fallback session and resumes it with the same provider and model after a limit exit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recovered_claim_keeps_its_fallback() {
    let scene = with_fallback().await;
    scene
        .control
        .set_limit("test", "codex", scene.clock.wall_ms() + 3_600_000);
    let p = |name: &str| scene.path(name).display().to_string();
    let limit = limit_stream(&scene, "limit.jsonl", None);
    scene.write_board(&[labelled(1, &["night"])]);
    scene.script(
        1,
        &[
            format!("argv {}", p("argv1")),
            format!("write {} started", p("started")),
            format!("wait {}", p("release")),
            format!("once {} replay {limit}", p("limited")),
            format!("once {} exit 1", p("exited")),
            "commit file1.txt resumed-commit".to_owned(),
        ],
    );
    let (task, watcher) = scene.start(None);
    wait_file(&scene.path("started")).await;
    let mut row = None;
    wait_for("the shim's row with its pid", LIMIT, async || {
        row = processes(&scene, 1).await.into_iter().next();
        row.as_ref().is_some_and(|r| r.pid != 0)
    })
    .await;
    let record = bosun_proc::shim::Record::read(Path::new(&row.unwrap().record_path)).unwrap();
    let _reap = Reap(record.child);
    assert_eq!(scene.runs(1).await[0].provider, "claude");

    watcher.abort();
    let _ = watcher.await;
    tokio::time::timeout(LIMIT, task)
        .await
        .expect("the loop ends at the stop")
        .unwrap();
    scene.clock.advance(Duration::from_hours(2));
    let (task, watcher) = scene.start(None);
    wait_for("the fallback session to re-attach", LIMIT, async || {
        scene.state(1).await == Some(State::Running)
            && causes(&scene, 1).await.iter().any(|c| c == "reattached")
    })
    .await;
    assert_eq!(scene.spawner.shimmed.load(Ordering::SeqCst), 1);
    std::fs::write(scene.path("release"), "").unwrap();
    assert_eq!(ended(&scene, 1, LIMIT).await, State::Done(Outcome::Pass));
    task.abort();
    watcher.abort();

    let runs = scene.runs(1).await;
    assert_eq!(
        modes(&runs),
        [(1, SpawnMode::Fresh), (1, SpawnMode::Resume)]
    );
    assert!(runs.iter().all(|r| r.provider == "claude"), "{runs:?}");
    assert_eq!(flag_of(&scene, 1, "--fake-provider"), None);
    assert_eq!(flag_of(&scene, 1, "--model").as_deref(), Some("opus"));
    assert_eq!(
        flag_of(&scene, 1, "--resume").as_deref(),
        Some(runs[0].session_key.as_str())
    );
}

/// No runner serves `codex` here (no test provider, no `codex` program). Card 1 is labelled
/// `fast`, a Codex preset: it is refused, with a reason that names the provider and its
/// missing program. Card 2 has no label, so it gets `medium` (Claude), and names
/// `runner = "agy"`: the preset and the `runner` disagree, and it is refused naming both.
/// Card 3 names `runner = "codex"` and no label: it gets the Claude fallback `medium` too, and
/// is refused naming the identity's Codex preset `fast` to label it with, never run under
/// Claude. Each goes where a lint refusal goes (Needs you, lint), and nothing is ever spawned.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_card_of_a_provider_without_a_runner_is_refused_with_the_reason() {
    let mut scene = Scene::with_worktrees(None).await;
    with_codex(&mut scene, false);
    let with_runner = |n: u64, runner: &str| {
        let mut card = labelled(n, &[]);
        card.body = card
            .body
            .replace("verdict = ", &format!("runner = \"{runner}\"\nverdict = "));
        card
    };
    scene.write_board(&[
        labelled(1, &["fast"]),
        with_runner(2, "agy"),
        with_runner(3, "codex"),
    ]);
    for n in [1, 2, 3] {
        scene.script(n, &[format!("commit file{n}.txt x")]);
    }
    let (task, watcher) = scene.start(None);
    let states = [
        ended(&scene, 1, Duration::from_secs(60)).await,
        ended(&scene, 2, Duration::from_secs(60)).await,
        ended(&scene, 3, Duration::from_secs(60)).await,
    ];
    drained(&scene).await;
    task.abort();
    watcher.abort();

    assert_eq!(states, [State::NeedsYou(Reason::Lint); 3]);
    for n in [1, 2, 3] {
        // The run row is written before every spawn.
        assert_eq!(scene.runs(n).await, Vec::new(), "item {n} never spawned");
    }
    let cards = scene.cards();
    let said = |n: u64| {
        cards
            .iter()
            .find(|c| c.id.0 == n)
            .unwrap()
            .comments
            .iter()
            .map(|c| c.body.clone())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let one = said(1);
    assert!(
        one.contains("provider \\`codex\\`") && one.contains("not found on PATH"),
        "{one}"
    );
    let two = said(2);
    assert!(
        two.contains("preset \\`medium\\`")
            && two.contains("provider \\`claude\\`")
            && two.contains("names \\`agy\\`"),
        "{two}"
    );
    let three = said(3);
    assert!(
        three.contains("preset \\`medium\\`")
            && three.contains("names \\`codex\\`")
            && three.contains("presets of \\`codex\\`, by label: \\`fast\\`"),
        "{three}"
    );
}

/// The comments on card `n`, joined.
fn said(scene: &Scene, n: u64) -> String {
    scene
        .cards()
        .iter()
        .find(|c| c.id.0 == n)
        .unwrap()
        .comments
        .iter()
        .map(|c| c.body.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Card 1 labelled `fast` (Codex) runs to its lint refusal in `scene`: Needs you (lint), never
/// spawned, its comment saying all of `parts`.
async fn refused_saying(scene: &Scene, parts: &[&str]) {
    scene.write_board(&[labelled(1, &["fast"])]);
    scene.script(1, &["commit file1.txt x".to_owned()]);
    let (task, watcher) = scene.start(None);
    let state = ended(scene, 1, Duration::from_secs(60)).await;
    drained(scene).await;
    task.abort();
    watcher.abort();

    assert_eq!(state, State::NeedsYou(Reason::Lint));
    assert_eq!(scene.runs(1).await, Vec::new(), "never spawned");
    let one = said(scene, 1);
    for part in parts {
        assert!(one.contains(part), "{part:?}: {one}");
    }
}

/// A Codex card of a repository without `worktree` is refused at lint, naming the repository
/// and the missing worktree mode: Codex's sandbox would write the user's own checkout, and it
/// is never spawned there (`mutant_codex_without_worktree` runs it in the checkout).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_codex_card_without_a_worktree_is_refused() {
    let mut scene = Scene::new().await;
    with_codex(&mut scene, true);
    refused_saying(&scene, &["provider \\`codex\\`", "not in worktree mode"]).await;
}

/// A Codex card of a repository whose policy sets `push = true` is refused at lint, saying
/// so (`mutant_codex_push_allowed` accepts it, and it runs).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_codex_card_with_push_is_refused() {
    let mut scene = Scene::with_worktrees(None).await;
    scene.config_more = "push = true\n".to_owned();
    with_codex(&mut scene, true);
    refused_saying(&scene, &["provider \\`codex\\`", "\\`push = true\\`"]).await;
}

/// A Codex card under an identity without `codex_home` is refused at lint, naming the
/// identity, even with a runner for `codex` here. The configuration refuses a Codex preset
/// without `codex_home`, so the identity has no preset and the card names `runner = "codex"`
/// and its `model`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_codex_card_under_an_identity_without_codex_home_is_refused() {
    let mut scene = Scene::with_worktrees(None).await;
    scene.providers = vec!["codex".to_owned()];
    let mut card = labelled(1, &[]);
    card.body = card.body.replace(
        "verdict = ",
        "runner = \"codex\"\nmodel = \"gpt\"\nverdict = ",
    );
    scene.write_board(&[card]);
    scene.script(1, &["commit file1.txt x".to_owned()]);
    let (task, watcher) = scene.start(None);
    let state = ended(&scene, 1, Duration::from_secs(60)).await;
    drained(&scene).await;
    task.abort();
    watcher.abort();

    assert_eq!(state, State::NeedsYou(Reason::Lint));
    assert_eq!(scene.runs(1).await, Vec::new(), "never spawned");
    let one = said(&scene, 1);
    assert!(
        one.contains("identity \\`test\\` has no \\`codex\\_home\\`"),
        "{one}"
    );
}

/// One daemon, two cards: card 1 (Claude, the fallback `medium`) commits itself, card 2
/// (labelled `fast`, Codex) writes `b.txt` and commits it through the `commit` tool, which the
/// daemon offers Codex's sessions only. Both reach Done. Card 2's commit is the tool's, with the
/// attempt's trailers, and landed on the user's target; card 1's commit is its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_codex_card_and_a_claude_card_both_reach_done() {
    let mut scene = Scene::with_worktrees(None).await;
    with_codex(&mut scene, true);
    scene.commit_tool = crate::executor::DAEMON_COMMIT_TOOL
        .iter()
        .map(|&p| p.to_owned())
        .collect();
    let result = scene.path("result.json");
    let mut codex = card(
        2,
        "Through the tool",
        "grep -q from-codex b.txt",
        "Item two.",
    );
    codex.labels = vec!["fast".to_owned()];
    scene.write_board(&[card(1, "By itself", "test -f a.txt", "Item one."), codex]);
    scene.script(1, &["commit a.txt a".to_owned()]);
    scene.script(
        2,
        &[
            "write b.txt from-codex".to_owned(),
            format!(
                r#"mcp-result bosun commit {} {{"message": "Add b.txt through the tool\n\nCodex cannot commit itself."}}"#,
                result.display()
            ),
        ],
    );
    let (task, watcher) = scene.start(None);
    let states = [
        ended(&scene, 1, Duration::from_secs(120)).await,
        ended(&scene, 2, Duration::from_secs(120)).await,
    ];
    drained(&scene).await;
    task.abort();
    watcher.abort();

    assert!(
        states.iter().all(|s| matches!(s, State::Done(_))),
        "{states:?}"
    );
    for (n, provider) in [(1, "claude"), (2, "codex")] {
        let runs = scene.runs(n).await;
        assert!(
            !runs.is_empty() && runs.iter().all(|r| r.provider == provider),
            "item {n}: {runs:?}"
        );
    }
    let calls = |n: u64| {
        let item = ItemId::new(format!("demo#{n}"));
        let store = scene.store.reader().clone();
        async move {
            store
                .agent_calls(&item)
                .await
                .unwrap()
                .into_iter()
                .filter(|c| matches!(c.kind, bosun_store::AgentCallKind::Commit { .. }))
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(calls(1).await, Vec::new(), "Claude commits itself");
    let tool = calls(2).await;
    assert_eq!(tool.len(), 1, "{tool:?}");
    let bosun_store::AgentCallKind::Commit { sha: Some(sha) } = &tool[0].kind else {
        panic!("no commit made: {tool:?}");
    };
    assert_eq!(
        scene.git(&["log", "-1", "--format=%s", sha]),
        "Add b.txt through the tool"
    );
    let runs = scene.runs(2).await;
    assert_eq!(trailer(&scene, sha, "Item"), ["demo#2"]);
    assert_eq!(
        trailer(&scene, sha, "Session"),
        [runs[0].session_key.clone()]
    );
    // Both landed on the user's target.
    assert!(scene.repo.join("a.txt").is_file());
    assert_eq!(
        std::fs::read_to_string(scene.repo.join("b.txt"))
            .unwrap()
            .trim(),
        "from-codex"
    );
}

/// A Codex card's work conflicts with a commit on the target at landing: its sessions commit
/// through the tool and cannot rebase, so no conflict session starts. The item is Needs you
/// (landing refused) after one session, with no conflict counted, and the Needs-you comment
/// names the conflicting file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_codex_landing_conflict_is_needs_you() {
    let mut scene = Scene::with_worktrees(None).await;
    let then = super::landing::commit_on_target(&scene, "a.txt", "Add a on the target");
    // The setup rewrites the configuration: the Codex one comes after it.
    super::landing::setup_once(&mut scene, &then);
    with_codex(&mut scene, true);
    scene.commit_tool = vec![crate::executor::provider::CODEX.to_owned()];
    let mut codex = card(1, "Conflicting", "test -f a.txt", "Item one.");
    codex.labels = vec!["fast".to_owned()];
    scene.write_board(&[codex]);
    scene.script(1, &["commit a.txt a".to_owned()]);
    let (task, watcher) = scene.start(None);
    let state = ended(&scene, 1, Duration::from_secs(120)).await;
    drained(&scene).await;
    task.abort();
    watcher.abort();

    assert_eq!(state, State::NeedsYou(Reason::LandingRefused));
    let it = scene.item(1).await.unwrap();
    assert_eq!(it.conflicts, 0, "{it:?}");
    assert_eq!(scene.runs(1).await.len(), 1, "no conflict session");
    let one = said(&scene, 1);
    assert!(
        one.contains("conflicts in a.txt") && one.contains("cannot rebase"),
        "{one}"
    );
}

/// The provider's session id the scenes' Codex sessions report: the one of the stream the
/// harness replays at the end of every script (`normal-end.jsonl`), so that replay reports the
/// same thread.
pub(super) const REPORTED: &str = "00000000-0000-4000-8000-052100000000";

/// Another thread than [`REPORTED`]: the one `limit-reset.jsonl` reports as it is.
const OTHER: &str = "00000000-0000-4000-8000-052200000000";

/// The init line of a session that reports `id`.
pub(super) fn init_line(id: &str) -> String {
    format!(r#"print {{"type":"system","subtype":"init","session_id":"{id}","model":"gpt"}}"#)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_codex_cards_cost_is_read_from_its_thread() {
    use super::control::{bodies, provider_message};

    let mut scene = Scene::with_worktrees(None).await;
    with_codex(&mut scene, true);
    let mut card = labelled(1, &["fast"]);
    card.body = card
        .body
        .replace("\n```\n", "\nbudget = { eqv = '1M' }\n```\n");
    scene.write_board(&[card]);
    let release = scene.path("release");
    scene.script(
        1,
        &[
            init_line(REPORTED),
            format!("wait {}", release.display()),
            "commit file1.txt under-budget".to_owned(),
        ],
    );
    let mut events = scene.subscribe("budget_exceeded");
    let (task, watcher) = scene.start(None);
    wait_for("the Codex thread id", Duration::from_secs(30), async || {
        scene.runs(1).await.first().is_some_and(|run| {
            run.provider_session.as_deref() == Some(REPORTED) && run.session_key != REPORTED
        })
    })
    .await;

    // Sol's input price is half the eqv reference's. A same-named session from another
    // provider must not add to the charge.
    let input = 3_000_000;
    let now = scene.clock.wall_ms();
    let mut writes = provider_message(
        ("codex", "gpt-6.2-sol"),
        1,
        REPORTED,
        now,
        input,
        &scene.repo,
    );
    writes.extend(provider_message(
        ("claude", bosun_core::DEFAULT_REFERENCE_MODEL),
        2,
        REPORTED,
        now,
        input,
        &scene.repo,
    ));
    scene.store.writer().write(writes).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline && !terminal(scene.state(1).await) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    std::fs::write(release, "").unwrap();
    let state = ended(&scene, 1, Duration::from_secs(60)).await;
    drained(&scene).await;
    task.abort();
    watcher.abort();

    assert_eq!(state, State::NeedsYou(Reason::Budget));
    let figures = bodies(&mut events);
    assert_eq!(figures.len(), 1, "{figures:?}");
    assert_eq!(figures[0]["cap"], "item_eqv");
    assert_eq!(figures[0]["item"], "demo#1");
    assert_eq!(figures[0]["used"], "1500000");
    assert_eq!(figures[0]["limit"], "1000000");
    let report = report_of(&scene, 1);
    assert!(
        report.contains("Cost: eqv 1,500,000; tokens 3,000,000 in"),
        "{report}"
    );
}

/// The window-limit stream, written to the scene as `name`: its reset a second before the
/// scene's clock (the park ends at once, nothing stays held), its session id `id` (`None`: an
/// id that does not parse, so the stream reports none). Returns its path.
fn limit_stream(scene: &Scene, name: &str, id: Option<&str>) -> String {
    let reset_s = scene.clock.wall_ms() / 1000 - 1;
    let fixture = std::fs::read_to_string(Scene::stream("limit-reset.jsonl"))
        .unwrap()
        .replace("946706400", &reset_s.to_string())
        .replace(OTHER, id.unwrap_or("not-an-id"));
    let path = scene.path(name);
    std::fs::write(&path, fixture).unwrap();
    path.display().to_string()
}

/// The `board_sync_error` texts `sub` has received so far.
fn troubles(sub: &mut crate::events::Subscriber) -> Vec<String> {
    match sub.take(10_000) {
        crate::events::Batch::Events(events) => events
            .iter()
            .filter_map(|e| {
                let v: serde_json::Value = serde_json::from_slice(&e.line).unwrap();
                v["params"]["body"]["error"].as_str().map(str::to_owned)
            })
            .collect(),
        crate::events::Batch::Lagged(_) => panic!("the subscription lagged"),
    }
}

fn trouble_events(scene: &Scene) -> crate::events::Subscriber {
    let filter = bosun_api::EventFilter {
        kinds: Some(vec!["board_sync_error".to_owned()]),
        tail: Some(bosun_api::Tail::default()),
    };
    scene.events.subscribe("test", None, None, filter).1
}

/// A Codex card's first session reports its own id ([`REPORTED`]) and ends at a window limit;
/// the item parks and its session is resumed. The id is on the first run's row as soon as it
/// is reported, the resume names it (`--resume`), and its row is bound to it too; bosun's own
/// id stays the run's `session_key` across the resume, and it, not the provider's, is the
/// `Session:` trailer of the resumed session's commit
/// (`mutant_loop_provider_session_not_stored` never writes the reported id: the resume finds
/// none and starts fresh).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_provider_assigned_id_is_persisted_and_used_to_resume() {
    let mut scene = Scene::with_worktrees(None).await;
    with_codex(&mut scene, true);
    let p = |name: &str| scene.path(name).display().to_string();
    let limit = limit_stream(&scene, "limit.jsonl", Some(REPORTED));
    scene.write_board(&[labelled(1, &["fast"])]);
    scene.script(
        1,
        &[
            format!("argv {}", p("argv1")),
            init_line(REPORTED),
            format!("once {} replay {limit}", p("limited")),
            format!("once {} exit 1", p("exited")),
            "commit file1.txt resumed-commit".to_owned(),
        ],
    );
    let (task, watcher) = scene.start(None);
    let state = ended(&scene, 1, Duration::from_secs(120)).await;
    drained(&scene).await;
    task.abort();
    watcher.abort();

    assert_eq!(state, State::Done(Outcome::Pass));
    let runs = scene.runs(1).await;
    assert_eq!(
        runs.iter().map(|r| r.mode).collect::<Vec<_>>(),
        [SpawnMode::Fresh, SpawnMode::Resume],
        "{runs:?}"
    );
    assert!(
        runs.iter()
            .all(|r| r.provider_session.as_deref() == Some(REPORTED)),
        "{runs:?}"
    );
    assert_eq!(flag_of(&scene, 1, "--resume").as_deref(), Some(REPORTED));
    let bosun = &runs[0].session_key;
    assert_ne!(bosun, REPORTED, "bosun's id is its own");
    assert_eq!(&runs[1].session_key, bosun, "{runs:?}");
    assert_eq!(
        trailer(&scene, ":/resumed-commit", "Session"),
        std::slice::from_ref(bosun)
    );
    assert_eq!(trailer(&scene, ":/resumed-commit", "Run"), ["a1s2"]);
}

/// A Codex card in worktree mode: its session starts and waits; the loop stops gracefully
/// (the session goes on under its shim) and only then does the session report its id. A new
/// loop re-attaches it and reads the line it missed: the row gets the id before the run ends.
/// The session then ends at a window limit, and the resume names the id kept across the
/// restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_before_the_id_is_stored_keeps_the_association() {
    let mut scene = Scene::with_worktrees(None).await;
    with_codex(&mut scene, true);
    let p = |name: &str| scene.path(name).display().to_string();
    let limit = limit_stream(&scene, "limit.jsonl", Some(REPORTED));
    scene.write_board(&[labelled(1, &["fast"])]);
    scene.script(
        1,
        &[
            format!("argv {}", p("argv1")),
            format!("once {} write {} started", p("m-started"), p("started")),
            format!("once {} wait {}", p("m-stopped"), p("stopped")),
            format!("once {} {}", p("m-init"), init_line(REPORTED)),
            format!("once {} write {} reported", p("m-reported"), p("reported")),
            format!("once {} wait {}", p("m-release"), p("release")),
            format!("once {} replay {limit}", p("m-limited")),
            format!("once {} exit 1", p("m-exited")),
            "commit file1.txt resumed-commit".to_owned(),
        ],
    );
    let (task, watcher) = scene.start(None);
    wait_file(&scene.path("started")).await;
    let mut row = None;
    wait_for("the shim's row with its pid", LIMIT, async || {
        row = processes(&scene, 1).await.into_iter().next();
        row.as_ref().is_some_and(|r| r.pid != 0)
    })
    .await;
    let record = bosun_proc::shim::Record::read(Path::new(&row.unwrap().record_path)).unwrap();
    let _reap = Reap(record.child);

    // The graceful stop; the session reports its id while no daemon reads it.
    watcher.abort();
    let _ = watcher.await;
    tokio::time::timeout(LIMIT, task)
        .await
        .expect("the loop ends at the stop")
        .unwrap();
    std::fs::write(scene.path("stopped"), "").unwrap();
    wait_file(&scene.path("reported")).await;
    let before = scene.runs(1).await;
    assert_eq!(before.len(), 1, "{before:?}");
    assert_eq!(
        before[0].provider_session, None,
        "not stored before the restart"
    );

    let (task, watcher) = scene.start(None);
    wait_for("the re-attach", LIMIT, async || {
        causes(&scene, 1).await.iter().any(|c| c == "reattached")
    })
    .await;
    let mut stored = None;
    wait_for("the reported id on the run row", LIMIT, async || {
        stored = scene.runs(1).await[0].provider_session.clone();
        stored.is_some()
    })
    .await;
    std::fs::write(scene.path("release"), "").unwrap();
    let state = ended(&scene, 1, Duration::from_secs(120)).await;
    task.abort();
    watcher.abort();

    assert_eq!(stored.as_deref(), Some(REPORTED));
    assert_eq!(state, State::Done(Outcome::Pass));
    let runs = scene.runs(1).await;
    assert_eq!(
        runs.iter().map(|r| r.mode).collect::<Vec<_>>(),
        [SpawnMode::Fresh, SpawnMode::Resume],
        "{runs:?}"
    );
    assert_eq!(flag_of(&scene, 1, "--resume").as_deref(), Some(REPORTED));
    assert_eq!(runs[1].session_key, runs[0].session_key);
}

/// A Codex card's first session reports [`REPORTED`] and ends at a window limit. Its resume
/// reports another thread ([`OTHER`]) and waits: it is killed, its end is a crash whose reason
/// names both ids, and its row stays bound to the first. The crash is resumed by the first id
/// again and that session ends the item (`mutant_loop_resume_other_thread` accepts the other
/// id: nothing is refused).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resumed_session_reporting_another_id_is_refused() {
    let mut scene = Scene::with_worktrees(None).await;
    with_codex(&mut scene, true);
    let p = |name: &str| scene.path(name).display().to_string();
    let limit = limit_stream(&scene, "limit.jsonl", Some(REPORTED));
    scene.write_board(&[labelled(1, &["fast"])]);
    scene.script(
        1,
        &[
            format!("once {} {}", p("m-init"), init_line(REPORTED)),
            format!("once {} replay {limit}", p("m-limited")),
            format!("once {} exit 1", p("m-exited")),
            format!("once {} {}", p("m-other"), init_line(OTHER)),
            format!("once {} wait {}", p("m-wait"), p("never")),
            "commit file1.txt x".to_owned(),
        ],
    );
    let mut sub = trouble_events(&scene);
    let (task, watcher) = scene.start(None);
    let state = ended(&scene, 1, Duration::from_secs(120)).await;
    drained(&scene).await;
    task.abort();
    watcher.abort();

    assert_eq!(state, State::Done(Outcome::Pass));
    let said = troubles(&mut sub);
    assert!(
        said.iter()
            .any(|t| t.contains(REPORTED) && t.contains(OTHER)),
        "no refusal naming both ids: {said:?}"
    );
    let runs = scene.runs(1).await;
    assert_eq!(runs.len(), 3, "{runs:?}");
    assert_eq!(runs[1].mode, SpawnMode::Resume);
    assert_eq!(runs[1].exit, Some(bosun_core::Exit::Crash), "{runs:?}");
    // The refusal is the run's end reason too, naming both ids (#308).
    let reason = runs[1].end_reason.as_deref().unwrap_or_default();
    assert!(
        reason.contains(REPORTED) && reason.contains(OTHER),
        "the end reason names both ids: {runs:?}"
    );
    assert!(
        runs.iter()
            .all(|r| r.provider_session.as_deref() == Some(REPORTED)),
        "never re-bound: {runs:?}"
    );
}

/// A Codex card's first session ends at a window limit without ever reporting an id: there is
/// nothing to resume by, so no resume is spawned; the tree is reset and a fresh session starts,
/// uncounted, as after a failed resume.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_that_never_reported_an_id_starts_fresh_instead_of_resuming() {
    let mut scene = Scene::with_worktrees(None).await;
    with_codex(&mut scene, true);
    let p = |name: &str| scene.path(name).display().to_string();
    let limit = limit_stream(&scene, "limit.jsonl", None);
    scene.write_board(&[labelled(1, &["fast"])]);
    scene.script(
        1,
        &[
            format!("argv {}", p("argv1")),
            format!("once {} replay {limit}", p("m-limited")),
            format!("once {} exit 1", p("m-exited")),
            "commit file1.txt x".to_owned(),
        ],
    );
    let (task, watcher) = scene.start(None);
    let state = ended(&scene, 1, Duration::from_secs(120)).await;
    drained(&scene).await;
    task.abort();
    watcher.abort();

    assert_eq!(state, State::Done(Outcome::Pass));
    let runs = scene.runs(1).await;
    assert_eq!(
        runs.iter().map(|r| r.mode).collect::<Vec<_>>(),
        [SpawnMode::Fresh, SpawnMode::Reset],
        "{runs:?}"
    );
    assert_eq!(runs[0].provider_session, None, "{runs:?}");
    assert_eq!(flag_of(&scene, 1, "--resume"), None, "never resumed");
    let item = scene.item(1).await.unwrap();
    assert_eq!(item.attempts, 1, "uncounted: {item:?}");
}
