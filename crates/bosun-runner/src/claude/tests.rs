use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::*;
use crate::ToolPolicy;

/// `fixtures/claude-stream/<name>.jsonl` (synthetic, see `fixtures/README.md`).
fn fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/claude-stream")
        .join(format!("{name}.jsonl"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn classify_fixture(name: &str, code: Option<i32>) -> Exit {
    ClaudeRunner::new("claude")
        .classify_exit(ProcessExit { code }, &Tail::from_text(&fixture(name)))
}

const RESET: u64 = 946_706_400; // 2000-01-01T06:00:00Z, the fixtures' reset

fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

fn is_crash(exit: &Exit) -> bool {
    matches!(exit, Exit::Crash { .. })
}

pub(crate) fn ctx() -> SessionContext {
    SessionContext {
        cwd: PathBuf::from("/fixture/repo-a"),
        writable_dirs: Vec::new(),
        session_id: SessionId::parse("00000000-0000-4000-8000-052100000000").unwrap(),
        prompt: "the task".to_owned(),
        resume_note: None,
        system_prompt_file: PathBuf::from("/fixture/run/system.md"),
        mcp_config_file: PathBuf::from("/fixture/run/mcp.json"),
        settings_file: PathBuf::from("/fixture/run/settings.json"),
        repo_mcp_servers: vec!["docs".to_owned()],
        policy: ToolPolicy::default(),
        model: None,
        effort: None,
    }
}

#[test]
fn a_bash_call_names_its_command() {
    let runner = ClaudeRunner::new("claude");
    let line = r#"{"type":"assistant","message":{"content":[
        {"type":"tool_use","name":"Bash","input":{"command":"cargo test"}},
        {"type":"tool_use","name":"Read","input":{"file_path":"src/lib.rs"}},
        {"type":"tool_use","name":"PowerShell","input":{"command":"Get-Location"}}
    ]}}"#;
    assert_eq!(runner.commands(line), ["cargo test", "Get-Location"]);
    assert!(!runner.wants_command_guard());
}

fn args(spawn: &Spawn) -> Vec<String> {
    spawn
        .args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

/// The values after `flag`, up to the next flag.
fn values<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
    args.iter()
        .skip_while(|a| *a != flag)
        .skip(1)
        .take_while(|a| !a.starts_with("--"))
        .map(String::as_str)
        .collect()
}

#[test]
fn each_fixture_classifies_as_expected() {
    type Expected = fn(&Exit) -> bool;
    let cases: &[(&str, Option<i32>, Expected)] = &[
        ("normal-end", Some(0), |e| *e == Exit::Ok),
        ("permission-denied", Some(0), |e| *e == Exit::Ok),
        ("question-text", Some(0), |e| *e == Exit::Ok),
        ("background-out", Some(0), |e| *e == Exit::Ok),
        ("limit-reset", Some(1), |e| {
            *e == Exit::Limit {
                reset: Some(at(RESET)),
                window: Some("five_hour".to_owned()),
            }
        }),
        ("limit-legacy-reset", Some(1), |e| {
            *e == Exit::Limit {
                reset: Some(at(RESET)),
                window: None,
            }
        }),
        ("limit-no-reset", Some(1), |e| {
            *e == Exit::Limit {
                reset: None,
                window: Some("five_hour".to_owned()),
            }
        }),
        ("overloaded", Some(1), |e| *e == Exit::Overloaded),
        ("rate-limited", Some(1), |e| *e == Exit::RateLimited),
        ("auth-expired", Some(1), |e| *e == Exit::Auth),
        ("crash-torn", Some(1), is_crash),
        ("crash-torn", None, is_crash),
        ("crash-error-result", Some(1), is_crash),
        // A normal stream with a failing exit code, or an exit code 0 without a result.
        ("normal-end", Some(1), is_crash),
        ("crash-torn", Some(0), is_crash),
    ];
    for (name, code, expected) in cases {
        let exit = classify_fixture(name, *code);
        assert!(expected(&exit), "{name} with exit code {code:?}: {exit:?}");
    }
}

/// Whether `exit` is a window limit with `reset`, whatever its window.
fn is_limit_with(exit: &Exit, reset: Option<SystemTime>) -> bool {
    matches!(exit, Exit::Limit { reset: r, .. } if *r == reset)
}

#[test]
fn a_limit_yields_its_reset_or_none() {
    for (name, reset) in [
        ("limit-reset", Some(at(RESET))),
        ("limit-legacy-reset", Some(at(RESET))),
        ("limit-no-reset", None),
    ] {
        let exit = classify_fixture(name, Some(1));
        assert!(is_limit_with(&exit, reset), "{name}: {exit:?}");
    }
}

#[test]
fn an_overload_is_retried_soon_not_a_window_limit() {
    assert_eq!(classify_fixture("overloaded", Some(1)), Exit::Overloaded);
    let result = r#"{"type":"result","subtype":"success","is_error":true,"session_id":"00000000-0000-4000-8000-053100000000","result":"API Error: Repeated 529 Overloaded errors","api_error_status":529,"terminal_reason":"api_error","uuid":"00000000-0000-4000-8000-153100000009"}"#;
    let exit = ClaudeRunner::new("claude")
        .classify_exit(ProcessExit { code: Some(1) }, &Tail::from_text(result));
    assert_eq!(exit, Exit::Overloaded);
}

#[test]
fn a_rate_limit_without_a_rejected_window_is_a_short_rate_limit() {
    assert_eq!(classify_fixture("rate-limited", Some(1)), Exit::RateLimited);
    // A rejected event wins over the 429 next to it.
    assert!(matches!(
        classify_fixture("limit-reset", Some(1)),
        Exit::Limit { .. }
    ));
}

#[test]
fn a_window_limit_names_its_window_as_reported() {
    let five_hour = Some("five_hour".to_owned());
    assert_eq!(
        classify_fixture("limit-reset", Some(1)),
        Exit::Limit {
            reset: Some(at(RESET)),
            window: five_hour.clone(),
        }
    );
    assert_eq!(
        classify_fixture("limit-no-reset", Some(1)),
        Exit::Limit {
            reset: None,
            window: five_hour,
        }
    );
    assert_eq!(
        classify_fixture("limit-legacy-reset", Some(1)),
        Exit::Limit {
            reset: Some(at(RESET)),
            window: None,
        }
    );
    let weekly = fixture("limit-reset").replace(
        r#""status":"rejected","rateLimitType":"five_hour""#,
        r#""status":"rejected","rateLimitType":"seven_day""#,
    );
    assert!(weekly.contains("seven_day"));
    let exit = ClaudeRunner::new("claude")
        .classify_exit(ProcessExit { code: Some(1) }, &Tail::from_text(&weekly));
    assert_eq!(
        exit,
        Exit::Limit {
            reset: Some(at(RESET)),
            window: Some("seven_day".to_owned()),
        }
    );
}

#[test]
fn a_question_in_the_text_is_not_a_question() {
    assert_eq!(classify_fixture("question-text", Some(0)), Exit::Ok);
}

#[test]
fn i_am_done_in_the_final_message_changes_nothing() {
    let done = r#"{"type":"assistant","message":{"model":"claude-opus-5-5","id":"msg_000000000000000052100099","role":"assistant","content":[{"type":"text","text":"I am done. The task is complete."}]},"session_id":"00000000-0000-4000-8000-052100000000"}"#;
    let runner = ClaudeRunner::new("claude");
    for (name, code) in [
        ("normal-end", Some(0)),
        ("crash-torn", Some(1)),
        ("crash-torn", None),
        ("crash-error-result", Some(1)),
        ("limit-no-reset", Some(1)),
        ("auth-expired", Some(1)),
    ] {
        let text = fixture(name);
        let mut tail = Tail::from_text(&text);
        let before = runner.classify_exit(ProcessExit { code }, &tail);
        tail.push(done);
        // Also before the result line, where the agent's last message sits.
        let mut lines: Vec<&str> = text.lines().collect();
        lines.insert(lines.len().saturating_sub(1), done);
        let inserted = Tail::from_text(&lines.join("\n"));
        assert_eq!(
            runner.classify_exit(ProcessExit { code }, &tail),
            before,
            "{name}, appended"
        );
        assert_eq!(
            runner.classify_exit(ProcessExit { code }, &inserted),
            before,
            "{name}, inserted"
        );
    }
}

#[test]
fn the_command_uses_the_pre_assigned_session_id_and_resume_names_it() {
    let runner = ClaudeRunner::new("claude");
    let ctx = ctx();
    let command = runner.command(&ctx);
    let argv = args(&command);
    assert_eq!(values(&argv, "--session-id"), [ctx.session_id.as_str()]);
    assert!(!argv.iter().any(|a| a == "--resume"));
    assert_eq!(command.stdin.as_deref(), Some("the task"));
    assert_eq!(command.cwd, ctx.cwd);
    assert_eq!(values(&argv, "--output-format"), ["stream-json"]);
    assert!(argv.iter().any(|a| a == "-p"));
    assert_eq!(
        values(&argv, "--append-system-prompt-file"),
        ["/fixture/run/system.md"]
    );

    let id = SessionId::parse("00000000-0000-4000-8000-052200000000").unwrap();
    let resume = runner.resume_command(&id, &ctx);
    let argv = args(&resume);
    assert_eq!(values(&argv, "--resume"), [id.as_str()]);
    assert!(!argv.iter().any(|a| a == "--session-id"));
    assert_eq!(resume.stdin.as_deref(), Some(RESUME_PROMPT));
    assert!(argv.iter().any(|a| a == "--strict-mcp-config"));

    // The stream reports the pre-assigned id back: Claude takes the daemon's id (#299).
    assert!(runner.assigns_session_id());
    let first = fixture("normal-end");
    let line = first.lines().next().unwrap();
    assert_eq!(
        runner.session_id(line).unwrap().as_str(),
        "00000000-0000-4000-8000-052100000000"
    );
    assert_eq!(runner.session_id("not json"), None);
}

#[test]
fn the_claude_command_ignores_writable_directories() {
    let runner = ClaudeRunner::new("claude");
    let mut ctx = ctx();
    let fresh = runner.command(&ctx).args;
    let resume = runner.resume_command(&ctx.session_id, &ctx).args;

    let dir = tempfile::tempdir().unwrap();
    ctx.writable_dirs = vec![dir.path().join("shared build")];
    assert_eq!(runner.command(&ctx).args, fresh);
    assert_eq!(runner.resume_command(&ctx.session_id, &ctx).args, resume);
}

#[test]
fn the_command_passes_the_session_settings_file() {
    let ctx = ctx();
    let runner = ClaudeRunner::new("claude");
    for spawn in [
        runner.command(&ctx),
        runner.resume_command(&ctx.session_id, &ctx),
    ] {
        let argv = args(&spawn);
        assert_eq!(
            argv.iter().filter(|a| *a == "--settings").count(),
            1,
            "one `--settings`: {argv:?}"
        );
        assert_eq!(
            values(&argv, "--settings"),
            ["/fixture/run/settings.json"],
            "{argv:?}"
        );
        let sources = argv.iter().position(|a| a == "--setting-sources").unwrap();
        let settings = argv.iter().position(|a| a == "--settings").unwrap();
        assert!(sources < settings, "after `--setting-sources`: {argv:?}");
    }
}

#[test]
fn the_session_settings_hold_a_pre_compact_hook_that_prints_the_instructions_file() {
    let text = session_settings(Path::new("C:\\fixture\\run\\compact.md")).unwrap();
    let value: Value = serde_json::from_str(&text).unwrap();
    let root = value.as_object().unwrap();
    assert_eq!(
        root.keys().collect::<Vec<_>>(),
        ["hooks"],
        "only `hooks`: {text}"
    );
    let hooks = root["hooks"].as_object().unwrap();
    assert_eq!(hooks.keys().collect::<Vec<_>>(), ["PreCompact"], "{text}");
    let entries = hooks["PreCompact"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{text}");
    assert_eq!(entries[0]["matcher"], "", "{text}");
    let commands = entries[0]["hooks"].as_array().unwrap();
    assert_eq!(commands.len(), 1, "{text}");
    assert_eq!(commands[0]["type"], "command", "{text}");
    assert_eq!(
        commands[0]["command"], "cat 'C:/fixture/run/compact.md'",
        "{text}"
    );
    assert_eq!(commands[0]["timeout"], COMPACT_HOOK_TIMEOUT, "{text}");

    assert_eq!(
        session_settings(Path::new("/fixture/o'run/compact.md")),
        Err(SettingsError::Quote)
    );
}

#[test]
fn the_command_offers_only_the_built_in_tools_a_card_uses() {
    let ctx = ctx();
    for spawn in [
        ClaudeRunner::new("claude").command(&ctx),
        ClaudeRunner::new("claude").resume_command(&ctx.session_id, &ctx),
    ] {
        let argv = args(&spawn);
        assert_eq!(
            values(&argv, "--tools"),
            [BUILTIN_TOOLS.join(",")],
            "one comma-joined list: {argv:?}"
        );
        assert_eq!(
            BUILTIN_TOOLS,
            ["Bash", "Read", "Edit", "Write", "Grep", "Glob", "TaskStop"]
        );
        for unused in ["Task", "Monitor", "NotebookEdit", "ToolSearch"] {
            assert!(
                !values(&argv, "--tools")
                    .iter()
                    .any(|list| list.split(',').any(|tool| tool == unused)),
                "{unused} is not offered: {argv:?}"
            );
        }
    }
}

#[test]
fn the_command_loads_only_the_session_mcp_servers() {
    let ctx = ctx();
    for spawn in [
        ClaudeRunner::new("claude").command(&ctx),
        ClaudeRunner::new("claude").resume_command(&ctx.session_id, &ctx),
    ] {
        let argv = args(&spawn);
        assert!(
            argv.iter().any(|a| a == "--strict-mcp-config"),
            "the strict MCP flag: {argv:?}"
        );
        assert_eq!(
            argv.iter().filter(|a| *a == "--mcp-config").count(),
            1,
            "one MCP configuration"
        );
        assert_eq!(values(&argv, "--mcp-config"), ["/fixture/run/mcp.json"]);
        assert_eq!(
            values(&argv, "--setting-sources"),
            ["project"],
            "no user settings or hooks: {argv:?}"
        );
        // The only settings passed are the session's own file (its PreCompact hook).
        assert_eq!(
            values(&argv, "--settings"),
            ["/fixture/run/settings.json"],
            "{argv:?}"
        );
        assert!(!argv.iter().any(|a| a == "--dangerously-skip-permissions"));
    }

    // The file holds bosun and the repository's servers, nothing else.
    let repo = [McpServer {
        name: "docs".to_owned(),
        config: r#"{"command":"docs-mcp"}"#.to_owned(),
    }];
    let text = mcp_config(r#"{"command":"bosun-mcp","args":["--item","7"]}"#, &repo).unwrap();
    let value: Value = serde_json::from_str(&text).unwrap();
    let names: BTreeSet<&str> = value["mcpServers"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(names, BTreeSet::from(["bosun", "docs"]));
    assert_eq!(value.as_object().unwrap().len(), 1, "mcpServers only");
    assert_eq!(value["mcpServers"]["docs"]["command"], "docs-mcp");
}

#[test]
fn the_command_turns_auto_memory_off() {
    let ctx = ctx();
    for spawn in [
        ClaudeRunner::new("claude").command(&ctx),
        ClaudeRunner::new("claude").resume_command(&ctx.session_id, &ctx),
    ] {
        let env: Vec<(String, String)> = spawn
            .env
            .iter()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect();
        assert!(
            env.contains(&("CLAUDE_CODE_DISABLE_AUTO_MEMORY".to_owned(), "1".to_owned())),
            "auto memory off: {env:?}"
        );
    }
}

#[test]
fn the_command_waits_for_background_work_without_a_ceiling() {
    let ctx = ctx();
    for spawn in [
        ClaudeRunner::new("claude").command(&ctx),
        ClaudeRunner::new("claude").resume_command(&ctx.session_id, &ctx),
    ] {
        let env: Vec<(String, String)> = spawn
            .env
            .iter()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect();
        assert!(
            env.contains(&(
                "CLAUDE_CODE_PRINT_BG_WAIT_CEILING_MS".to_owned(),
                "0".to_owned()
            )),
            "no ceiling on background work: {env:?}"
        );
    }
}

#[test]
fn the_command_names_bosun_as_the_client() {
    let ctx = ctx();
    for spawn in [
        ClaudeRunner::new("claude").command(&ctx),
        ClaudeRunner::new("claude").resume_command(&ctx.session_id, &ctx),
    ] {
        let env: Vec<(String, String)> = spawn
            .env
            .iter()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect();
        assert!(
            env.contains(&("CLAUDE_CODE_ENTRYPOINT".to_owned(), "bosun".to_owned())),
            "the client is named bosun, not sdk-cli: {env:?}"
        );
    }
}

/// The background tasks out at the end of `lines`, as the runner reads them.
fn background_out<'a>(lines: impl IntoIterator<Item = &'a str>) -> u32 {
    let runner = ClaudeRunner::new("claude");
    let mut tasks = crate::BackgroundTasks::default();
    for line in lines {
        tasks.observe(runner.background(line));
    }
    tasks.out()
}

#[test]
fn a_background_task_still_running_at_exit_is_counted() {
    // The command finished and the ambient task is the CLI's own: only the agent is out.
    assert_eq!(background_out(fixture("background-out").lines()), 1);
}

#[test]
fn a_session_without_background_work_counts_none() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/claude-stream");
    let mut seen = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        if name == "background-out" || path.extension().is_none_or(|e| e != "jsonl") {
            continue;
        }
        seen += 1;
        assert_eq!(background_out(fixture(&name).lines()), 0, "{name}");
    }
    assert!(seen >= 9, "the other fixtures: {seen}");
    assert_eq!(background_out(["not json", "{\"type\":"]), 0);
}

#[test]
fn a_task_the_cli_stopped_after_the_last_turn_is_counted() {
    let started = r#"{"type":"system","subtype":"task_started","task_id":"a0000000005200001","task_type":"local_agent","is_backgrounded":true}"#;
    let text = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Waiting for the review."}]},"parent_tool_use_id":null}"#;
    let stopped = r#"{"type":"system","subtype":"task_notification","task_id":"a0000000005200001","status":"stopped"}"#;
    let next = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"I stopped the review."}]}}"#;
    let subagent = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Reviewing."}]},"parent_tool_use_id":"toolu_000000000000000052090002"}"#;
    // The CLI stopped it at exit, with no turn after it.
    assert_eq!(background_out([started, text, stopped]), 1);
    // Claude stopped it and went on.
    assert_eq!(background_out([started, text, stopped, next]), 0);
    // A subagent's turn is not the main conversation's.
    assert_eq!(background_out([started, text, stopped, subagent]), 1);
}

#[test]
fn mcp_config_refuses_a_bad_server() {
    let server = |name: &str, config: &str| McpServer {
        name: name.to_owned(),
        config: config.to_owned(),
    };
    assert_eq!(
        mcp_config("{}", &[server("bosun", "{}")]),
        Err(McpConfigError::Duplicate {
            name: "bosun".to_owned()
        })
    );
    assert_eq!(
        mcp_config("{}", &[server("a", "{}"), server("a", "{}")]),
        Err(McpConfigError::Duplicate {
            name: "a".to_owned()
        })
    );
    assert_eq!(
        mcp_config("{}", &[server("a", "[1]")]),
        Err(McpConfigError::NotAnObject {
            name: "a".to_owned()
        })
    );
    assert!(mcp_config("not json", &[]).is_err());
}

#[test]
fn protected_entries_become_edit_deny_rules() {
    let mut ctx = ctx();
    ctx.policy.protected = ["docs/frozen", "harness.rs", ".gitignore", "!odd"]
        .map(str::to_owned)
        .to_vec();
    ctx.policy.deny.push("WebFetch".to_owned());
    let argv = args(&ClaudeRunner::new("claude").command(&ctx));
    let denied = values(&argv, "--disallowedTools");
    assert_eq!(
        denied,
        [
            "Bash(git push:*)",
            "PowerShell(git push:*)",
            "Edit(/docs/frozen)",
            "Edit(/docs/frozen/**)",
            "Edit(harness.rs)",
            "Edit(**/harness.rs/**)",
            "Edit(.gitignore)",
            "Edit(**/.gitignore/**)",
            r"Edit(\!odd)",
            r"Edit(**/\!odd/**)",
            "WebFetch",
        ]
    );
    for prefix in ["Write(", "NotebookEdit("] {
        assert!(!argv.iter().any(|a| a.starts_with(prefix)), "{argv:?}");
    }
    // The resumed session gets the same rules.
    let session = SessionId::parse("00000000-0000-4000-8000-052100000000").unwrap();
    let resumed = args(&ClaudeRunner::new("claude").resume_command(&session, &ctx));
    assert_eq!(values(&resumed, "--disallowedTools"), denied);
}

#[test]
fn the_tool_lists_come_from_the_policy_and_push_is_denied() {
    let mut ctx = ctx();
    ctx.policy.deny.push("WebFetch".to_owned());
    let argv = args(&ClaudeRunner::new("claude").command(&ctx));
    let allowed = values(&argv, "--allowedTools");
    for tool in [
        "mcp__bosun__ask_question",
        "mcp__bosun__submit_summary",
        "mcp__bosun__note",
        "mcp__docs",
        "Read",
        "Bash",
    ] {
        assert!(allowed.contains(&tool), "{tool} allowed: {allowed:?}");
    }
    let denied = values(&argv, "--disallowedTools");
    assert_eq!(
        denied,
        ["Bash(git push:*)", "PowerShell(git push:*)", "WebFetch"]
    );
    assert_eq!(values(&argv, "--permission-mode"), ["dontAsk"]);

    ctx.policy.allow_push = true;
    let argv = args(&ClaudeRunner::new("claude").command(&ctx));
    assert_eq!(values(&argv, "--disallowedTools"), ["WebFetch"]);

    ctx.policy.deny.clear();
    ctx.model = Some("opus".to_owned());
    let argv = args(&ClaudeRunner::new("claude").command(&ctx));
    assert!(!argv.iter().any(|a| a == "--disallowedTools"));
    assert_eq!(values(&argv, "--model"), ["opus"]);
}

#[test]
fn the_command_passes_the_effort_only_when_given() {
    let runner = ClaudeRunner::new("claude");
    let mut ctx = ctx();
    ctx.effort = Some("xhigh".to_owned());
    for spawn in [
        runner.command(&ctx),
        runner.resume_command(&ctx.session_id, &ctx),
    ] {
        let argv = args(&spawn);
        assert_eq!(
            argv.iter().filter(|a| *a == "--effort").count(),
            1,
            "one effort flag: {argv:?}"
        );
        assert_eq!(values(&argv, "--effort"), ["xhigh"]);
    }
    ctx.effort = None;
    for spawn in [
        runner.command(&ctx),
        runner.resume_command(&ctx.session_id, &ctx),
    ] {
        let argv = args(&spawn);
        assert!(!argv.iter().any(|a| a == "--effort"), "{argv:?}");
    }
}

#[test]
fn the_live_tail_collapses_the_stream() {
    let runner = ClaudeRunner::new("claude");
    let entries: Vec<LiveEntry> = fixture("permission-denied")
        .lines()
        .flat_map(|line| runner.live_entries(line))
        .collect();
    assert_eq!(
        entries,
        [
            LiveEntry::Started {
                model: Some("claude-opus-5-5".to_owned())
            },
            LiveEntry::Tool {
                name: "Bash".to_owned()
            },
            LiveEntry::Denied {
                tool: "Bash".to_owned()
            },
            LiveEntry::Text("Push is not allowed here; the commit stays local.".to_owned()),
            LiveEntry::Ended { is_error: false },
        ]
    );
    let errors: Vec<LiveEntry> = fixture("auth-expired")
        .lines()
        .flat_map(|line| runner.live_entries(line))
        .collect();
    assert!(matches!(&errors[1], LiveEntry::Error(text) if text.contains("expired")));
    assert_eq!(errors[2], LiveEntry::Ended { is_error: true });
    assert_eq!(runner.live_entries("{\"type\":\"assistant\","), []);
}

#[test]
fn a_reset_in_milliseconds_is_read_as_milliseconds() {
    assert_eq!(epoch(RESET * 1000), epoch(RESET));
    assert_eq!(
        legacy_reset("Claude AI usage limit reached|946706400 more"),
        Some(RESET)
    );
    assert_eq!(legacy_reset("usage limit reached"), None);
    let rejected = format!(
        r#"{{"type":"rate_limit_event","rate_limit_info":{{"status":"rejected","rateLimitType":"five_hour","resetsAt":{}}},"uuid":"00000000-0000-4000-8000-152200000009","session_id":"00000000-0000-4000-8000-052200000000"}}"#,
        RESET * 1000
    );
    let exit = ClaudeRunner::new("claude")
        .classify_exit(ProcessExit { code: Some(1) }, &Tail::from_text(&rejected));
    assert_eq!(
        exit,
        Exit::Limit {
            reset: Some(at(RESET)),
            window: Some("five_hour".to_owned()),
        }
    );
}

#[test]
fn the_result_lists_the_denied_calls_with_their_targets() {
    let runner = ClaudeRunner::new("claude");
    let denials = |text: &str| runner.denials(&Tail::from_text(text));
    let push = Denial {
        tool: "Bash".to_owned(),
        target: Some("git push origin HEAD".to_owned()),
        reason: Some("rule".to_owned()),
    };

    let stream = fixture("permission-denied");
    assert_eq!(denials(&stream), std::slice::from_ref(&push));

    // Killed before its result: the event still in the tail names the tool and the reason.
    let cut = stream
        .lines()
        .filter(|line| !line.starts_with(r#"{"type":"result""#))
        .collect::<Vec<_>>()
        .join("\n");
    assert_ne!(cut, stream);
    assert_eq!(
        denials(&cut),
        [Denial {
            target: None,
            ..push
        }]
    );

    assert_eq!(denials(&fixture("normal-end")), []);

    let result = r#"{"type":"result","subtype":"success","is_error":false,"result":"done","permission_denials":[{"tool_name":"Edit","tool_use_id":"toolu_e1","tool_input":{"file_path":"src/a.rs","old_string":"a","new_string":"b"}},{"tool_name":"mcp__docs__lookup","tool_use_id":"toolu_m1","tool_input":{"depth":2,"topic":"x"}}]}"#;
    assert_eq!(
        denials(result),
        [
            Denial {
                tool: "Edit".to_owned(),
                target: Some("src/a.rs".to_owned()),
                reason: None,
            },
            Denial {
                tool: "mcp__docs__lookup".to_owned(),
                target: Some(r#"{"depth":2,"topic":"x"}"#.to_owned()),
                reason: None,
            },
        ]
    );

    let long = format!(
        r#"{{"type":"result","is_error":false,"permission_denials":[{{"tool_name":"Bash","tool_input":{{"command":"{}"}}}}]}}"#,
        "é".repeat(600)
    );
    let capped = denials(&long);
    assert_eq!(
        capped[0].target.as_deref().map(|t| t.chars().count()),
        Some(Denial::TARGET_CAP)
    );
}
