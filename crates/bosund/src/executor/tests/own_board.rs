//! The executor loop on cards and journal comments in the identity's store (#300).

use bosun_core::publish::report_key;
use bosun_queue::OPERATOR_AUTHOR;
use bosun_store::{CachedIssue, CardActor, CardColumn, CardEventKind, IssueRef, IssueState, Write};
use serde_json::{Value, json};

use super::providers::{REPORTED, with_codex};
use super::*;
use crate::view_tests::card_of;
use crate::{board as board_api, state as daemon_state};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ready_admission_preview_matches_explain_and_the_claim_snapshot() {
    let mut scene = Scene::on_own_board().await;
    scene.identity_more = "default_preset = 'medium'".into();
    scene.config_more = "\n[identity.test.preset.medium]\nprovider = 'claude'\nmodel = 'sonnet'\neffort = 'medium'\n\n\
                         [budget]\nitem_eqv = 5_000_000\nitem_wall_clock = '1h'\n"
        .into();
    let config = scene
        .config_text("'docs/frozen'")
        .replace("model = 'opus'\n", "");
    std::fs::write(&scene.config_path, config).unwrap();
    let mut api = scene.open_api().await;
    let operator = crate::view_tests::TOKEN;
    api.control = crate::control::Control::with_token(operator, None);
    let mut draft = card(1, "Ready review", "test -f one.txt", "See #42 for context.");
    draft.column = Column::Backlog;
    draft.body = draft.body.replace(
        "verdict = ",
        "budget = { eqv = 600000, wall = '17m' }\nverdict = ",
    );
    scene.write_board(&[draft]);
    let show = crate::cards::dispatch(&api, "card.show", json!({"identity": "test", "card": 1}))
        .await
        .unwrap();
    let mut request = json!({
        "identity": "test", "card": 1, "source": "Backlog",
        "source_guard": show["placement_guard"], "target": {"type": "top"},
    });
    let preview = crate::cards::dispatch(&api, "card.ready_preview", request.clone())
        .await
        .unwrap();
    assert_eq!(preview["card"], 1);
    assert_eq!(preview["title"], "Ready review");
    assert_eq!(preview["repo"], "demo");
    assert_eq!(preview["findings"][0]["severity"], "warning");
    assert_eq!(preview["token_eqv"], "600000");
    assert_eq!(preview["wall_seconds"], "1020");
    let explain = board_api::dispatch(
        &api,
        "queue.explain",
        json!({"identity": "test", "repo": "demo", "card": 1}),
    )
    .await
    .unwrap();
    let setting = |key: &str| {
        &explain["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["key"] == key)
            .unwrap()["value"]
    };
    for key in ["preset", "provider", "model", "effort"] {
        assert_eq!(&preview[key], setting(key));
    }
    assert_eq!(preview["preset"], "medium");
    assert_eq!(preview["token_eqv"], *setting("budget.eqv"));
    assert_eq!(setting("budget.wall"), "17m");
    assert_eq!(preview["findings"], explain["findings"]);
    assert_eq!(
        scene.store.reader().card(1).await.unwrap().unwrap().column,
        CardColumn::Backlog
    );

    request["column"] = json!("Ready");
    request["operator"] = json!(operator);
    request["ready_preview_guard"] = preview["guard"].clone();
    crate::cards::dispatch(&api, "card.place", request)
        .await
        .unwrap();
    scene.script(1, &["commit one.txt one".to_owned()]);
    let queue = board_api::board_of(&api.identities["test"], "demo").unwrap();
    let (task, watcher) = scene.start_with(None, queue);
    assert_eq!(
        ended(&scene, 1, Duration::from_secs(120)).await,
        State::Done(Outcome::Pass)
    );
    drained(&scene).await;
    task.abort();
    watcher.abort();
    let snapshot = scene
        .store
        .reader()
        .snapshot(&bosun_core::ItemId::new("demo#1"))
        .await
        .unwrap()
        .unwrap();
    let claimed: Value = serde_json::from_str(&snapshot.contract_json).unwrap();
    for (field, key) in [
        ("preset", "preset"),
        ("provider", "session_provider"),
        ("model", "session_model"),
        ("effort", "session_effort"),
    ] {
        assert_eq!(preview[field], claimed[key]);
    }
    for (field, key) in [("token_eqv", "eqv"), ("wall_seconds", "wall_s")] {
        let cap = claimed["budget"][key].as_u64().unwrap();
        assert_eq!(preview[field], cap.to_string());
    }
    daemon_state::shut_down(api.identities).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_card_on_the_own_board_runs_to_done() {
    let scene = Scene::on_own_board().await;
    let release = scene.path("verdict-release");
    let verdict = format!(
        "test -f one.txt && while [ ! -f '{}' ]; do sleep 0.1; done",
        sh_path(&release)
    );
    scene.write_board(&[card(1, "One", &verdict, "Item one.")]);
    scene.script(1, &["commit one.txt one".to_owned()]);
    let (task, watcher) = scene.start(None);

    // Let the Verify projection reach the board while the verdict is in flight.
    wait_for(
        "the verdict to start",
        Duration::from_secs(120),
        async || scene.state(1).await == Some(State::Verifying),
    )
    .await;
    drained(&scene).await;
    std::fs::write(&release, "").unwrap();
    assert_eq!(
        ended(&scene, 1, Duration::from_secs(120)).await,
        State::Done(Outcome::Pass)
    );
    drained(&scene).await;
    task.abort();
    watcher.abort();
    assert_eq!(scene.spawner.spawns.load(Ordering::SeqCst), 1);
    assert!(scene.repo.join("one.txt").exists(), "the change landed");
    assert!(!scene.board.exists());

    let reader = scene.store.reader();
    let row = reader.card(1).await.unwrap().unwrap();
    assert_eq!(row.column, CardColumn::Done);
    let report = report_key(&ItemId::new("demo#1"));
    assert!(
        row.comments.iter().any(|c| {
            c.author == "bosun" && c.key.as_deref() == Some(report.as_str()) && !c.body.is_empty()
        }),
        "{:?}",
        row.comments
    );
    let columns: Vec<_> = reader
        .card_events(1)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|e| {
            let field = match e.kind {
                CardEventKind::Created => "column",
                CardEventKind::Moved => "to",
                _ => return None,
            };
            let detail: Value = serde_json::from_str(&e.detail_json).unwrap();
            Some((e.actor, detail[field].as_str().unwrap().to_owned()))
        })
        .collect();
    assert_eq!(
        columns,
        [
            (CardActor::User, "ready"),
            (CardActor::Bosun, "in_progress"),
            (CardActor::Bosun, "verify"),
            (CardActor::Bosun, "done"),
        ]
        .map(|(actor, column)| (actor, column.to_owned()))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_card_moved_back_to_backlog_is_cancelled() {
    let scene = Scene::on_own_board().await;
    scene.write_board(&[card(1, "One", "test -f one.txt", "Item one.")]);
    let started = scene.path("session-started");
    scene.script(
        1,
        &[
            format!("write {} x", started.display()),
            format!("wait {}", scene.path("never").display()),
        ],
    );
    let (task, watcher) = scene.start(None);
    wait_file(&started).await;
    drained(&scene).await;
    assert_eq!(scene.cards()[0].column, Column::InProgress);
    user_moves(&scene, CardColumn::Backlog).await;

    wait_for(
        "the item and its session to end",
        Duration::from_secs(30),
        async || {
            scene.state(1).await == Some(State::Cancelled)
                && scene.runs(1).await.iter().all(|r| r.ended_ms.is_some())
        },
    )
    .await;
    drained(&scene).await;
    task.abort();
    watcher.abort();
    assert_eq!(scene.cards()[0].column, Column::Backlog);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_blocked_card_waits_for_its_blocker_on_the_own_board() {
    let scene = Scene::on_own_board().await;
    let mut one = card(1, "One", "test -f one.txt", "Item one.");
    one.column = Column::Backlog;
    let mut two = card(2, "Two", "test -f two.txt", "Item two.");
    two.body = two
        .body
        .replace("verdict = ", "blocked-by = [\"C-1\"]\nverdict = ");
    scene.write_board(&[two, one]);
    let reader = scene.store.reader();
    let one = reader.card(1).await.unwrap().unwrap();
    let two = reader.card(2).await.unwrap().unwrap();
    assert!(two.rank < one.rank, "ranks follow the order of insertion");
    let column_of_two = || {
        scene
            .cards()
            .into_iter()
            .find(|c| c.id.0 == 2)
            .unwrap()
            .column
    };
    scene.script(1, &["commit one.txt one".to_owned()]);
    scene.script(2, &["commit two.txt two".to_owned()]);
    let (task, watcher) = scene.start(None);

    wait_for(
        "the blocker to be published",
        Duration::from_secs(30),
        async || {
            scene.blockers.of("demo").iter().any(|waiting| {
                waiting.item == ItemId::new("demo#2") && waiting.open == [ItemId::new("demo#1")]
            })
        },
    )
    .await;
    assert_eq!(column_of_two(), Column::Ready);
    let runs = scene.runs(2).await;
    assert!(runs.is_empty(), "{runs:?}");
    user_moves(&scene, CardColumn::Ready).await;

    assert_eq!(
        ended(&scene, 2, Duration::from_secs(120)).await,
        State::Done(Outcome::Pass)
    );
    drained(&scene).await;
    task.abort();
    watcher.abort();
    assert_eq!(scene.state(1).await, Some(State::Done(Outcome::Pass)));
    assert_eq!(column_of_two(), Column::Done);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_users_journal_comment_is_in_the_snapshot_and_a_strangers_is_not() {
    let scene = Scene::on_own_board().await;
    scene.write_board(&[card(1, "One", "test -f one.txt", "Item one.")]);
    let at_ms = scene.clock.wall_ms();
    scene
        .store
        .writer()
        .write(
            [
                ("user", "Keep the public API."),
                ("someone", "Change that API."),
            ]
            .into_iter()
            .map(|(author, body)| Write::CardCommented {
                card: 1,
                author: author.to_owned(),
                key: None,
                body: body.to_owned(),
                upsert: false,
                actor: CardActor::User,
                at_ms,
            })
            .collect(),
        )
        .await
        .unwrap();
    scene.script(1, &["commit one.txt one".to_owned()]);
    let (task, watcher) = scene.start(None);
    assert_eq!(
        ended(&scene, 1, Duration::from_secs(120)).await,
        State::Done(Outcome::Pass)
    );
    drained(&scene).await;
    task.abort();
    watcher.abort();

    let snapshot = scene
        .store
        .reader()
        .snapshot(&ItemId::new("demo#1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&snapshot.comments_json).unwrap(),
        json!([{"author": OPERATOR_AUTHOR, "key": null, "body": "Keep the public API."}])
    );
}

fn issue(scene: &Scene) -> CachedIssue {
    CachedIssue {
        reference: IssueRef {
            host: "github.com".into(),
            owner: "synthetic-owner".into(),
            repo: "upstream".into(),
            number: 42,
        },
        node_id: "synthetic-issue".into(),
        title: "Keep an audit trail".into(),
        body: "Record edits in order.".into(),
        state: IssueState::Open,
        author: Some("LOCAL".into()),
        editor: None,
        comments_json: "[]".into(),
        comments_cut: 0,
        updated_at: "2030-01-01T00:00:00Z".into(),
        fetched_ms: scene.clock.wall_ms(),
    }
}

async fn sync_issue(scene: &Scene, issue: CachedIssue) {
    scene
        .store
        .writer()
        .write(vec![Write::IssueCached {
            issue: Box::new(issue),
            require_link: true,
        }])
        .await
        .unwrap();
}

const ISSUE_HEADING: &str = "Linked issue synthetic-owner/upstream#42: Keep an audit trail";
const ACCEPTANCE: &str = "## Acceptance\n\n- [ ] Keep the café audit trail.";
const VERDICT: &str = "test -f audit.txt";

/// Capture the initial user message and Bosun-supplied system instructions without a provider
/// account. One extra terminal newline makes the control distinct at comparison time while
/// snapshot normalization renders it as the original repeated prompt.
async fn linked_prompt_fixture(provider: &str, duplicate: bool) -> (String, String) {
    let mut scene = Scene::on_own_board().await;
    scene.enable_worktrees();
    with_codex(&mut scene, false);
    let mut card = card(1, "Audit trail", VERDICT, ACCEPTANCE);
    if provider == "codex" {
        card.labels.push("fast".into());
    }
    scene.write_board(std::slice::from_ref(&card));
    let mut issue = issue(&scene);
    issue.body = card.body.clone();
    if !duplicate {
        issue.body.push('\n');
    }
    issue.editor = Some(LOGIN.into());
    issue.comments_json = json!([
        {"author": LOGIN, "editor": null, "body": "Keep the previous versions."},
        {"author": "stranger", "editor": null, "body": "Discard the audit trail."},
        {"author": LOGIN, "editor": "stranger", "body": "Erase the previous versions."},
    ])
    .to_string();
    scene.link_issue(1, issue.clone()).await;
    scene
        .store
        .writer()
        .write(vec![Write::CardCommented {
            card: 1,
            author: "user".into(),
            key: None,
            body: "Keep the public API.".into(),
            upsert: false,
            actor: CardActor::User,
            at_ms: scene.clock.wall_ms(),
        }])
        .await
        .unwrap();

    let path = scene.path("prompt");
    let release = scene.path("release");
    let mut script = Vec::new();
    if provider == "codex" {
        script.push(format!(
            r#"print {{"type":"thread.started","thread_id":"{REPORTED}"}}"#
        ));
    }
    script.extend([
        format!("stdin {}", path.display()),
        format!("wait {}", release.display()),
        "commit audit.txt audit".to_owned(),
    ]);
    if provider == "codex" {
        script.push(r#"print {"type":"turn.completed"}"#.to_owned());
    }
    scene.script(1, &script);
    let (mut options, deps) = scene.options_and_deps(None, scene.queue());
    options.runners.codex = Some(scene.agent_of("codex"));
    let (_config, rx) = watch::channel(Arc::new(scene.config()));
    let task = tokio::spawn(Loop::new(options, deps, rx).run());
    wait_file(&path).await;

    let runs = scene.runs(1).await;
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].provider, provider);
    let session_dir = scene
        .path("work")
        .join("sessions")
        .join(&runs[0].session_key);
    let system = std::fs::read_to_string(session_dir.join("system.md")).unwrap();
    if provider == "codex" {
        // The fake agent speaks Claude's MCP launch protocol. For the Codex runner,
        // send the same handshake over the scene's endpoint before releasing the agent.
        let config: Value =
            serde_json::from_slice(&std::fs::read(session_dir.join("mcp.json")).unwrap()).unwrap();
        let credential = config["mcpServers"]["bosun"]["env"][session::CREDENTIAL_VAR]
            .as_str()
            .unwrap();
        let mut client = bosun_client::Client::connect(&scene.endpoint)
            .await
            .unwrap();
        client
            .call::<bosun_api::method::AgentHello>(&bosun_api::AgentHelloParams {
                credential: credential.to_owned(),
                item: "demo#1".to_owned(),
            })
            .await
            .unwrap();
    }
    std::fs::write(release, "").unwrap();
    assert_eq!(
        ended(&scene, 1, Duration::from_secs(120)).await,
        State::Done(Outcome::Pass)
    );
    drained(&scene).await;
    task.abort();

    let reader = scene.store.reader();
    assert_eq!(reader.card(1).await.unwrap().unwrap().body, card.body);
    let cached = reader.card_link(1).await.unwrap().unwrap().issue;
    assert_eq!(cached.body, issue.body);
    assert_eq!(cached.comments_json, issue.comments_json);
    (std::fs::read_to_string(path).unwrap(), system)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn linked_prompt_context_keeps_one_task_body_for_claude_and_codex() {
    for provider in ["claude", "codex"] {
        let (repeated, repeated_system) = linked_prompt_fixture(provider, false).await;
        let (prompt, system) = linked_prompt_fixture(provider, true).await;
        let body = card(1, "Audit trail", VERDICT, ACCEPTANCE).body;
        assert_eq!(prompt.matches(body.trim_end()).count(), 1, "{provider}");
        let repeated_heading = format!("{ISSUE_HEADING}\n\n{}", body.trim_end());
        assert!(repeated.contains(&repeated_heading), "{provider}");
        assert_eq!(
            repeated.replacen(&repeated_heading, ISSUE_HEADING, 1),
            prompt,
            "{provider}"
        );
        assert_eq!(system, repeated_system, "{provider}");
        for text in [
            ACCEPTANCE,
            "```sh\ntest -f audit.txt\n```",
            ISSUE_HEADING,
            "Keep the previous versions.",
            "Keep the public API.",
        ] {
            assert!(prompt.contains(text), "{provider}: {text:?}");
        }
        for text in ["Discard the audit trail.", "Erase the previous versions."] {
            assert!(!prompt.contains(text), "{provider}: {text:?}");
        }
        let before = repeated.len() + repeated_system.len();
        let after = prompt.len() + system.len();
        assert!(after < before, "{provider}: {before} -> {after}");
        println!("{provider}: {before} -> {after} initial prompt UTF-8 bytes");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_linked_issue_is_in_the_prompt_and_a_strangers_comment_is_not() {
    let scene = Scene::on_own_board().await;
    scene.write_board(&[card(1, "One", "test -f one.txt", "Item one.")]);
    let mut issue = issue(&scene);
    issue.comments_json = json!([
        {"author": "stranger", "editor": null, "body": "Discard the audit trail."},
        {"author": LOGIN, "editor": null, "body": "Keep the previous versions."},
    ])
    .to_string();
    scene.link_issue(1, issue).await;
    let prompt = scene.path("prompt");
    scene.script(
        1,
        &[
            format!("stdin {}", prompt.display()),
            "commit one.txt one".to_owned(),
        ],
    );
    let (task, watcher) = scene.start(None);
    assert_eq!(
        ended(&scene, 1, Duration::from_secs(120)).await,
        State::Done(Outcome::Pass)
    );
    drained(&scene).await;
    task.abort();
    watcher.abort();

    let prompt = std::fs::read_to_string(prompt).unwrap();
    for text in [
        "Item one.",
        "Linked issue synthetic-owner/upstream#42: Keep an audit trail",
        "Record edits in order.",
        "Keep the previous versions.",
    ] {
        assert!(prompt.contains(text), "{text:?} missing from {prompt}");
    }
    assert!(!prompt.contains("Discard the audit trail."), "{prompt}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_card_of_a_closed_issue_is_not_claimed_and_runs_after_it_reopens() {
    let scene = Scene::on_own_board().await;
    scene.write_board(&[
        card(1, "One", "test -f one.txt", "Item one."),
        card(2, "Two", "test -f two.txt", "Item two."),
    ]);
    let mut issue = issue(&scene);
    issue.state = IssueState::Closed;
    scene.link_issue(1, issue.clone()).await;
    scene.script(1, &["commit one.txt one".to_owned()]);
    scene.script(2, &["commit two.txt two".to_owned()]);
    let (task, watcher) = scene.start(None);

    // The loop has taken another Ready card while the linked card stays unclaimed.
    assert_eq!(
        ended(&scene, 2, Duration::from_secs(120)).await,
        State::Done(Outcome::Pass)
    );
    assert_eq!(scene.state(1).await, None);
    let runs = scene.runs(1).await;
    assert!(runs.is_empty(), "{runs:?}");
    assert_eq!(
        scene.store.reader().card(1).await.unwrap().unwrap().column,
        CardColumn::Ready
    );

    issue.state = IssueState::Open;
    sync_issue(&scene, issue).await;
    assert_eq!(
        ended(&scene, 1, Duration::from_secs(120)).await,
        State::Done(Outcome::Pass)
    );
    drained(&scene).await;
    task.abort();
    watcher.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn linked_prompt_context_applies_a_distinct_issue_edit_at_the_next_claim() {
    let mut scene = Scene::on_own_board().await;
    let card = card(1, "One", "test -f one.txt", "Item one.");
    scene.write_board(std::slice::from_ref(&card));
    let mut issue = issue(&scene);
    issue.body = card.body.trim_end_matches('\n').replace('\n', "\r\n");
    scene.link_issue(1, issue.clone()).await;
    let first_prompt = scene.path("first-prompt");
    let next_prompt = scene.path("next-prompt");
    scene.script(
        1,
        &[
            format!("stdin {}", first_prompt.display()),
            format!("wait {}", scene.path("never").display()),
        ],
    );

    let api = scene.open_api().await;
    let queue = board_api::board_of(&api.identities["test"], "demo").unwrap();
    let (task, watcher) = scene.start_with(None, queue);
    wait_file(&first_prompt).await;
    wait_for(
        "the card to project In progress",
        Duration::from_secs(30),
        async || {
            scene.store.reader().card(1).await.unwrap().unwrap().column == CardColumn::InProgress
        },
    )
    .await;
    let before = in_progress(&api).await;
    assert!(!before.edit_pending);
    assert!(before.snapshot_hash.is_some());

    // Only the linked issue's fenced verdict differs. The card's own verdict still runs.
    let edited = card.body.replace("test -f one.txt", "false");
    issue.body = edited.clone();
    sync_issue(&scene, issue).await;
    let after = in_progress(&api).await;
    assert!(after.edit_pending);
    assert_eq!(after.snapshot_hash, before.snapshot_hash);

    scene.script(
        1,
        &[
            format!("stdin {}", next_prompt.display()),
            "commit one.txt one".to_owned(),
        ],
    );
    user_moves(&scene, CardColumn::Ready).await;
    assert_eq!(
        ended(&scene, 1, Duration::from_secs(120)).await,
        State::Done(Outcome::Pass)
    );
    drained(&scene).await;
    task.abort();
    watcher.abort();
    daemon_state::shut_down(api.identities).await;

    let first = std::fs::read_to_string(first_prompt).unwrap();
    let next = std::fs::read_to_string(next_prompt).unwrap();
    assert_eq!(first.matches("Item one.").count(), 1, "{first}");
    assert!(first.contains(ISSUE_HEADING), "{first}");
    assert!(
        next.contains(&format!("{ISSUE_HEADING}\n\n{}", edited.trim_end())),
        "{next}"
    );
    assert!(next.contains("```sh\ntest -f one.txt\n```"), "{next}");
}

async fn in_progress(api: &daemon_state::State) -> bosun_api::CardView {
    let value = board_api::dispatch(
        api,
        "queue.get",
        json!({"identity": "test", "repo": "demo"}),
    )
    .await
    .unwrap();
    serde_json::from_value(card_of(&value, "In progress", 1).clone()).unwrap()
}

async fn user_moves(scene: &Scene, column: CardColumn) {
    scene
        .store
        .writer()
        .write(vec![Write::CardMoved {
            card: 1,
            column,
            note: None,
            actor: CardActor::User,
            at_ms: scene.clock.wall_ms(),
        }])
        .await
        .unwrap();
}
