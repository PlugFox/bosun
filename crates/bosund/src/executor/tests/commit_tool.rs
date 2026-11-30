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

use super::worktrees::git_in;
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

/// The repository's `core.hooksPath` is `.husky`, a directory tracked in the checkout, whose
/// `pre-commit`, `prepare-commit-msg` and `post-commit` write a marker outside the checkout:
/// what a session could plant. The session writes `a.txt` and calls `commit`: the commit is
/// made, with the attempt's trailers, and no hook ran (#308; `mutant_agent_commit_runs_checkout_hooks`
/// keeps the session's hooks on, which chain to `.husky`: the marker is written).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hook_inside_the_checkout_is_not_run_by_the_commit_tool() {
    let scene = scene(false).await;
    let marker = scene.path("hook-ran");
    let husky = scene.repo.join(".husky");
    std::fs::create_dir_all(&husky).unwrap();
    let script = format!(
        "#!/bin/sh\necho \"$0\" >> '{}'\nexit 0\n",
        marker.display().to_string().replace('\\', "/")
    );
    for hook in ["pre-commit", "prepare-commit-msg", "post-commit"] {
        let path = husky.join(hook);
        std::fs::write(&path, &script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    scene.git(&["add", ".husky"]);
    scene.git(&[
        "commit",
        "-q",
        "--no-verify",
        "-m",
        "Add the repository's hooks",
    ]);
    scene.git(&["config", "core.hooksPath", ".husky"]);
    assert!(!marker.exists());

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
                r#"mcp-result bosun commit {} {{"message": "Add a.txt through the tool"}}"#,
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
    let ran = std::fs::read_to_string(&marker).unwrap_or_default();
    assert!(!marker.exists(), "a hook of the checkout ran: {ran}");
    assert!(matches!(state, State::Done(_)), "{state:?}");
    let calls = commits(&scene, 1).await;
    assert_eq!(calls.len(), 1, "{calls:?}");
    let AgentCallKind::Commit { sha: Some(sha) } = &calls[0].kind else {
        panic!("no commit made: {calls:?}");
    };
    assert_eq!(trailer(&scene, sha, "Item"), ["demo#1"]);
    assert_eq!(trailer(&scene, sha, "Run"), ["a1s1"]);
}

/// In worktree mode the session rewrites its worktree's `.git` file to name another
/// repository and calls `commit`: the tool refuses, naming both git directories, and nothing
/// is staged or committed in either repository (#308; `mutant_agent_commit_any_gitdir` does
/// not check: the other repository gets the commit). The test then puts the `.git` file back,
/// and the session commits what its verdict needs itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_redirected_git_directory_is_refused() {
    let scene = scene(true).await;
    let other = scene.path("other-repo");
    std::fs::create_dir_all(&other).unwrap();
    git_in(&scene, &other, &["init", "-q", "-b", "main"]);
    std::fs::write(other.join("o.txt"), "other").unwrap();
    git_in(&scene, &other, &["add", "o.txt"]);
    git_in(
        &scene,
        &other,
        &["commit", "-q", "-m", "Another repository"],
    );
    let other_head = git_in(&scene, &other, &["rev-parse", "HEAD"]);

    let result = scene.path("result.json");
    scene.write_board(&[card(1, "Redirected", "test -f done.txt", "Item one.")]);
    scene.script(
        1,
        &[
            "write a.txt from-the-agent".to_owned(),
            format!(
                "write .git gitdir: {}",
                other.join(".git").display().to_string().replace('\\', "/")
            ),
            format!(
                r#"mcp-result bosun commit {} {{"message": "Commit elsewhere"}}"#,
                result.display()
            ),
            format!("write {} x", scene.path("flag").display()),
            format!("wait {}", scene.path("release").display()),
            "commit done.txt done".to_owned(),
        ],
    );
    let (task, watcher) = scene.start(None);
    wait_file(&scene.path("flag")).await;

    let (said, is_error) = result_of(&result);
    assert!(is_error, "{said}");
    assert!(said.contains("refused"), "{said}");
    assert!(said.contains("other-repo"), "{said}");
    assert!(said.contains("worktrees"), "{said}");
    // The other repository: the same HEAD, nothing staged, nothing changed.
    assert_eq!(git_in(&scene, &other, &["rev-parse", "HEAD"]), other_head);
    assert_eq!(git_in(&scene, &other, &["status", "--porcelain"]), "");
    let calls = commits(&scene, 1).await;
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].kind, AgentCallKind::Commit { sha: None });

    // The worktree's `.git` back as git wrote it: the (bare) clone's administrative directory
    // that names it.
    let admin_root = scene
        .worktree_root()
        .join(workspace::CLONE)
        .join("worktrees");
    let mut restored = None;
    for entry in std::fs::read_dir(&admin_root).unwrap().flatten() {
        let named = std::fs::read_to_string(entry.path().join("gitdir")).unwrap();
        let dot_git = PathBuf::from(named.trim());
        let text = format!(
            "gitdir: {}\n",
            entry.path().display().to_string().replace('\\', "/")
        );
        std::fs::write(&dot_git, text).unwrap();
        restored = dot_git.parent().map(Path::to_path_buf);
    }
    let worktree = restored.expect("the item's worktree");
    // The item's own repository: nothing staged there either.
    assert_eq!(
        git_in(&scene, &worktree, &["diff", "--cached", "--name-only"]),
        ""
    );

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
