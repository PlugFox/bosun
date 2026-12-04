use std::path::{Path, PathBuf};

use super::*;
use crate::ToolPolicy;

/// `fixtures/<dir>/<name>` (scrubbed, see `fixtures/README.md`).
fn fixture_file(dir: &str, name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(dir)
        .join(name)
}

/// A stream of `fixtures/codex-stream/` (a `.jsonl` stdout or a `.stderr` text).
fn stream(name: &str) -> String {
    let path = fixture_file("codex-stream", name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

const CREDENTIAL: &str = "fixture-credential-0001";

/// 2000-01-02T01:00:00Z, the reset of `fixtures/codex/rollout-limit-with-reset.jsonl`.
const RESET: u64 = 946_774_800;

fn runner(home: &Path) -> CodexRunner {
    CodexRunner::new("codex", home)
}

fn classify(runner: &CodexRunner, name: &str, code: i32) -> Exit {
    runner.classify_exit(
        ProcessExit { code: Some(code) },
        &Tail::from_text(&stream(name)),
    )
}

/// A context whose system prompt and MCP configuration files are written in `dir`.
pub(crate) fn ctx(dir: &Path) -> SessionContext {
    let system_prompt_file = dir.join("system.md");
    std::fs::write(&system_prompt_file, "The \"rules\".\nC:\\fixture").unwrap();
    let mcp_config_file = dir.join("mcp.json");
    let mcp = serde_json::json!({
        "mcpServers": {
            "bosun": {
                "command": "C:\\fixture\\bin\\bosun-mcp.exe",
                "args": ["--item", "fixture#1"],
                "env": { CREDENTIAL_VAR: CREDENTIAL, "BOSUN_ENDPOINT": "fixture-endpoint" },
            },
            "docs": { "command": "docs-mcp", "args": ["serve"] },
        }
    });
    std::fs::write(&mcp_config_file, mcp.to_string()).unwrap();
    SessionContext {
        cwd: PathBuf::from("C:\\fixture\\wt-1"),
        writable_dirs: Vec::new(),
        session_id: SessionId::parse("00000000-0000-4000-8000-002000000001").unwrap(),
        prompt: "the task".to_owned(),
        resume_note: None,
        system_prompt_file,
        mcp_config_file,
        settings_file: dir.join("settings.json"),
        repo_mcp_servers: vec!["docs".to_owned()],
        policy: ToolPolicy {
            protected: vec!["CLAUDE.md".to_owned()],
            ..ToolPolicy::default()
        },
        model: Some("mock-model".to_owned()),
        effort: Some("high".to_owned()),
    }
}

fn args_of(spawn: &Spawn) -> Vec<String> {
    spawn
        .args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

/// Whether `pair` appears as two adjacent arguments.
fn has_pair(args: &[String], pair: [&str; 2]) -> bool {
    args.windows(2).any(|w| w[0] == pair[0] && w[1] == pair[1])
}

#[test]
fn the_command_isolates_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    let spawn = runner(&dir.path().join("codex-home")).command(&ctx);
    let args = args_of(&spawn);
    assert_eq!(args[..2], ["exec", "--json"]);
    assert!(args.iter().any(|a| a == "--ignore-user-config"), "{args:?}");
    assert!(has_pair(&args, ["-s", "workspace-write"]), "{args:?}");
    assert!(
        has_pair(&args, ["-c", r#"approval_policy="never""#]),
        "{args:?}"
    );
    assert!(has_pair(&args, ["--thread-source", "bosun"]), "{args:?}");
    assert!(has_pair(&args, ["-C", "C:\\fixture\\wt-1"]), "{args:?}");
    assert!(has_pair(&args, ["-m", "mock-model"]), "{args:?}");
    assert!(
        has_pair(&args, ["-c", r#"model_reasoning_effort="high""#]),
        "{args:?}"
    );
    assert_eq!(
        has_pair(&args, ["-c", WINDOWS_SANDBOX]),
        cfg!(windows),
        "{args:?}"
    );
    assert!(
        has_pair(
            &args,
            [
                "-c",
                r#"developer_instructions="The \"rules\".\nC:\\fixture""#
            ]
        ),
        "{args:?}"
    );
    // Never the escapes from the sandbox or the rollout.
    for banned in [
        "--ephemeral",
        "--dangerously-bypass-approvals-and-sandbox",
        "danger-full-access",
        "--full-auto",
    ] {
        assert!(
            !args.iter().any(|a| a.contains(banned)),
            "{banned}: {args:?}"
        );
    }
    // The policy is not passed: the protected path is nowhere in argv.
    assert!(!args.iter().any(|a| a.contains("CLAUDE.md")), "{args:?}");
    // The servers.
    for entry in [
        r#"mcp_servers.bosun.command="C:\\fixture\\bin\\bosun-mcp.exe""#,
        r#"mcp_servers.bosun.args=["--item", "fixture#1"]"#,
        r#"mcp_servers.bosun.env={"BOSUN_ENDPOINT"="fixture-endpoint"}"#,
        "mcp_servers.bosun.required=true",
        r#"mcp_servers.bosun.env_vars=["BOSUN_AGENT_CREDENTIAL"]"#,
        r#"mcp_servers.bosun.tools.ask_question.approval_mode="approve""#,
        r#"mcp_servers.bosun.tools.submit_summary.approval_mode="approve""#,
        r#"mcp_servers.bosun.tools.note.approval_mode="approve""#,
        r#"mcp_servers.docs.command="docs-mcp""#,
        r#"mcp_servers.docs.args=["serve"]"#,
        r#"shell_environment_policy.exclude=["BOSUN_AGENT_CREDENTIAL"]"#,
    ] {
        assert!(has_pair(&args, ["-c", entry]), "{entry}: {args:?}");
    }
    assert!(
        !args
            .iter()
            .any(|a| a.starts_with("mcp_servers.docs.required"))
    );
    // The credential: in the environment, never in argv.
    assert!(!args.iter().any(|a| a.contains(CREDENTIAL)), "{args:?}");
    assert!(
        spawn
            .env
            .contains(&(CREDENTIAL_VAR.into(), CREDENTIAL.into()))
    );
    assert!(spawn.env.contains(&(
        "CODEX_HOME".into(),
        dir.path().join("codex-home").into_os_string()
    )));
    // The prompt on standard input.
    assert_eq!(args.last().map(String::as_str), Some("-"));
    assert_eq!(spawn.stdin.as_deref(), Some("the task"));
    assert_eq!(spawn.cwd, ctx.cwd);
}

#[test]
fn a_writable_directory_is_added_to_the_sandbox() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("build a");
    let b = dir.path().join("build b");
    let mut ctx = ctx(dir.path());
    ctx.writable_dirs = vec![a.clone(), b.clone()];

    let args = runner(dir.path()).command(&ctx).args;
    let cd = args.iter().position(|arg| arg == "-C").unwrap();
    assert_eq!(
        args[cd..cd + 6],
        [
            "-C".into(),
            ctx.cwd.into_os_string(),
            "--add-dir".into(),
            a.into_os_string(),
            "--add-dir".into(),
            b.into_os_string(),
        ],
    );
    assert_eq!(args.iter().filter(|arg| *arg == "--add-dir").count(), 2);
    assert_eq!(args.last().unwrap(), "-");
}

#[test]
fn a_resume_keeps_the_writable_directories() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("build a");
    let b = dir.path().join("build b");
    let mut ctx = ctx(dir.path());
    ctx.writable_dirs = vec![a.clone(), b.clone()];
    let id = SessionId::parse("00000000-0000-4000-8000-002000000002").unwrap();

    let args = runner(dir.path()).resume_command(&id, &ctx).args;
    let tail = args.len() - 3;
    assert_eq!(args[tail..], ["resume", id.as_str(), "-"]);
    let writable_args = [
        "--add-dir".into(),
        a.into_os_string(),
        "--add-dir".into(),
        b.into_os_string(),
    ];
    assert!(args[..tail].windows(4).any(|pair| pair == writable_args));
}

#[test]
fn no_writable_directory_adds_no_flag() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    let runner = runner(dir.path());
    for spawn in [
        runner.command(&ctx),
        runner.resume_command(&ctx.session_id, &ctx),
    ] {
        assert!(!spawn.args.iter().any(|arg| arg == "--add-dir"));
    }
}

#[test]
fn a_long_system_prompt_goes_on_standard_input() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    let long = "x".repeat(INSTRUCTIONS_ARGV_MAX);
    std::fs::write(&ctx.system_prompt_file, &long).unwrap();
    let spawn = runner(dir.path()).command(&ctx);
    assert!(
        !args_of(&spawn)
            .iter()
            .any(|a| a.starts_with("developer_instructions"))
    );
    assert_eq!(spawn.stdin, Some(format!("{long}\n\nthe task")));
}

/// The long prompt went on the first turn's standard input, which the thread keeps: a resume
/// sends the resume prompt alone (#308).
#[test]
fn a_long_prompt_is_not_repeated_on_resume() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    let long = "x".repeat(INSTRUCTIONS_ARGV_MAX);
    std::fs::write(&ctx.system_prompt_file, &long).unwrap();
    let id = SessionId::parse("00000000-0000-4000-8000-002000000002").unwrap();
    let resume = runner(dir.path()).resume_command(&id, &ctx);
    assert_eq!(resume.stdin.as_deref(), Some(RESUME_PROMPT));
    assert!(
        !args_of(&resume)
            .iter()
            .any(|a| a.starts_with("developer_instructions"))
    );
}

/// A system prompt file that cannot be read is named as `model_instructions_file`, which Codex
/// fails to read at startup: the session never runs without the prompt, fresh or resumed, and
/// the startup failure is a crash that names the file (#308; `mutant_codex_prompt_optional`
/// leaves the entry out: the session would run without the prompt).
#[test]
fn an_unreadable_system_prompt_fails_the_session_at_startup() {
    let dir = tempfile::tempdir().unwrap();
    let mut ctx = ctx(dir.path());
    ctx.system_prompt_file = dir.path().join("missing-system.md");
    let runner = runner(dir.path());
    let entry = format!(
        "model_instructions_file={}",
        toml_string(&ctx.system_prompt_file.to_string_lossy())
    );
    let id = SessionId::parse("00000000-0000-4000-8000-002000000002").unwrap();
    for spawn in [runner.command(&ctx), runner.resume_command(&id, &ctx)] {
        let args = args_of(&spawn);
        assert!(spawn.refusal.is_some(), "{spawn:?}");
        assert!(has_pair(&args, ["-c", &entry]), "{args:?}");
        assert!(
            !args.iter().any(|a| a.starts_with("developer_instructions")),
            "{args:?}"
        );
    }
    // What Codex says when it cannot read the file: a crash naming it.
    let said = format!(
        "Error: failed to read model instructions file {}: The system cannot find the file \
         specified. (os error 2)",
        ctx.system_prompt_file.display()
    );
    match runner.classify_exit(ProcessExit { code: Some(1) }, &Tail::from_text(&said)) {
        Exit::Crash { reason } => assert!(reason.contains("missing-system.md"), "{reason}"),
        other => panic!("{other:?}"),
    }
}

/// A system prompt file that cannot be read is refused by bosun while the command is built,
/// fresh or resumed: the command carries a refusal naming the file, which the daemon ends the
/// session with as a crash before anything is started (#311). The caller here starts only what
/// carries no refusal: nothing is (`mutant_codex_prompt_left_to_codex` leaves the refusal out:
/// Codex would be started and left to fail on the file itself). A readable prompt is no refusal.
#[test]
fn an_unreadable_system_prompt_never_spawns_codex() {
    let dir = tempfile::tempdir().unwrap();
    let mut ctx = ctx(dir.path());
    assert_eq!(runner(dir.path()).command(&ctx).refusal, None);
    ctx.system_prompt_file = dir.path().join("missing-system.md");
    let runner = runner(dir.path());
    let id = SessionId::parse("00000000-0000-4000-8000-002000000003").unwrap();
    for spawn in [runner.command(&ctx), runner.resume_command(&id, &ctx)] {
        // What the daemon does with a command: a refusal is the session's end, a crash with
        // the refusal as its reason; a command without one is started.
        let Some(reason) = &spawn.refusal else {
            panic!("Codex would be started: {spawn:?}");
        };
        assert!(reason.contains("missing-system.md"), "{reason}");
        assert!(reason.contains("not started"), "{reason}");
    }
}

/// A repository server whose name is not a bare TOML key stays one key of `mcp_servers`.
#[test]
fn a_server_name_with_a_dot_is_quoted() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    let mcp = serde_json::json!({
        "mcpServers": {
            "my.server": { "command": "dotted-mcp" },
            "my server": { "command": "spaced-mcp" },
            "plain_one-2": { "command": "plain-mcp" },
        }
    });
    std::fs::write(&ctx.mcp_config_file, mcp.to_string()).unwrap();
    let args = args_of(&runner(dir.path()).command(&ctx));
    for entry in [
        r#"mcp_servers."my.server".command="dotted-mcp""#,
        r#"mcp_servers."my server".command="spaced-mcp""#,
        r#"mcp_servers.plain_one-2.command="plain-mcp""#,
    ] {
        assert!(has_pair(&args, ["-c", entry]), "{entry}: {args:?}");
    }
    assert!(
        !args.iter().any(|a| a.starts_with("mcp_servers.my.server")),
        "{args:?}"
    );
}

#[test]
fn an_unreadable_mcp_configuration_still_requires_bosun() {
    let dir = tempfile::tempdir().unwrap();
    let mut ctx = ctx(dir.path());
    ctx.mcp_config_file = dir.path().join("missing.json");
    let args = args_of(&runner(dir.path()).command(&ctx));
    assert!(
        has_pair(&args, ["-c", "mcp_servers.bosun.required=true"]),
        "{args:?}"
    );
}

#[test]
fn the_resume_command_names_the_thread_after_the_options() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    let runner = runner(dir.path());
    let id = SessionId::parse("00000000-0000-4000-8000-002000000002").unwrap();
    let fresh = args_of(&runner.command(&ctx));
    let resume = runner.resume_command(&id, &ctx);
    let args = args_of(&resume);
    assert_eq!(
        args[args.len() - 3..],
        ["resume", "00000000-0000-4000-8000-002000000002", "-"]
    );
    // The same options, before `resume`.
    assert_eq!(args[..args.len() - 3], fresh[..fresh.len() - 1]);
    assert_eq!(resume.stdin.as_deref(), Some(RESUME_PROMPT));
    assert!(!args.iter().any(|a| a.contains(CREDENTIAL)));
    assert!(
        resume
            .env
            .contains(&(CREDENTIAL_VAR.into(), CREDENTIAL.into()))
    );
}

#[test]
fn the_thread_id_is_the_session_id() {
    let runner = runner(Path::new("C:\\fixture\\codex-home"));
    // Codex assigns it: the daemon persists the reported one and resumes by it (#299).
    assert!(!runner.assigns_session_id());
    let ids: Vec<SessionId> = stream("resume.jsonl")
        .lines()
        .filter_map(|line| runner.session_id(line))
        .collect();
    assert_eq!(
        ids,
        [SessionId::parse("00000000-0000-4000-8000-002000000002").unwrap()]
    );
    assert_eq!(runner.session_id(r#"{"type":"turn.started"}"#), None);
    assert_eq!(runner.session_id("not json"), None);
}

#[test]
fn live_entries_show_text_commands_and_mcp_calls() {
    let runner = runner(Path::new("C:\\fixture\\codex-home"));
    let entries = |name: &str| -> Vec<LiveEntry> {
        stream(name)
            .lines()
            .flat_map(|line| runner.live_entries(line))
            .collect()
    };
    let mcp = entries("fresh-mcp-call.jsonl");
    assert_eq!(mcp[0], LiveEntry::Started { model: None });
    assert!(matches!(&mcp[1], LiveEntry::Text(t) if t.contains("PowerShell command")));
    assert_eq!(
        mcp[2],
        LiveEntry::Tool {
            name: "mcp__bosun__ask_question".to_owned()
        }
    );
    assert!(matches!(&mcp[3], LiveEntry::Text(t) if t.starts_with("done")));
    assert_eq!(mcp[4], LiveEntry::Ended { is_error: false });
    assert_eq!(mcp.len(), 5, "{mcp:?}");

    let shell = entries("fresh-sandbox-denial.jsonl");
    let tools: Vec<&LiveEntry> = shell
        .iter()
        .filter(|e| matches!(e, LiveEntry::Tool { .. }))
        .collect();
    assert_eq!(
        tools,
        [&LiveEntry::Tool {
            name: "shell".to_owned()
        }; 2]
    );
    assert_eq!(runner.background(&stream("fresh-sandbox-denial.jsonl")), []);
}

#[test]
fn a_started_command_is_unwrapped_from_its_shell() {
    let runner = runner(Path::new("C:\\fixture\\codex-home"));
    assert!(runner.wants_command_guard());
    let fixture = stream("fresh-sandbox-denial.jsonl");
    assert!(
        fixture
            .lines()
            .any(|line| runner.commands(line) == ["git add f.txt"])
    );
    for (wrapped, expected) in [
        (
            r#""C:\fixture\bin\PWSH.EXE" -NoProfile -Command 'cargo test -p bosund'"#,
            "cargo test -p bosund",
        ),
        (
            r#"/bin/bash -lc "cargo test -p bosund""#,
            "cargo test -p bosund",
        ),
        (r#"cmd /c "cargo test -p bosund""#, "cargo test -p bosund"),
        ("cargo test", "cargo test"),
        ("bash -lc 'cargo test", "bash -lc 'cargo test"),
        ("bash -lc", "bash -lc"),
    ] {
        let event = serde_json::json!({
            "type": "item.started",
            "item": {"type": "command_execution", "command": wrapped},
        });
        assert_eq!(runner.commands(&event.to_string()), [expected]);
    }
    let completed = serde_json::json!({
        "type": "item.completed",
        "item": {"type": "command_execution", "command": "cargo test"},
    });
    assert_eq!(
        runner.commands(&completed.to_string()),
        Vec::<String>::new()
    );
}

#[test]
fn a_resume_note_precedes_the_resume_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let runner = runner(dir.path());
    let mut ctx = ctx(dir.path());
    let note = "The daemon stopped your command: cargo test -p bosund\nUse a filter.\n\n";
    ctx.resume_note = Some(note.to_owned());
    let spawn = runner.resume_command(&ctx.session_id, &ctx);
    assert_eq!(spawn.stdin.unwrap(), format!("{note}{RESUME_PROMPT}"));
}

#[test]
fn each_end_is_classified() {
    let dir = tempfile::tempdir().unwrap();
    let runner = runner(dir.path());
    assert_eq!(classify(&runner, "fresh-mcp-call.jsonl", 0), Exit::Ok);
    assert_eq!(classify(&runner, "fresh-sandbox-denial.jsonl", 0), Exit::Ok);
    assert_eq!(classify(&runner, "resume.jsonl", 0), Exit::Ok);
    // No rollout in this home: the limit has no reset.
    assert_eq!(
        classify(&runner, "limit-with-reset.jsonl", 1),
        Exit::Limit {
            reset: None,
            window: None
        }
    );
    assert_eq!(
        classify(&runner, "limit-without-reset.jsonl", 1),
        Exit::Limit {
            reset: None,
            window: None
        }
    );
    assert_eq!(classify(&runner, "throttle.jsonl", 1), Exit::RateLimited);
    assert_eq!(classify(&runner, "overload.jsonl", 1), Exit::Overloaded);
    assert_eq!(classify(&runner, "unauthorized.jsonl", 1), Exit::Auth);
    match classify(&runner, "startup-failure.stderr", 1) {
        Exit::Crash { reason } => assert!(
            reason.contains("Model provider `nope` not found"),
            "{reason}"
        ),
        other => panic!("{other:?}"),
    }
    match classify(&runner, "resume-unknown-thread.stderr", 1) {
        Exit::Crash { reason } => assert!(reason.contains(NO_ROLLOUT), "{reason}"),
        other => panic!("{other:?}"),
    }
    // Empty output, and a tail torn before the turn's end.
    assert!(matches!(
        runner.classify_exit(ProcessExit { code: Some(1) }, &Tail::from_text("")),
        Exit::Crash { .. }
    ));
    let torn: String = stream("fresh-mcp-call.jsonl")
        .lines()
        .take(4)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(matches!(
        runner.classify_exit(ProcessExit { code: None }, &Tail::from_text(&torn)),
        Exit::Crash { .. }
    ));
    // A success code without the turn's end is not a success.
    assert!(matches!(
        runner.classify_exit(ProcessExit { code: Some(0) }, &Tail::from_text(&torn)),
        Exit::Crash { .. }
    ));
}

/// A turn that reported a transient error, recovered and finished is a success (#308;
/// `mutant_codex_error_beats_completion` lets the recorded 503 win: `Overloaded`).
#[test]
fn a_turn_that_recovers_from_an_error_is_ok() {
    let dir = tempfile::tempdir().unwrap();
    let runner = runner(dir.path());
    assert_eq!(classify(&runner, "recovered-error.jsonl", 0), Exit::Ok);
    // The same stream with a failing exit is still not a success.
    assert_eq!(
        classify(&runner, "recovered-error.jsonl", 1),
        Exit::Overloaded
    );
}

/// The thread's rollout, `fixtures/codex/rollout-limit-with-reset.jsonl` with its reset at
/// `reset` (epoch seconds), written into `home`.
fn rollout_with_reset(home: &Path, reset: u64) {
    let day = home.join("sessions/2000/01/02");
    std::fs::create_dir_all(&day).unwrap();
    let text = std::fs::read_to_string(fixture_file("codex", "rollout-limit-with-reset.jsonl"))
        .unwrap()
        .replace(
            &format!("\"resets_at\": {RESET}"),
            &format!("\"resets_at\": {reset}"),
        );
    std::fs::write(
        day.join("rollout-2000-01-02T00-00-00-00000000-0000-4000-8000-002000000003.jsonl"),
        text,
    )
    .unwrap();
}

/// The thread hit a limit before (its rollout's spent window reset in 2000) and hits one now
/// with no fresh `token_count`: the past reset is no reset.
#[test]
fn a_past_reset_is_no_reset() {
    let home = tempfile::tempdir().unwrap();
    rollout_with_reset(home.path(), RESET);
    assert_eq!(
        classify(&runner(home.path()), "limit-with-reset.jsonl", 1),
        Exit::Limit {
            reset: None,
            window: None
        }
    );
}

#[test]
fn a_limit_takes_its_reset_from_the_rollout() {
    let home = tempfile::tempdir().unwrap();
    // An hour from now, whole seconds.
    let reset = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    rollout_with_reset(home.path(), reset);
    let day = home.path().join("sessions/2000/01/02");
    // Another thread's rollout is not read.
    std::fs::write(
        day.join("rollout-2000-01-02T00-00-00-00000000-0000-4000-8000-002000000004.jsonl"),
        "",
    )
    .unwrap();
    let runner = runner(home.path());
    assert_eq!(
        classify(&runner, "limit-with-reset.jsonl", 1),
        Exit::Limit {
            reset: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(reset)),
            window: Some("300m".to_owned()),
        }
    );
    assert_eq!(
        classify(&runner, "limit-without-reset.jsonl", 1),
        Exit::Limit {
            reset: None,
            window: None
        }
    );
}

#[test]
fn a_limit_without_a_rollout_has_no_reset() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(
        classify(
            &runner(&home.path().join("absent")),
            "limit-with-reset.jsonl",
            1
        ),
        Exit::Limit {
            reset: None,
            window: None
        }
    );
}

#[test]
fn a_sandbox_refusal_is_a_denial() {
    let runner = runner(Path::new("C:\\fixture\\codex-home"));
    let denials = runner.denials(&Tail::from_text(&stream("fresh-sandbox-denial.jsonl")));
    assert_eq!(
        denials,
        [Denial {
            tool: "shell".to_owned(),
            target: Some(r#""C:\fixture\bin\pwsh.exe" -Command 'git add f.txt'"#.to_owned()),
            reason: Some("sandbox".to_owned()),
        }]
    );
    // An agent message that mentions a policy is not a refusal.
    assert_eq!(
        runner.denials(&Tail::from_text(&stream("fresh-mcp-call.jsonl"))),
        []
    );
}
