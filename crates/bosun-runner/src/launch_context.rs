//! Offline measurements of the initial launch fixtures. Build the same commands as the
//! runner tests, then project the launch inputs onto counts before writing the summary.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::{Value, json};

use crate::prompt::{self, Comment, PromptInput};
use crate::{Runner, SessionContext, Spawn, claude, codex};

const CARD: &str = "Keep a café audit trail. Fixture token: synthetic-card-secret";
const RULES: &str =
    "Apply fixture rules from /fixture/private/rules.md. Key: synthetic-rule-secret";
const ISSUE: &str = "Linked issue synthetic-owner/upstream#42: Audit trail";
const COMMENT: &str = "Keep previous versions. Fixture token: synthetic-issue-secret";

fn size(parts: impl IntoIterator<Item = impl AsRef<str>>) -> Value {
    let (count, utf8_bytes) = parts.into_iter().fold((0, 0), |(count, bytes), part| {
        (count + 1, bytes + part.as_ref().len())
    });
    json!({ "count": count, "utf8_bytes": utf8_bytes })
}

fn flag_values<'a>(args: &'a [&str], flag: &str) -> impl Iterator<Item = &'a str> {
    let start = args.iter().position(|arg| *arg == flag);
    args.iter()
        .skip(start.map_or(args.len(), |index| index + 1))
        .take_while(|arg| !arg.starts_with("--"))
        .copied()
}

#[derive(Clone, Copy)]
enum Provider {
    Claude,
    Codex,
}

/// Read the system instructions from their actual launch carrier. Measure tool identifiers
/// and permission selectors without serializing argv, executable paths, or environment.
fn launch_fields(provider: Provider, spawn: &Spawn) -> (String, Value) {
    assert!(spawn.refusal.is_none(), "fixture launch must be accepted");
    let args: Vec<_> = spawn.args.iter().map(|arg| arg.to_str().unwrap()).collect();
    match provider {
        Provider::Claude => {
            assert_eq!(
                flag_values(&args, "--permission-mode").next(),
                Some("dontAsk")
            );
            assert!(args.contains(&"--strict-mcp-config"));
            let file = |flag| Path::new(flag_values(&args, flag).next().unwrap());
            let config: Value =
                serde_json::from_slice(&std::fs::read(file("--mcp-config")).unwrap()).unwrap();
            let servers = config["mcpServers"].as_object().unwrap();
            let allowed: Vec<_> = flag_values(&args, "--allowedTools").collect();
            let tools = json!({
                "built_in_tools": size(flag_values(&args, "--tools").flat_map(|arg| arg.split(','))),
                "mcp_servers": size(servers.keys()),
                "named_mcp_tools": size(allowed.iter().copied().filter(|name| {
                    name.starts_with("mcp__bosun__")
                })),
                "allowed_tool_selectors": size(allowed),
                "denied_tool_selectors": size(flag_values(&args, "--disallowedTools")),
            });
            (
                std::fs::read_to_string(file("--append-system-prompt-file")).unwrap(),
                tools,
            )
        }
        Provider::Codex => {
            assert!(
                args.windows(2)
                    .any(|pair| pair == ["-s", "workspace-write"])
            );
            let settings: Vec<_> = args
                .windows(2)
                .filter_map(|pair| (pair[0] == "-c").then_some(pair[1]))
                .collect();
            assert!(settings.contains(&r#"approval_policy="never""#));
            let rules = settings
                .iter()
                .find_map(|arg| arg.strip_prefix("developer_instructions="))
                .expect("the fixture rules fit in the Codex command");
            let servers = settings.iter().filter_map(|arg| {
                let (key, _) = arg.split_once('=')?;
                key.strip_prefix("mcp_servers.")?.strip_suffix(".command")
            });
            let approved = settings.iter().filter_map(|arg| {
                arg.strip_prefix("mcp_servers.bosun.tools.")?
                    .strip_suffix(r#".approval_mode="approve""#)
            });
            let tools = json!({
                "built_in_tools": null,
                "mcp_servers": size(servers),
                "named_mcp_tools": size(approved.map(|name| format!("mcp__bosun__{name}"))),
                "allowed_tool_selectors": null,
                "denied_tool_selectors": null,
            });
            (serde_json::from_str(rules).unwrap(), tools)
        }
    }
}

fn measure_prompt(
    user: &str,
    system: &str,
    card_bytes: usize,
    linked_count: usize,
    suppressed_bytes: usize,
    tools: &Value,
) -> Value {
    let mut linked_bytes = user.len() - card_bytes;
    // Mutant (`mutant_expand_prompt_counts_duplicate_issue`): include the omitted copy.
    if bosun_mutant::mutant!("mutant_expand_prompt_counts_duplicate_issue") {
        linked_bytes += suppressed_bytes;
    }
    let mut summary = json!({
        "card": { "count": 1, "utf8_bytes": card_bytes },
        "rules": size([system]),
        "linked_issue": { "count": linked_count, "utf8_bytes": linked_bytes },
        "tool_metadata": tools,
        "provider_hidden_prefix": null,
        "server_cache_accounting": null,
    });
    // Mutant (`mutant_expand_prompt_emits_source_string`): serialize the source alongside counts.
    if bosun_mutant::mutant!("mutant_expand_prompt_emits_source_string") {
        summary["source"] = json!(user);
    }
    summary
}

/// Model the same pair of post-snapshot inputs as the daemon's linked-issue fixture.
fn measure_pair(provider: Provider, runner: &dyn Runner, mut ctx: SessionContext) -> Value {
    let mut input = PromptInput {
        item: "fixture#1".into(),
        prose: CARD.into(),
        verdict: "test -f audit.txt".into(),
        attempt: 1,
        max_attempts: 2,
        previous_verdict: None,
        verdict_tail_bytes: prompt::VERDICT_TAIL_BYTES,
        previous_refusal: Vec::new(),
        previous_background_out: 0,
        standing_instructions: RULES.into(),
        comments: Vec::new(),
        daemon_comment_ids: BTreeSet::new(),
        conflict: None,
        protected: ctx.policy.protected.clone(),
        commits_through_tool: matches!(provider, Provider::Codex),
    };
    let card_bytes = prompt::build(&input).user.len();
    input.comments = [ISSUE, COMMENT]
        .map(|body| Comment {
            author: "fixture-author".into(),
            node_id: String::new(),
            hidden_key: None,
            body: body.into(),
        })
        .to_vec();
    let deduplicated = prompt::build(&input);
    std::fs::write(&ctx.system_prompt_file, &deduplicated.system).unwrap();
    ctx.prompt = deduplicated.user;
    let mut once = runner.command(&ctx);
    assert!(
        once.stdin.as_deref() == Some(ctx.prompt.as_str()),
        "the deduplicated user message is carried unchanged"
    );

    let repeated_issue = format!("{ISSUE}\n\n{CARD}");
    input.comments[0].body.clone_from(&repeated_issue);
    let repeated = prompt::build(&input);
    assert!(repeated.system == deduplicated.system, "rules are pinned");
    ctx.prompt = repeated.user;
    let mut twice = runner.command(&ctx);
    assert!(
        twice.stdin.as_deref() == Some(ctx.prompt.as_str()),
        "the repeated user message is carried unchanged"
    );

    let once_user = once.stdin.take().unwrap();
    let twice_user = twice.stdin.take().unwrap();
    // Compare the complete launch configuration privately, including environment, permission
    // flags, tool selectors, and the references to the shared config and settings files.
    assert!(once == twice, "launch configuration is pinned");
    assert!(once_user.contains(ISSUE) && once_user.contains(COMMENT));
    assert!(
        twice_user.contains(&repeated_issue)
            && twice_user.replacen(&repeated_issue, ISSUE, 1) == once_user,
        "only the duplicate body differs in the launched text"
    );
    let (rules, tools) = launch_fields(provider, &once);
    assert!(
        rules == deduplicated.system,
        "measure the rules carried by the launch"
    );

    let measure = |user, suppressed_bytes| {
        measure_prompt(
            user,
            &rules,
            card_bytes,
            input.comments.len(),
            suppressed_bytes,
            &tools,
        )
    };
    json!({
        "repeated": measure(&twice_user, 0),
        "deduplicated": measure(&once_user, repeated_issue.len() - ISSUE.len()),
    })
}

fn fixture_summary() -> String {
    let dir = tempfile::tempdir().unwrap();
    let codex_ctx = codex::tests::ctx(dir.path());
    let claude_ctx = SessionContext {
        system_prompt_file: codex_ctx.system_prompt_file.clone(),
        mcp_config_file: codex_ctx.mcp_config_file.clone(),
        settings_file: codex_ctx.settings_file.clone(),
        ..claude::tests::ctx()
    };
    let compact = dir.path().join("compact.md");
    std::fs::write(&compact, "Fixture compaction instructions.").unwrap();
    let settings = claude::session_settings(&compact).unwrap();
    std::fs::write(&claude_ctx.settings_file, settings).unwrap();

    let claude = measure_pair(
        Provider::Claude,
        &claude::ClaudeRunner::new("claude"),
        claude_ctx,
    );
    let codex = measure_pair(
        Provider::Codex,
        &codex::CodexRunner::new("codex", dir.path().join("codex-home")),
        codex_ctx,
    );
    json!({ "claude": claude, "codex": codex }).to_string()
}

#[test]
fn launch_context_footprint_changes_only_linked_issue_bytes() {
    let summary: Value = serde_json::from_str(&fixture_summary()).unwrap();
    for provider in ["claude", "codex"] {
        let before = &summary[provider]["repeated"];
        let after = &summary[provider]["deduplicated"];
        let linked_bytes = &before["linked_issue"]["utf8_bytes"];
        let actual =
            linked_bytes.as_u64().unwrap() - after["linked_issue"]["utf8_bytes"].as_u64().unwrap();
        assert_eq!(
            actual,
            (2 + CARD.len()) as u64,
            "{provider} linked issue byte delta"
        );
        let mut after = after.clone();
        after["linked_issue"]["utf8_bytes"] = linked_bytes.clone();
        assert!(
            after == *before,
            "only linked issue bytes change for {provider}"
        );
    }
}

#[test]
fn launch_context_footprint_emits_only_bounded_counts() {
    fn check_size(size: &Value) {
        assert_eq!(size.as_object().unwrap().len(), 2);
        assert!(
            size["count"]
                .as_u64()
                .is_some_and(|n| (1..=64).contains(&n))
        );
        assert!(
            size["utf8_bytes"]
                .as_u64()
                .is_some_and(|n| (1..=16_384).contains(&n))
        );
    }

    let output = fixture_summary();
    let summary: Value = serde_json::from_str(&output).unwrap();
    assert!(output.len() <= 4096);
    assert_eq!(summary.as_object().unwrap().len(), 2);
    for provider in ["claude", "codex"] {
        assert_eq!(summary[provider].as_object().unwrap().len(), 2);
        for arm in ["repeated", "deduplicated"] {
            let launch = &summary[provider][arm];
            assert_eq!(
                launch.as_object().unwrap().len(),
                6,
                "unexpected summary field"
            );
            for key in ["card", "rules", "linked_issue"] {
                check_size(&launch[key]);
            }
            for key in ["provider_hidden_prefix", "server_cache_accounting"] {
                assert_eq!(launch.get(key), Some(&Value::Null));
            }
            let tools = &launch["tool_metadata"];
            assert_eq!(tools.as_object().unwrap().len(), 5);
            for key in ["mcp_servers", "named_mcp_tools"] {
                check_size(&tools[key]);
            }
            for key in [
                "built_in_tools",
                "allowed_tool_selectors",
                "denied_tool_selectors",
            ] {
                if provider == "claude" {
                    check_size(&tools[key]);
                } else {
                    assert_eq!(tools.get(key), Some(&Value::Null));
                }
            }
        }
    }
    println!("{output}");
}
