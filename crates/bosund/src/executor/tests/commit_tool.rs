//! The `commit` tool of `bosun-mcp` (#299): a session whose agent cannot commit itself (a Codex
//! sandbox refuses the linked worktree's gitdir) commits through `agent.commit`, and the
//! daemon commits for it in the item's worktree under the session's own environment.
//!
//! The scenes give the fake agent's `bosun-mcp` `--commit-tool` through the scene's
//! `commit_tool` (the daemon's [`Options::commit_tool`]), for the provider the cards run under.
//! The scripts leave the attempt's commit to the tool until its result is checked. After a
//! refusal, some scripts commit what their verdict needs themselves, so the item ends. The
//! scenes whose repository has a configuration of its own make the daemon's clone before the
//! daemon starts ([`clone_ahead`]): in worktree mode the repository's configuration is the
//! clone's.

use bosun_store::AgentCallKind;
use serde_json::Value;

use super::providers::{REPORTED, init_line, with_codex};
use super::recovery::{Spawned, api_of, end_agent, kill_under_shim, reattached};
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

/// The worktree of `card`'s item (the item id with `#` as `-`, under the scene's root).
fn worktree_of(scene: &Scene, card: u64) -> PathBuf {
    scene.worktree_root().join(format!("demo-{card}"))
}

/// The daemon's clone, made as the daemon makes it (bare, of the user's checkout) before the
/// scene starts, so that a scene can give the repository a configuration of its own; the
/// daemon checks it and uses it.
fn clone_ahead(scene: &Scene) -> PathBuf {
    let root = scene.worktree_root();
    std::fs::create_dir_all(&root).unwrap();
    let user = scene.repo.to_string_lossy().into_owned();
    git_in(
        scene,
        &root,
        &["clone", "--bare", "--quiet", "--", &user, workspace::CLONE],
    );
    root.join(workspace::CLONE)
}

/// A shell script at `path` that appends its name to `marker` and passes its input through:
/// a filter, a hook or a signing program that leaves a trace when it runs.
fn marker_script(path: &Path, marker: &Path) {
    let script = format!(
        "#!/bin/sh\necho \"$0\" >> '{}'\ncat\nexit 0\n",
        sh_path(marker)
    );
    std::fs::write(path, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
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

/// The sha of the one commit the tool made for `card`, per the stored call.
async fn made(scene: &Scene, card: u64) -> String {
    let calls = commits(scene, card).await;
    assert_eq!(calls.len(), 1, "{calls:?}");
    let AgentCallKind::Commit { sha: Some(sha) } = &calls[0].kind else {
        panic!("no commit made: {calls:?}");
    };
    sha.clone()
}

/// The values of trailer `key` of commit `sha` in the repository at `dir`.
fn trailer_in(scene: &Scene, dir: &Path, sha: &str, key: &str) -> Vec<String> {
    let format = format!("--format=%(trailers:key={key},valueonly)");
    git_in(scene, dir, &["log", "-1", &format, sha])
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.trim().to_owned())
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
    assert_eq!(
        scene.git(&["log", "-1", "--format=%b", sha]).lines().next(),
        Some("The daemon commits it.")
    );
    assert_eq!(trailer(&scene, sha, "Item"), ["demo#1"]);
    assert_eq!(trailer(&scene, sha, "Run"), ["a1s1"]);
    assert_eq!(
        trailer(&scene, sha, "Session"),
        [runs[0].session_key.clone()]
    );
}

/// The session changes `ok.txt` and the protected `docs/frozen/a.md` and calls `commit`: the
/// tool's result is an error naming the protected path; the worktree's HEAD is unchanged and
/// nothing is left staged (`mutant_agent_commit_protected` skips the check: it commits).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_commit_of_a_protected_path_is_refused_and_nothing_is_committed() {
    let scene = scene(true).await;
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
    let worktree = worktree_of(&scene, 1);
    assert_eq!(git_in(&scene, &worktree, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        git_in(&scene, &worktree, &["diff", "--cached", "--name-only"]),
        ""
    );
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
    let scene = scene(true).await;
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
    let clone = clone_ahead(&scene);
    git_in(&scene, &clone, &["config", "core.hooksPath", ".husky"]);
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
    let sha = made(&scene, 1).await;
    assert_eq!(trailer(&scene, &sha, "Item"), ["demo#1"]);
    assert_eq!(trailer(&scene, &sha, "Run"), ["a1s1"]);
}

/// The repository's configuration (the daemon's clone's) defines the filter driver `x`, whose
/// `clean` is a script that writes a marker outside the checkout; the session writes
/// `* filter=x` to `.gitattributes` and `a.txt`, and calls `commit`. The commit is made, with
/// both files as the working files are (unfiltered), and the driver never ran (#311;
/// `mutant_agent_commit_runs_filters` stages with the drivers on: `git add` runs the script).
/// The marker is read when the tool has answered, before anything else of the daemon's touches
/// the worktree.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_filter_driver_is_not_run_by_the_commit_tool() {
    let scene = scene(true).await;
    let marker = scene.path("filter-ran");
    let script = scene.path("clean.sh");
    marker_script(&script, &marker);
    let clone = clone_ahead(&scene);
    let driver = format!("'{}'", sh_path(&script));
    git_in(&scene, &clone, &["config", "filter.x.clean", &driver]);
    git_in(&scene, &clone, &["config", "filter.x.required", "true"]);

    let result = scene.path("result.json");
    scene.write_board(&[card(1, "Filtered", "test -f a.txt", "Item one.")]);
    scene.script(
        1,
        &[
            "write .gitattributes * filter=x".to_owned(),
            "write a.txt from-the-agent".to_owned(),
            format!(
                r#"mcp-result bosun commit {} {{"message": "Add a.txt through a filter"}}"#,
                result.display()
            ),
            format!("write {} x", scene.path("flag").display()),
            format!("wait {}", scene.path("release").display()),
        ],
    );
    let (task, watcher) = scene.start(None);
    wait_file(&scene.path("flag")).await;

    let (said, is_error) = result_of(&result);
    let ran = std::fs::read_to_string(&marker).unwrap_or_default();
    assert!(!marker.exists(), "the filter driver ran: {ran}");
    assert!(!is_error, "{said}");
    let sha = made(&scene, 1).await;
    let worktree = worktree_of(&scene, 1);
    assert_eq!(
        git_in(&scene, &worktree, &["show", &format!("{sha}:a.txt")]),
        "from-the-agent"
    );
    assert_eq!(
        git_in(
            &scene,
            &worktree,
            &["show", &format!("{sha}:.gitattributes")]
        ),
        "* filter=x"
    );

    std::fs::write(scene.path("release"), "x").unwrap();
    task.abort();
    watcher.abort();
}

/// Staging never enters the agent's nested repository, and the refusal leaves the index
/// alone. A second call after the nested repository is removed can commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_nested_repository_is_refused_by_the_commit_tool() {
    let scene = scene(true).await;
    let worktree = worktree_of(&scene, 1);
    let marker = scene.path("nested-filter-ran");
    let first = scene.path("first.json");
    let second = scene.path("second.json");
    let started = scene.path("started");
    let try_commit = scene.path("try-commit");
    let inspected = scene.path("inspected");
    let retry = scene.path("retry");
    let clone = clone_ahead(&scene);
    std::fs::write(clone.join("info/exclude"), "ignored/\n").unwrap();
    let base = scene.git(&["rev-parse", "HEAD"]);
    scene.write_board(&[card(1, "Nested repo", "test -f a.txt", "Item one.")]);
    scene.script(
        1,
        &[
            "git init -q sub".to_owned(),
            "git -C sub commit -qm Nested --allow-empty".to_owned(),
            "git -C sub config filter.y.clean ./clean.sh".to_owned(),
            "write sub/.gitattributes * filter=y".to_owned(),
            "write sub/nested.txt filtered".to_owned(),
            "git init -q ignored".to_owned(),
            "write a.txt from-the-agent".to_owned(),
            format!("write {} x", started.display()),
            format!("wait {}", try_commit.display()),
            format!(
                r#"mcp-result bosun commit {} {{"message": "Commit with sub present"}}"#,
                first.display()
            ),
            format!("write {} x", inspected.display()),
            format!("wait {}", retry.display()),
            "git clean -q -f -f -- sub".to_owned(),
            format!(
                r#"mcp-result bosun commit {} {{"message": "Commit after removing sub"}}"#,
                second.display()
            ),
            "git clean -q -f -f -d -x -- ignored".to_owned(),
        ],
    );
    let (task, watcher) = scene.start(None);
    wait_file(&started).await;
    marker_script(&worktree.join("sub/clean.sh"), &marker);
    std::fs::write(try_commit, "").unwrap();
    wait_file(&inspected).await;

    let (said, is_error) = result_of(&first);
    let head = git_in(&scene, &worktree, &["rev-parse", "HEAD"]);
    let staged = git_in(&scene, &worktree, &["diff", "--cached", "--name-only"]);
    std::fs::write(retry, "").unwrap();
    assert!(
        is_error && said.contains("nested") && said.contains("sub"),
        "{said}"
    );
    assert_eq!(head, base);
    assert!(staged.is_empty(), "{staged}");
    assert!(!marker.exists());

    let state = ended(&scene, 1, LIMIT).await;
    task.abort();
    watcher.abort();
    let (said, is_error) = result_of(&second);
    assert!(!is_error, "{said}");
    assert_eq!(state, State::Done(Outcome::Pass));
    let calls = commits(&scene, 1).await;
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(calls[0].kind, AgentCallKind::Commit { sha: None });
    assert!(
        matches!(calls[1].kind, AgentCallKind::Commit { sha: Some(_) }),
        "{calls:?}"
    );
}

/// An embedded repository used as a fixture. Its filter driver is inert.
fn nested_fixture(scene: &Scene) -> (PathBuf, String) {
    let fixture = scene.path("nested-fixture");
    std::fs::create_dir(&fixture).unwrap();
    git_in(scene, &fixture, &["init", "-q"]);
    git_in(scene, &fixture, &["config", "filter.probe.clean", ""]);
    std::fs::write(fixture.join(".gitattributes"), "tracked.txt filter=probe\n").unwrap();
    std::fs::write(fixture.join("tracked.txt"), "original\n").unwrap();
    git_in(scene, &fixture, &["add", "-A"]);
    git_in(scene, &fixture, &["commit", "-qm", "Nested fixture"]);
    let head = git_in(scene, &fixture, &["rev-parse", "HEAD"]);
    (fixture, head)
}

fn add_base_gitlink(scene: &Scene, sha: &str) {
    let entry = format!("160000,{sha},sub");
    std::fs::write(
        scene.repo.join(".gitmodules"),
        "[submodule \"sub\"]\n\tpath = sub\n\turl = ./sub\n\tignore = none\n",
    )
    .unwrap();
    scene.git(&["add", ".gitmodules"]);
    scene.git(&["update-index", "--add", "--cacheinfo", &entry]);
    scene.git(&["commit", "-qm", "Add a base gitlink"]);
}

fn open_dirty_fixture(fixture: &Path, worktree: &Path) {
    let sub = worktree.join("sub");
    if sub.is_dir() {
        std::fs::remove_dir(&sub).unwrap();
    }
    std::fs::rename(fixture, &sub).unwrap();
    std::fs::write(sub.join("tracked.txt"), "a different length\n").unwrap();
}

fn git_trace(dir: &Path) -> Vec<Vec<Value>> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|file| {
            std::fs::read_to_string(file.unwrap().path())
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        })
        .collect()
}

fn assert_no_nested_git(trace: &[Vec<Value>], expected_command: &str) {
    let mut saw_command = false;
    for events in trace {
        let mut command = &Value::Null;
        for event in events {
            if event["event"] == "start" {
                command = &event["argv"];
            }
            saw_command |= event["event"] == "cmd_name" && event["name"] == expected_command;
            assert!(
                event["event"] != "child_start"
                    || (event["child_class"] != "submodule" && event["cd"] != "sub"),
                "Git traversed the nested checkout: {command} emitted {event}"
            );
        }
    }
    assert!(
        saw_command,
        "the trace did not record git {expected_command}"
    );
}

/// The repository appears after the preflight but before add. The staged mode must be checked
/// independently of the cached diff, which ignores submodules.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_gitlink_staged_by_a_race_is_unstaged_and_refused() {
    let scene = scene(true).await;
    let (fixture, _) = nested_fixture(&scene);
    let worktree = worktree_of(&scene, 1);
    let sub = worktree.join("sub");
    crate::agent::seam::before_add(&worktree, move || {
        std::fs::rename(fixture, sub).unwrap();
    });
    let base = scene.git(&["rev-parse", "HEAD"]);
    let result = scene.path("result.json");
    let inspected = scene.path("inspected");
    let release = scene.path("release");
    scene.write_board(&[card(1, "Raced add", "test -f a.txt", "Item one.")]);
    scene.script(
        1,
        &[
            "write a.txt from-the-agent".to_owned(),
            format!(
                r#"mcp-result bosun commit {} {{"message": "Add a.txt"}}"#,
                result.display()
            ),
            format!("write {} x", inspected.display()),
            format!("wait {}", release.display()),
            "git clean -q -f -f -- sub".to_owned(),
            "commit a.txt Finish the card".to_owned(),
        ],
    );
    let (task, watcher) = scene.start(None);
    wait_file(&inspected).await;
    let (said, is_error) = result_of(&result);
    let index = git_in(&scene, &worktree, &["ls-files", "--stage", "--", "sub"]);
    let head = git_in(&scene, &worktree, &["rev-parse", "HEAD"]);
    std::fs::write(release, "").unwrap();
    assert!(
        is_error && said.contains("gitlink") && said.contains("sub"),
        "{said}"
    );
    assert!(index.is_empty(), "{index}");
    assert_eq!(head, base);
    let state = ended(&scene, 1, LIMIT).await;
    task.abort();
    watcher.abort();
    assert_eq!(state, State::Done(Outcome::Pass));
}

/// Both calls encounter an indexed gitlink, with a tracked file in its checkout modified
/// before the second call. The preflight refuses each call even for a gitlink from HEAD.
/// Git's trace detects traversal when the preflight is disabled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_call_with_a_nested_filter_runs_nothing() {
    let scene = scene(true).await;
    let (fixture, nested_head) = nested_fixture(&scene);
    add_base_gitlink(&scene, &nested_head);
    let base = scene.git(&["rev-parse", "HEAD"]);
    let worktree = worktree_of(&scene, 1);
    let first = scene.path("first.json");
    let second = scene.path("second.json");
    let inspected = scene.path("inspected");
    let retry = scene.path("retry");
    let release = scene.path("release");
    let trace = scene.path("git-trace");
    std::fs::create_dir(&trace).unwrap();
    scene.git(&[
        "config",
        "--global",
        "trace2.eventTarget",
        trace.to_str().unwrap(),
    ]);
    scene.write_board(&[card(1, "With a gitlink", "test -f a.txt", "Item one.")]);
    scene.script(
        1,
        &[
            "write a.txt from-the-agent".to_owned(),
            format!(
                r#"mcp-result bosun commit {} {{"message": "First call"}}"#,
                first.display()
            ),
            format!("wait {}", retry.display()),
            "write b.txt from-the-agent".to_owned(),
            format!(
                r#"mcp-result bosun commit {} {{"message": "Second call"}}"#,
                second.display()
            ),
            format!("write {} x", inspected.display()),
            format!("wait {}", release.display()),
            "commit a.txt Finish the card".to_owned(),
        ],
    );
    let (task, watcher) = scene.start(None);
    wait_file(&first).await;
    open_dirty_fixture(&fixture, &worktree);
    std::fs::write(retry, "").unwrap();
    wait_file(&inspected).await;
    let head = git_in(&scene, &worktree, &["rev-parse", "HEAD"]);
    let events = git_trace(&trace);
    std::fs::write(release, "").unwrap();
    assert_no_nested_git(&events, "ls-files");
    for result in [second, first] {
        let (said, is_error) = result_of(&result);
        assert!(
            is_error && said.contains("gitlink") && said.contains("sub"),
            "{said}"
        );
    }
    assert_eq!(head, base);
    let state = ended(&scene, 1, LIMIT).await;
    task.abort();
    watcher.abort();
    assert_eq!(state, State::Done(Outcome::Pass));
}

/// A failed attempt's uncommitted work is snapshotted without starting Git in its dirty
/// nested checkout. Git's event trace can detect traversal with an inert filter fixture.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_set_aside_of_a_failed_attempt_runs_no_nested_filter() {
    let scene = scene(true).await;
    let (fixture, nested_head) = nested_fixture(&scene);
    add_base_gitlink(&scene, &nested_head);
    let worktree = worktree_of(&scene, 1);
    let started = scene.path("started");
    let release = scene.path("release");
    let trace = scene.path("git-trace");
    std::fs::create_dir(&trace).unwrap();
    scene.write_board(&[card(1, "Set aside", "test -f never", "Item one.")]);
    scene.script(
        1,
        &[
            format!("once {} commit a.txt a", sh_path(&scene.path("session-1"))),
            "write left.txt left".to_owned(),
            format!("write {} x", started.display()),
            format!("wait {}", release.display()),
        ],
    );
    let daemon = Spawned::tracing_git(&scene, &trace);
    wait_file(&started).await;
    open_dirty_fixture(&fixture, &worktree);
    std::fs::write(release, "").unwrap();
    let state = ended(&scene, 1, LIMIT).await;
    super::worktrees::closed(&scene, 1).await;
    drop(daemon);

    assert!(matches!(state, State::NeedsYou(_)), "{state:?}");
    let clone = scene.worktree_root().join(workspace::CLONE);
    let aside = git::aside_ref(&item(1));
    assert_eq!(
        git_in(&scene, &clone, &["show", &format!("{aside}:left.txt")]),
        "left"
    );
    assert_no_nested_git(&git_trace(&trace), "add");
}

/// A gitlink already on the base is refused even with no repository at that path on disk.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_gitlink_in_the_base_is_refused_by_the_commit_tool() {
    let scene = scene(true).await;
    let head = scene.git(&["rev-parse", "HEAD"]);
    let entry = format!("160000,{head},base-sub");
    scene.git(&["update-index", "--add", "--cacheinfo", &entry]);
    scene.git(&["commit", "-qm", "Add a base gitlink"]);
    std::fs::create_dir(scene.repo.join("base-sub")).unwrap();
    let base = scene.git(&["rev-parse", "HEAD"]);
    let result = scene.path("result.json");
    let inspected = scene.path("inspected");
    let release = scene.path("release");
    scene.write_board(&[card(1, "With a gitlink", "test -f a.txt", "Item one.")]);
    scene.script(
        1,
        &[
            "write a.txt from-the-agent".to_owned(),
            format!(
                r#"mcp-result bosun commit {} {{"message": "Commit with a base gitlink"}}"#,
                result.display()
            ),
            format!("write {} x", inspected.display()),
            format!("wait {}", release.display()),
            "commit a.txt Commit from the session".to_owned(),
        ],
    );
    let (task, watcher) = scene.start(None);
    wait_file(&inspected).await;
    let (said, is_error) = result_of(&result);
    let worktree = worktree_of(&scene, 1);
    assert_eq!(git_in(&scene, &worktree, &["rev-parse", "HEAD"]), base);
    assert_eq!(
        git_in(&scene, &worktree, &["diff", "--cached", "--name-only"]),
        ""
    );
    std::fs::write(release, "").unwrap();
    assert!(
        is_error && said.contains("gitlink") && said.contains("base-sub"),
        "{said}"
    );
    let state = ended(&scene, 1, LIMIT).await;
    task.abort();
    watcher.abort();
    assert_eq!(state, State::Done(Outcome::Pass));
}

/// A running Codex card is re-attached after the child daemon dies; its existing credential
/// can still commit, with the original run's trailers (`mutant_worktree_admin_not_stored`
/// leaves the re-attached session with no admin directory).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_commit_tool_works_after_a_daemon_restart() {
    let mut scene = Scene::with_worktrees(None).await;
    with_codex(&mut scene, true);
    scene.commit_tool = vec!["codex".to_owned()];
    let mut codex = card(1, "Commit after restart", "test -f a.txt", "Item one.");
    codex.labels = vec!["fast".to_owned()];
    scene.write_board(&[codex]);
    scene.script(
        1,
        &[
            init_line(REPORTED),
            "write a.txt from-the-agent".to_owned(),
            format!("write {} x", scene.path("started").display()),
            format!("wait {}", scene.path("release").display()),
        ],
    );
    let record = kill_under_shim(&scene).await;
    let credential = credential_of_session(&scene.path("work"));
    let (task, watcher) = scene.start(None);
    reattached(&scene).await;
    let api = api_of(&scene);
    let mut conn = crate::api::Connection::default();
    let mut commit = Value::Null;
    wait_for(
        "the session's credential to be admitted",
        LIMIT,
        async || {
            commit = rpc(
                &api,
                &mut conn,
                "agent.commit",
                serde_json::json!({
                    "credential": credential, "item": "demo#1", "message": "Add a.txt after restart"
                }),
            )
            .await;
            error_code(&commit) != Some(bosun_api::rpc::code::RECOVERING.into())
        },
    )
    .await;
    std::fs::write(scene.path("release"), "").unwrap();
    let Some(sha) = commit["result"]["sha"].as_str() else {
        task.abort();
        watcher.abort();
        end_agent(&record);
        panic!("commit refused after re-attach: {commit}");
    };
    let state = ended(&scene, 1, LIMIT).await;
    task.abort();
    watcher.abort();
    end_agent(&record);
    assert_eq!(state, State::Done(Outcome::Pass));
    let runs = scene.runs(1).await;
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].provider, "codex");
    assert_eq!(trailer_in(&scene, &scene.repo, sha, "Item"), ["demo#1"]);
    assert_eq!(trailer_in(&scene, &scene.repo, sha, "Run"), ["a1s1"]);
    assert_eq!(
        trailer_in(&scene, &scene.repo, sha, "Session"),
        [runs[0].session_key.clone()]
    );
}

/// The repository's configuration includes (`include.path`) a file tracked in the checkout
/// that turns on `commit.gpgSign` with a `gpg.program` and defines `trailer.x.cmd`, both a
/// script that writes a marker. The session writes `a.txt` and calls `commit`: the commit is
/// made, unsigned, with the attempt's trailers and no other, and neither script ran: the
/// tool's `-c` overrides win over an included file, and the trailers are added without `git
/// interpret-trailers` (#311; `mutant_agent_commit_runs_config_commands` leaves both to the
/// configuration: the scripts run).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn signing_and_trailer_commands_are_not_run_by_the_commit_tool() {
    let scene = scene(true).await;
    let marker = scene.path("command-ran");
    let script = scene.path("command.sh");
    marker_script(&script, &marker);
    let program = sh_path(&script);
    std::fs::write(
        scene.repo.join("ci.gitconfig"),
        format!(
            "[commit]\n\tgpgSign = true\n[gpg]\n\tprogram = {program}\n\
             [trailer \"x\"]\n\tcmd = {program}\n"
        ),
    )
    .unwrap();
    scene.git(&["add", "ci.gitconfig"]);
    scene.git(&["commit", "-q", "-m", "Add a configuration file"]);
    let clone = clone_ahead(&scene);
    let included = sh_path(&worktree_of(&scene, 1).join("ci.gitconfig"));
    git_in(&scene, &clone, &["config", "include.path", &included]);

    let result = scene.path("result.json");
    scene.write_board(&[card(1, "Configured", "test -f a.txt", "Item one.")]);
    scene.script(
        1,
        &[
            "write a.txt from-the-agent".to_owned(),
            format!(
                r#"mcp-result bosun commit {} {{"message": "Add a.txt with commands configured"}}"#,
                result.display()
            ),
            format!("write {} x", scene.path("flag").display()),
            format!("wait {}", scene.path("release").display()),
        ],
    );
    let (task, watcher) = scene.start(None);
    wait_file(&scene.path("flag")).await;

    let (said, is_error) = result_of(&result);
    let ran = std::fs::read_to_string(&marker).unwrap_or_default();
    assert!(!marker.exists(), "a configured command ran: {ran}");
    assert!(!is_error, "{said}");
    // The include is in effect for the tool's repository.
    let worktree = worktree_of(&scene, 1);
    assert_eq!(
        git_in(&scene, &worktree, &["config", "--get", "commit.gpgSign"]),
        "true"
    );
    let sha = made(&scene, 1).await;
    let runs = scene.runs(1).await;
    assert_eq!(trailer_in(&scene, &worktree, &sha, "Item"), ["demo#1"]);
    assert_eq!(trailer_in(&scene, &worktree, &sha, "Run"), ["a1s1"]);
    assert_eq!(
        trailer_in(&scene, &worktree, &sha, "Session"),
        [runs[0].session_key.clone()]
    );
    assert_eq!(
        trailer_in(&scene, &worktree, &sha, "x"),
        Vec::<String>::new()
    );
    assert_eq!(
        git_in(&scene, &worktree, &["cat-file", "-p", &sha])
            .lines()
            .filter(|l| l.starts_with("gpgsig"))
            .count(),
        0
    );

    std::fs::write(scene.path("release"), "x").unwrap();
    task.abort();
    watcher.abort();
}

/// In worktree mode the session rewrites its worktree's `.git` file to name another
/// repository and calls `commit`: the tool refuses, naming both git directories, and nothing
/// is staged or committed in either repository (#308; `mutant_agent_commit_any_gitdir` does
/// not check: the commit is made, in the item's own repository, which the commands are bound
/// to). The test then puts the `.git` file back, and the session commits what its verdict
/// needs itself.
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

/// A process the session left rewrites the worktree's `.git` file to name another repository
/// right after the tool checked the git directory, before anything is staged: the seam
/// [`crate::agent::seam::after_check`] runs the rewrite there, which no outside timing could
/// hit reliably between two git commands. The commit is still made in the item's own
/// repository, the other one is unchanged: every command after the check runs with the checked
/// `GIT_DIR` and `GIT_WORK_TREE` (#311; `mutant_agent_commit_rediscovers_gitdir` lets them find
/// the repository through `.git`: the other repository gets the commit).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_git_directory_rewritten_after_the_check_is_not_used() {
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

    let worktree = worktree_of(&scene, 1);
    let dot_git = worktree.join(".git");
    let original = Arc::new(std::sync::Mutex::new(None));
    {
        let (dot_git, original) = (dot_git.clone(), original.clone());
        let redirect = format!("gitdir: {}\n", sh_path(&other.join(".git")));
        crate::agent::seam::after_check(&worktree, move || {
            *original.lock().unwrap() = Some(std::fs::read_to_string(&dot_git).unwrap());
            std::fs::write(&dot_git, redirect).unwrap();
        });
    }

    let result = scene.path("result.json");
    scene.write_board(&[card(
        1,
        "Rewritten",
        "grep -q from-the-agent a.txt",
        "Item one.",
    )]);
    scene.script(
        1,
        &[
            "write a.txt from-the-agent".to_owned(),
            format!(
                r#"mcp-result bosun commit {} {{"message": "Add a.txt while .git moves"}}"#,
                result.display()
            ),
            format!("write {} x", scene.path("flag").display()),
            format!("wait {}", scene.path("release").display()),
        ],
    );
    let (task, watcher) = scene.start(None);
    wait_file(&scene.path("flag")).await;

    // The rewrite happened; the other repository is untouched.
    let original = original
        .lock()
        .unwrap()
        .take()
        .expect("the seam ran after the check");
    let (said, is_error) = result_of(&result);
    assert_eq!(git_in(&scene, &other, &["rev-parse", "HEAD"]), other_head);
    assert_eq!(git_in(&scene, &other, &["status", "--porcelain"]), "");
    assert!(!is_error, "{said}");
    // The worktree's `.git` back as git wrote it: the commit is the item's.
    std::fs::write(&dot_git, original).unwrap();
    let sha = made(&scene, 1).await;
    assert_eq!(git_in(&scene, &worktree, &["rev-parse", "HEAD"]), sha);
    assert_eq!(
        git_in(&scene, &worktree, &["show", &format!("{sha}:a.txt")]),
        "from-the-agent"
    );

    std::fs::write(scene.path("release"), "x").unwrap();
    let state = ended(&scene, 1, LIMIT).await;
    task.abort();
    watcher.abort();
    assert!(matches!(state, State::Done(_)), "{state:?}");
}

/// Without worktree mode the session runs in the repository's own checkout: the tool refuses,
/// naming it, and nothing is staged or committed there (#311). The session then commits what
/// its verdict needs itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_commit_tool_refuses_a_session_without_a_worktree() {
    let scene = scene(false).await;
    let result = scene.path("result.json");
    scene.write_board(&[card(1, "No worktree", "test -f done.txt", "Item one.")]);
    scene.script(
        1,
        &[
            "write a.txt from-the-agent".to_owned(),
            format!(
                r#"mcp-result bosun commit {} {{"message": "Add a.txt in the checkout"}}"#,
                result.display()
            ),
            format!("write {} x", scene.path("flag").display()),
            format!("wait {}", scene.path("release").display()),
            "git clean -f -d -q".to_owned(),
            "commit done.txt done".to_owned(),
        ],
    );
    let head = scene.git(&["rev-parse", "HEAD"]);
    let (task, watcher) = scene.start(None);
    wait_file(&scene.path("flag")).await;

    let (said, is_error) = result_of(&result);
    assert!(is_error, "{said}");
    assert!(said.contains("refused"), "{said}");
    assert!(said.contains("no worktree"), "{said}");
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
/// there is nothing to commit, and the worktree's HEAD is unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_commit_with_nothing_staged_is_an_error() {
    let scene = scene(true).await;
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
    assert_eq!(
        git_in(&scene, &worktree_of(&scene, 1), &["rev-parse", "HEAD"]),
        head
    );
    let calls = commits(&scene, 1).await;
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].kind, AgentCallKind::Commit { sha: None });

    std::fs::write(scene.path("release"), "x").unwrap();
    ended(&scene, 1, LIMIT).await;
    task.abort();
    watcher.abort();
}
