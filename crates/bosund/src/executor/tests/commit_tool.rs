//! The `commit` tool of `bosun-mcp` (#299): a session whose agent cannot commit itself (a Codex
//! sandbox refuses the linked worktree's gitdir) commits through `agent.commit`, and the
//! daemon commits for it in the attempt's checkout under the session's own environment.
//!
//! The scenes give the fake agent's `bosun-mcp` `--commit-tool` through the scene's
//! `commit_tool` (the daemon's [`Options::commit_tool`]), for the provider the cards run under.
//! Before the tool's result is checked the scripts make no git call of their own; the refused
//! commits' scenes then commit what their verdict needs themselves, so the item ends.

use bosun_store::AgentCallKind;
use serde_json::Value;

use super::*;

/// How long one item of these scenes may take.
const LIMIT: Duration = Duration::from_secs(120);

fn item(card: u64) -> ItemId {
    ItemId::new(format!("demo#{card}"))
}

/// A scene whose sessions' `bosun-mcp` offers `commit`.
async fn scene(worktrees: bool) -> Scene {
    let mut scene = if worktrees {
        Scene::with_worktrees(None).await
    } else {
        Scene::new().await
    };
    scene.commit_tool = vec![crate::executor::provider::DEFAULT_PROVIDER.to_owned()];
    scene
}

/// The text of the tool result the fake agent wrote to `path`, and whether it is an error.
fn result_of(path: &Path) -> (String, bool) {
    let text = std::fs::read_to_string(path).unwrap();
    let result: Value = serde_json::from_str(&text).unwrap();
    (
        result["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        result["isError"] == Value::Bool(true),
    )
}

/// The `commit` calls of `card`'s item, as stored.
async fn commits(scene: &Scene, card: u64) -> Vec<bosun_store::AgentCallRow> {
    scene
        .store
        .reader()
        .agent_calls(&item(card))
        .await
        .unwrap()
        .into_iter()
        .filter(|c| matches!(c.kind, AgentCallKind::Commit { .. }))
        .collect()
}

/// In worktree mode the session writes `a.txt` and calls `commit`, making no git call itself:
/// the daemon commits it in the item's worktree with the attempt's `Item:`, `Run:` and
/// `Session:`, the verdict (which sees only what was committed) passes and the item is Done.
/// The call is a stored `commit` row with the commit it made
/// (`mutant_agent_commit_without_hooks` commits without the trailer values: no trailer).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_commit_through_the_tool_carries_the_trailers_and_passes_the_verdict() {
    let scene = scene(true).await;
    let result = scene.path("result.json");
    scene.write_board(&[card(
        1,
        "Through the tool",
        "grep -q from-the-agent a.txt",
        "Item one.",
    )]);
    scene.script(
        1,
        &[
            "write a.txt from-the-agent".to_owned(),
            format!(
                r#"mcp-result bosun commit {} {{"message": "Add a.txt through the tool\n\nThe daemon commits it."}}"#,
                result.display()
            ),
        ],
    );
    let (task, watcher) = scene.start(None);
    let state = ended(&scene, 1, LIMIT).await;
    task.abort();
    watcher.abort();

    let (said, is_error) = result_of(&result);
    assert!(!is_error, "{said}");
    assert!(matches!(state, State::Done(_)), "{state:?}");
    let calls = commits(&scene, 1).await;
    assert_eq!(calls.len(), 1, "{calls:?}");
    let AgentCallKind::Commit { sha: Some(sha) } = &calls[0].kind else {
        panic!("no commit made: {calls:?}");
    };
    assert!(said.contains(sha.as_str()), "{said}");
    assert_eq!(
        calls[0].body,
        "Add a.txt through the tool\n\nThe daemon commits it."
    );
    assert!(!calls[0].refused);

    // The commit, landed in the user's checkout, is the session's: its trailers are the
    // attempt's.
    let runs = scene.runs(1).await;
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(
        scene.git(&["log", "-1", "--format=%s", sha]),
        "Add a.txt through the tool"
    );
    assert_eq!(trailer(&scene, sha, "Item"), ["demo#1"]);
    assert_eq!(trailer(&scene, sha, "Run"), ["a1s1"]);
    assert_eq!(
        trailer(&scene, sha, "Session"),
        [runs[0].session_key.clone()]
    );
}

/// The session changes `ok.txt` and the protected `docs/frozen/a.md` and calls `commit`: the
/// tool's result is an error naming the protected path; HEAD is unchanged and nothing is left
/// staged (`mutant_agent_commit_protected` skips the check: it commits).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_commit_of_a_protected_path_is_refused_and_nothing_is_committed() {
    let scene = scene(false).await;
    let result = scene.path("result.json");
    scene.write_board(&[card(1, "Protected", "test -f done.txt", "Item one.")]);
    scene.script(
        1,
        &[
            "write ok.txt fine".to_owned(),
            "write docs/frozen/a.md frozen".to_owned(),
            format!(
                r#"mcp-result bosun commit {} {{"message": "Change a frozen file"}}"#,
                result.display()
            ),
            format!("write {} x", scene.path("flag").display()),
            format!("wait {}", scene.path("release").display()),
            // The item ends: the session drops its changes and commits what the verdict needs.
            "git clean -f -d -q".to_owned(),
            "commit done.txt done".to_owned(),
        ],
    );
    let head = scene.git(&["rev-parse", "HEAD"]);
    let (task, watcher) = scene.start(None);
    wait_file(&scene.path("flag")).await;

    let (said, is_error) = result_of(&result);
    assert!(is_error, "{said}");
    assert!(said.contains("docs/frozen/a.md"), "{said}");
    assert!(!said.contains("ok.txt"), "{said}");
    assert_eq!(scene.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(scene.git(&["diff", "--cached", "--name-only"]), "");
    let calls = commits(&scene, 1).await;
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].kind, AgentCallKind::Commit { sha: None });

    std::fs::write(scene.path("release"), "x").unwrap();
    ended(&scene, 1, LIMIT).await;
    task.abort();
    watcher.abort();
}

/// The session calls `commit` with nothing changed: the tool's result is an error that says
/// there is nothing to commit, and HEAD is unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_commit_with_nothing_staged_is_an_error() {
    let scene = scene(false).await;
    let result = scene.path("result.json");
    scene.write_board(&[card(1, "Nothing", "test -f done.txt", "Item one.")]);
    scene.script(
        1,
        &[
            format!(
                r#"mcp-result bosun commit {} {{"message": "Nothing at all"}}"#,
                result.display()
            ),
            format!("write {} x", scene.path("flag").display()),
            format!("wait {}", scene.path("release").display()),
            "commit done.txt done".to_owned(),
        ],
    );
    let head = scene.git(&["rev-parse", "HEAD"]);
    let (task, watcher) = scene.start(None);
    wait_file(&scene.path("flag")).await;

    let (said, is_error) = result_of(&result);
    assert!(is_error, "{said}");
    assert!(said.contains("nothing to commit"), "{said}");
    assert_eq!(scene.git(&["rev-parse", "HEAD"]), head);
    let calls = commits(&scene, 1).await;
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].kind, AgentCallKind::Commit { sha: None });

    std::fs::write(scene.path("release"), "x").unwrap();
    ended(&scene, 1, LIMIT).await;
    task.abort();
    watcher.abort();
}
