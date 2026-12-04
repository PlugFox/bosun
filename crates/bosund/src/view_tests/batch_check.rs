//! Persisted full checks through the narrow read, using only synthetic completions.

use bosun_api::{
    BatchCheckState, BatchCheckStatus, CurrentBatchCheckState, CurrentBatchCheckStatus, Method,
    method,
};
use bosun_git::Git;
use bosun_store::{BatchCheckAttempt, BatchCheckCommit, BatchCheckOutcome, Write, Writer};
use serde_json::{Value, json};

use super::{T0, World, code, state};

const FIRST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SECOND: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const THIRD: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

async fn queue(writer: &Writer, sha: &str, at_ms: i64) -> BatchCheckAttempt {
    writer
        .queue_batch_check("alpha", &BatchCheckCommit::parse(sha).unwrap(), at_ms)
        .await
        .unwrap()
        .unwrap()
}

fn params(identity: &str, repo: &str, commit: &str) -> Value {
    json!({ "identity": identity, "repo": repo, "commit": commit })
}

async fn status(world: &World, commit: &str) -> BatchCheckStatus {
    let value = world
        .ok("status.batch_check", params("a", "alpha", commit))
        .await;
    serde_json::from_value(value).unwrap()
}

pub(crate) fn fixture_commit(git: &Git, subject: &str) -> String {
    git.run(
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            subject,
        ],
        None,
    )
    .unwrap();
    git.run(&["rev-parse", "HEAD"], None)
        .unwrap()
        .trim()
        .to_owned()
}

fn local_repo(world: &World, name: &str) -> Git {
    let git = Git::new(&world.config().repos[name].path);
    git.run(
        &["init", "--quiet", "--template=", "--initial-branch=main"],
        None,
    )
    .unwrap();
    git
}

async fn current(world: &World, identity: &str, repo: &str) -> CurrentBatchCheckStatus {
    let value = world
        .ok(
            method::StatusBatchCheckCurrent::NAME,
            json!({ "identity": identity, "repo": repo }),
        )
        .await;
    serde_json::from_value(value).unwrap()
}

async fn record_pass(writer: &Writer, repo: &str, sha: &str) {
    let commit = BatchCheckCommit::parse(sha).unwrap();
    let attempt = writer
        .queue_batch_check(repo, &commit, T0)
        .await
        .unwrap()
        .unwrap();
    assert!(writer.start_batch_check(&attempt, T0 + 1).await.unwrap());
    assert!(
        writer
            .finish_batch_check(&attempt, T0 + 2, BatchCheckOutcome::Passed, "")
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn shared_current_batch_status_keeps_history_separate_from_the_local_target() {
    let worktrees = tempfile::tempdir().unwrap();
    let world = World::with_repos(
        &format!(
            "[repo.alpha.post_batch]\ncommand = 'synthetic command'\n\
             [repo.alpha.worktree]\nroot = '{}'\n[repo.alpha.landing]\ntarget = 'checked'\n",
            worktrees.path().display(),
        ),
        true,
        &[("alpha", "a")],
    )
    .await;
    let git = local_repo(&world, "alpha");
    let old = fixture_commit(&git, "Passed before the new landing");
    let unchecked = fixture_commit(&git, "Unchecked landing");
    let newer = fixture_commit(&git, "Next landing");
    git.run(&["branch", "checked", &unchecked], None).unwrap();
    let writer = world.state.identities["a"].store.writer();
    record_pass(writer, "alpha", &old).await;
    let passed = status(&world, &old).await.check.unwrap();
    assert_eq!(passed.state, BatchCheckState::Passed);

    let tip = current(&world, "a", "alpha").await;
    assert_eq!(tip.current_commit.as_deref(), Some(unchecked.as_str()));
    assert!(
        tip.check.is_none(),
        "the historical pass belongs to another commit"
    );
    assert_eq!(tip.state, CurrentBatchCheckState::Unchecked);
    assert_eq!(tip.last_attempt.as_ref(), Some(&passed));
    assert_eq!(tip.last_successful_commit.as_deref(), Some(old.as_str()));
    assert!(status(&world, &unchecked).await.check.is_none());

    let path = world.config().repos["alpha"].key.clone();
    writer
        .write(
            [&unchecked, &newer]
                .into_iter()
                .map(|sha| Write::BatchCheckCandidate {
                    repo: "alpha".to_owned(),
                    path: path.clone(),
                    commit: BatchCheckCommit::parse(sha).unwrap(),
                })
                .collect(),
        )
        .await
        .unwrap();
    let (admitted, attempt) = writer
        .admit_batch_check("alpha", &path, T0 + 3)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(admitted.as_str(), newer);
    assert!(writer.start_batch_check(&attempt, T0 + 4).await.unwrap());
    assert!(
        writer
            .finish_batch_check(
                &attempt,
                T0 + 5,
                BatchCheckOutcome::Interrupted,
                "private fixture output",
            )
            .await
            .unwrap()
    );
    let skipped = current(&world, "a", "alpha").await;
    assert_eq!(skipped.state, CurrentBatchCheckState::Skipped);
    assert_eq!(skipped.current_commit.as_deref(), Some(unchecked.as_str()));
    assert!(skipped.check.is_none());
    assert_eq!(
        skipped.last_successful_commit.as_deref(),
        Some(old.as_str())
    );
    let interrupted = skipped.last_attempt.unwrap();
    assert_eq!(interrupted.commit, newer);
    assert_eq!(interrupted.state, BatchCheckState::Interrupted);
    assert_eq!(
        interrupted.diagnostic.as_deref(),
        Some("Full check interrupted")
    );
    assert!(status(&world, &unchecked).await.check.is_none());

    git.run(&["branch", "--force", "checked", &newer], None)
        .unwrap();
    let checked = current(&world, "a", "alpha").await;
    assert_eq!(checked.state, CurrentBatchCheckState::Checked);
    assert_eq!(checked.current_commit.as_deref(), Some(newer.as_str()));
    assert_eq!(checked.check.as_ref(), Some(&interrupted));

    git.run(&["branch", "--delete", "checked"], None).unwrap();
    git.run(&["tag", "refs/heads/checked", &old], None).unwrap();
    let unknown = current(&world, "a", "alpha").await;
    assert_eq!(unknown.state, CurrentBatchCheckState::UnknownTip);
    assert!(unknown.current_commit.is_none());
    assert!(unknown.check.is_none());
    assert_eq!(unknown.last_attempt, Some(interrupted));
    assert_eq!(unknown.last_successful_commit, Some(old));
    world.close().await;
}

#[tokio::test]
async fn shared_current_batch_status_requires_the_selected_repository_and_identity() {
    let world = World::with_repos("", true, &[("alpha", "a"), ("gamma", "a"), ("beta", "b")]).await;
    let mut tips = Vec::new();
    for (identity, repo) in [("a", "alpha"), ("a", "gamma"), ("b", "beta")] {
        let git = local_repo(&world, repo);
        let old = fixture_commit(&git, &format!("{repo} passed"));
        let tip = fixture_commit(&git, &format!("{repo} current"));
        record_pass(world.state.identities[identity].store.writer(), repo, &old).await;
        tips.push((identity, repo, old, tip));
    }
    for (identity, repo, old, tip) in tips {
        let disabled = current(&world, identity, repo).await;
        assert_eq!(disabled.state, CurrentBatchCheckState::Disabled);
        assert_eq!(disabled.current_commit.as_deref(), Some(tip.as_str()));
        assert!(disabled.check.is_none());
        assert_eq!(disabled.last_attempt.unwrap().commit, old);
        assert_eq!(disabled.last_successful_commit, Some(old));
    }
    let method = method::StatusBatchCheckCurrent::NAME;
    for (identity, repo) in [("b", "gamma"), ("a", "beta"), ("a", "")] {
        assert_eq!(
            world
                .refused(method, json!({ "identity": identity, "repo": repo }))
                .await,
            i64::from(code::NOT_FOUND)
        );
    }
    assert_eq!(
        world.refused(method, json!({ "identity": "a" })).await,
        i64::from(code::INVALID_PARAMS)
    );
    world.close().await;
}

/// An older commit's pass stays historical as another commit is queued, running or absent.
/// The first conclusive result of that exact commit survives conflicting publications.
/// The wrong-commit mutant presents the historical pass as the new commit's check.
#[tokio::test]
async fn batch_check_record_lineage_keeps_passes_bound_to_exact_commits() {
    let world = World::new().await;
    let writer = world.state.identities["a"].store.writer();
    let first = BatchCheckCommit::parse(FIRST).unwrap();
    let duplicate = BatchCheckCommit::parse(&FIRST.to_ascii_uppercase()).unwrap();
    let (left, right) = tokio::join!(
        writer.queue_batch_check("alpha", &first, T0),
        writer.queue_batch_check("alpha", &duplicate, T0),
    );
    let (left, right) = (left.unwrap().unwrap(), right.unwrap().unwrap());
    let (started_left, started_right) = tokio::join!(
        writer.start_batch_check(&left, T0 + 1),
        writer.start_batch_check(&right, T0 + 2),
    );
    let started_left = started_left.unwrap();
    assert_ne!(started_left, started_right.unwrap(), "one start must win");
    let attempt = if started_left { left } else { right };
    assert!(
        writer
            .finish_batch_check(&attempt, T0 + 3, BatchCheckOutcome::Passed, "")
            .await
            .unwrap()
    );
    assert!(
        writer
            .queue_batch_check("alpha", &first, T0 + 4)
            .await
            .unwrap()
            .is_none()
    );

    let new = status(&world, SECOND).await;
    assert_eq!(new.commit, SECOND);
    assert!(
        new.check.is_none(),
        "a pass for {FIRST} cannot certify {SECOND}"
    );
    assert_eq!(new.last_successful_commit.as_deref(), Some(FIRST));
    assert_eq!(new.last_attempt.unwrap().commit, FIRST);

    let next = queue(writer, SECOND, T0 + 5).await;
    assert_eq!(
        status(&world, SECOND).await.check.unwrap().state,
        BatchCheckState::Queued
    );
    assert!(
        !writer
            .finish_batch_check(&next, T0 + 6, BatchCheckOutcome::Passed, "")
            .await
            .unwrap()
    );
    assert!(writer.start_batch_check(&next, T0 + 7).await.unwrap());
    let running = status(&world, SECOND).await;
    assert_eq!(
        running.check.as_ref().unwrap().state,
        BatchCheckState::InProgress
    );
    assert_eq!(running.last_attempt, running.check);
    assert_eq!(running.last_successful_commit.as_deref(), Some(FIRST));

    let third = queue(writer, THIRD, T0 + 8).await;
    assert!(writer.start_batch_check(&third, T0 + 9).await.unwrap());
    assert!(
        writer
            .finish_batch_check(&third, T0 + 10, BatchCheckOutcome::Passed, "")
            .await
            .unwrap()
    );
    let failure = BatchCheckOutcome::Failed { exit_code: Some(1) };
    let (pass, fail) = tokio::join!(
        writer.finish_batch_check(&next, T0 + 11, BatchCheckOutcome::Passed, ""),
        writer.finish_batch_check(&next, T0 + 12, failure, ""),
    );
    let failed = fail.unwrap();
    assert_ne!(pass.unwrap(), failed, "one completion must win");
    let after = status(&world, SECOND).await;
    let check = after.check.unwrap();
    let (state, ended) = if failed {
        (BatchCheckState::Failed, 12)
    } else {
        (BatchCheckState::Passed, 11)
    };
    assert_eq!((check.state, check.ended_ms), (state, Some(T0 + ended)));
    assert_eq!(after.last_attempt.unwrap().commit, THIRD);
    assert_eq!(after.last_successful_commit.as_deref(), Some(THIRD));
    assert!(
        !writer
            .finish_batch_check(&attempt, T0 + 13, failure, "")
            .await
            .unwrap()
    );
    assert_eq!(
        status(&world, FIRST).await.check.unwrap().ended_ms,
        Some(T0 + 3)
    );
    world.close().await;
}

/// A daemon restart interrupts both forms of unpublished work, preserves the prior pass,
/// and fences off old workers when the interrupted commit is retried.
#[tokio::test]
async fn batch_check_record_restart_recovers_unpublished_records() {
    let mut world = World::new().await;
    let writer = world.state.identities["a"].store.writer();
    let passed = queue(writer, FIRST, T0).await;
    assert!(writer.start_batch_check(&passed, T0 + 1).await.unwrap());
    assert!(
        writer
            .finish_batch_check(&passed, T0 + 2, BatchCheckOutcome::Passed, "")
            .await
            .unwrap()
    );
    let running = queue(writer, SECOND, T0 + 3).await;
    assert!(writer.start_batch_check(&running, T0 + 4).await.unwrap());
    let queued = queue(writer, THIRD, T0 + 5).await;

    let config = world.config();
    state::shut_down(std::mem::take(&mut world.state.identities)).await;
    world.state.identities = state::open(&config, "restart", crate::events::Options::default())
        .await
        .map_err(|(_, error)| error)
        .unwrap();

    let attempt = status(&world, SECOND).await;
    let check = attempt.check.unwrap();
    assert_eq!(check.state, BatchCheckState::Interrupted);
    assert_eq!(check.started_ms, Some(T0 + 4));
    assert!(check.ended_ms.unwrap() >= T0 + 4);
    assert_eq!(attempt.last_successful_commit.as_deref(), Some(FIRST));
    let last = attempt.last_attempt.unwrap();
    assert_eq!(last.commit, THIRD);
    assert_eq!(last.state, BatchCheckState::Interrupted);
    assert_eq!(last.started_ms, None);
    assert!(last.ended_ms.unwrap() >= T0 + 5);
    let original = status(&world, FIRST).await.check.unwrap();
    assert_eq!(original.state, BatchCheckState::Passed);
    assert_eq!(original.ended_ms, Some(T0 + 2));

    let writer = world.state.identities["a"].store.writer();
    let retry = queue(writer, SECOND, T0 + 6).await;
    assert!(!writer.start_batch_check(&queued, T0 + 7).await.unwrap());
    assert!(writer.start_batch_check(&retry, T0 + 7).await.unwrap());
    assert!(
        !writer
            .finish_batch_check(&running, T0 + 8, BatchCheckOutcome::Passed, "")
            .await
            .unwrap()
    );
    let failure = BatchCheckOutcome::Failed { exit_code: None };
    assert!(
        writer
            .finish_batch_check(&retry, T0 + 9, failure, "")
            .await
            .unwrap()
    );
    assert!(
        !writer
            .finish_batch_check(&running, T0 + 10, failure, "")
            .await
            .unwrap()
    );
    let retried = status(&world, SECOND).await;
    assert_eq!(
        retried.check.as_ref().unwrap().state,
        BatchCheckState::Failed
    );
    assert_eq!(retried.check.as_ref().unwrap().ended_ms, Some(T0 + 9));
    assert_eq!(retried.last_attempt, retried.check);
    assert_eq!(retried.last_successful_commit.as_deref(), Some(FIRST));
    world.close().await;
}

/// The result projects timing and a bounded diagnostic. Raw output, tokens and checkout paths
/// are absent even when the mutant would copy them into the completion report.
#[tokio::test]
async fn batch_check_record_status_projects_bounded_safe_diagnostics() {
    let world =
        World::with_repos("", false, &[("alpha", "a"), ("beta", "b"), ("gamma", "a")]).await;
    let writer = world.state.identities["a"].store.writer();
    let attempt = queue(writer, FIRST, T0).await;
    assert!(writer.start_batch_check(&attempt, T0 + 1).await.unwrap());
    let raw = format!(
        "raw output: /tmp/fixture C:\\Temp\\fixture Authorization: Bearer synthetic-token\n{}",
        "output".repeat(200)
    );
    let outcome = BatchCheckOutcome::Failed {
        exit_code: Some(101),
    };
    assert!(
        writer
            .finish_batch_check(&attempt, T0 + 80, outcome, &raw)
            .await
            .unwrap()
    );
    let value = world
        .ok("status.batch_check", params("a", "alpha", FIRST))
        .await;
    let response = value.to_string();
    for private in [
        "raw output",
        "/tmp/fixture",
        "fixture",
        "synthetic-token",
        "Authorization",
    ] {
        assert!(
            !response.contains(private),
            "the status exposes {private:?}"
        );
    }
    assert_eq!(
        value["check"]["diagnostic"],
        "Full check exited with code 101"
    );
    assert_eq!(value["check"]["state"], json!({ "type": "failed" }));
    assert_eq!(value["check"]["queued_ms"], T0);
    assert_eq!(value["check"]["started_ms"], T0 + 1);
    assert_eq!(value["check"]["ended_ms"], T0 + 80);
    assert!(value.get("last_successful_commit").is_none());

    assert_eq!(
        world
            .refused("status.batch_check", params("b", "alpha", FIRST))
            .await,
        i64::from(code::NOT_FOUND)
    );
    assert_eq!(
        world
            .refused("status.batch_check", params("missing", "alpha", FIRST))
            .await,
        i64::from(code::UNKNOWN_IDENTITY)
    );
    assert_eq!(
        world
            .refused("status.batch_check", params("a", "alpha", "aaaa"))
            .await,
        i64::from(code::INVALID_PARAMS)
    );
    let empty = json!({ "commit": FIRST });
    for (identity, repo) in [("a", "gamma"), ("b", "beta")] {
        assert_eq!(
            world
                .ok("status.batch_check", params(identity, repo, FIRST))
                .await,
            empty
        );
    }
    let defaulted: BatchCheckStatus = serde_json::from_value(empty).unwrap();
    assert_eq!(
        (
            defaulted.check,
            defaulted.last_attempt,
            defaulted.last_successful_commit
        ),
        (None, None, None)
    );
    world.close().await;
}
