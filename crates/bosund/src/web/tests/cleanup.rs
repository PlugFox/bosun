//! Cleanup over the browser admission checks against synthetic workspaces.

use std::fs;
use std::path::Path;

use bosun_api::{CleanupEntry, CleanupInventory, CleanupReason};
use bosun_store::WorktreeKind;

use super::write::{browser_headers, browser_rpc, sign_in};
use super::*;
use crate::executor::workspace::cleanup::tests::Fixture;

const INVENTORY: &str = method::CleanupInventory::NAME;
const APPLY: &str = method::CleanupApply::NAME;
const FIXTURE_ID: &str = "0123456789abcdef0123456789abcdef.0123456789abcdef0123456789abcdef";

async fn inventory(addr: SocketAddr, token: &str, repo: &str) -> CleanupInventory {
    let reply = browser_rpc(
        addr,
        &auth(addr, token),
        INVENTORY,
        json!({
            "identity": "a", "repo": repo,
        }),
    )
    .await;
    assert!(reply.get("error").is_none(), "{reply}");
    serde_json::from_value(reply["result"].clone()).unwrap()
}

fn entry<'a>(inventory: &'a CleanupInventory, path: &Path) -> &'a CleanupEntry {
    inventory
        .entries
        .iter()
        .find(|entry| Path::new(&entry.path) == path)
        .unwrap_or_else(|| panic!("missing {} in {inventory:#?}", path.display()))
}

async fn writer(addr: SocketAddr, token: &str) -> String {
    format!(
        "{}Cookie: {}\r\n",
        browser_headers(addr, token),
        sign_in(addr, token).await
    )
}

fn selected(repo: &str, candidate_id: &str) -> Value {
    json!({"identity": "a", "repo": repo, "candidate_id": candidate_id, "confirm": true})
}

fn refused(reason: &Value) -> Value {
    json!({"type": "refused", "reason": reason})
}

#[tokio::test]
async fn web_repo_cleanup_inventory_is_scoped_and_reports_supported_removal() {
    let fixture = Fixture::new().await;
    let (_, quarantine) = fixture.add(1, WorktreeKind::Verdict, false).await;
    fixture.quarantine(&quarantine).await;
    let (_, active) = fixture.add(2, WorktreeKind::Item, true).await;
    let (_, dirty) = fixture.add(3, WorktreeKind::Item, false).await;
    let (_, clean) = fixture.add(4, WorktreeKind::Verdict, false).await;
    fs::write(dirty.path.join("extra.txt"), "local work\n").unwrap();
    let other = fixture
        .root
        .with_file_name("more-worktrees")
        .join("private");
    with_server(fixture.world, async |addr, token| {
        let alpha = inventory(addr, token, "alpha").await;
        assert_eq!(alpha.identity, "a");
        assert_eq!(alpha.apply_supported, cfg!(windows));
        assert!(alpha.entries.iter().all(|entry| entry.repo == "alpha"));
        let eligible = entry(&alpha, &quarantine.path);
        assert_eq!(eligible.reason, CleanupReason::EmptyQuarantine);
        assert_eq!(eligible.candidate_id.is_some(), cfg!(windows));
        assert_eq!(eligible.bytes, None);
        for (path, reason) in [
            (&active.path, CleanupReason::Active),
            (&dirty.path, CleanupReason::Dirty),
            (&clean.path, CleanupReason::CleanMerged),
        ] {
            let found = entry(&alpha, path);
            assert_eq!(found.reason, reason);
            assert_eq!(found.protected, reason.protected());
            assert!(found.candidate_id.is_none());
        }

        let gamma = inventory(addr, token, "gamma").await;
        assert!(gamma.entries.iter().all(|entry| entry.repo == "gamma"));
        assert!(entry(&gamma, &other).protected);
        let denied = browser_rpc(
            addr,
            &auth(addr, token),
            INVENTORY,
            json!({
                "identity": "a", "repo": "beta",
            }),
        )
        .await;
        assert_eq!(denied["error"]["code"], code::INVALID_PARAMS);
        assert!(quarantine.path.is_dir());
    })
    .await;
}

#[tokio::test]
async fn web_repo_cleanup_requires_explicit_confirmation() {
    let fixture = Fixture::new().await;
    let (_, quarantine) = fixture.add(1, WorktreeKind::Item, false).await;
    fixture.quarantine(&quarantine).await;
    with_server(fixture.world, async |addr, token| {
        let report = inventory(addr, token, "alpha").await;
        let observed = entry(&report, &quarantine.path).candidate_id.as_deref();
        let headers = writer(addr, token).await;
        for confirm in [None, Some(false)] {
            let mut request = selected("alpha", observed.unwrap_or(FIXTURE_ID));
            if let Some(confirm) = confirm {
                request["confirm"] = json!(confirm);
            } else {
                request.as_object_mut().unwrap().remove("confirm");
            }
            let reply = browser_rpc(addr, &headers, APPLY, request).await;
            assert_eq!(
                reply["result"],
                refused(&json!({"type": "confirmation_required"}))
            );
            assert!(quarantine.path.is_dir());
            assert!(quarantine.path.with_extension("quarantined").is_file());
        }
        if !report.apply_supported {
            let reply = browser_rpc(addr, &headers, APPLY, selected("alpha", FIXTURE_ID)).await;
            assert_eq!(
                reply["result"],
                refused(&json!({"type": "unsupported_platform"}))
            );
            assert!(quarantine.path.is_dir());
        }
    })
    .await;
}

#[tokio::test]
async fn web_repo_cleanup_requires_browser_admission_and_an_opaque_id() {
    let fixture = Fixture::new().await;
    let (_, quarantine) = fixture.add(1, WorktreeKind::Item, false).await;
    fixture.quarantine(&quarantine).await;
    with_server(fixture.world, async |addr, token| {
        let report = inventory(addr, token, "alpha").await;
        let id = entry(&report, &quarantine.path)
            .candidate_id
            .as_deref()
            .unwrap_or(FIXTURE_ID);
        let cookie = sign_in(addr, token).await;
        let headers = format!("{}Cookie: {cookie}\r\n", browser_headers(addr, token));
        let body = call(APPLY, selected("alpha", id));
        for (headers, expected) in [
            (
                format!("Host: {addr}\r\nOrigin: http://{addr}\r\nCookie: {cookie}\r\n"),
                401,
            ),
            (browser_headers(addr, token), 401),
            (format!("{}Cookie: {cookie}\r\n", auth(addr, token)), 403),
            (
                format!(
                    "{}Origin: https://example.invalid\r\nCookie: {cookie}\r\n",
                    auth(addr, token)
                ),
                403,
            ),
        ] {
            status(&post(addr, "/rpc", &headers, &body).await, expected);
        }
        let path = quarantine.path.to_str().unwrap();
        let reply = browser_rpc(addr, &headers, APPLY, selected("alpha", path)).await;
        assert_eq!(
            reply["result"],
            refused(&json!({"type": "candidate_changed"}))
        );
        let mut request = selected("alpha", id);
        request["path"] = json!(path);
        let reply = browser_rpc(addr, &headers, APPLY, request).await;
        assert_eq!(reply["error"]["code"], code::INVALID_PARAMS);
        assert!(quarantine.path.is_dir());
    })
    .await;
}

#[cfg(windows)]
#[tokio::test]
async fn web_repo_cleanup_refuses_a_stale_preview() {
    let fixture = Fixture::new().await;
    let (_, quarantine) = fixture.add(1, WorktreeKind::Item, false).await;
    fixture.quarantine(&quarantine).await;
    let original = fixture.root.with_file_name("original-directory");
    with_server(fixture.world, async |addr, token| {
        let preview = inventory(addr, token, "alpha").await;
        let id = entry(&preview, &quarantine.path)
            .candidate_id
            .as_deref()
            .unwrap();
        // Hold the original directory in place under another name to prevent ID reuse.
        fs::rename(&quarantine.path, &original).unwrap();
        fs::create_dir(&quarantine.path).unwrap();
        let fresh = inventory(addr, token, "alpha").await;
        let replacement = entry(&fresh, &quarantine.path)
            .candidate_id
            .as_deref()
            .unwrap();
        assert_ne!(replacement, id);

        let headers = writer(addr, token).await;
        let reply = browser_rpc(addr, &headers, APPLY, selected("alpha", id)).await;
        assert_eq!(
            reply["result"],
            refused(&json!({"type": "candidate_changed"}))
        );
        assert!(quarantine.path.is_dir());
        assert!(original.is_dir());
        assert_eq!(
            inventory(addr, token, "alpha")
                .await
                .entries
                .iter()
                .find(|entry| Path::new(&entry.path) == quarantine.path)
                .and_then(|entry| entry.candidate_id.as_deref()),
            Some(replacement)
        );
    })
    .await;
}

#[cfg(windows)]
#[tokio::test]
async fn web_repo_cleanup_only_removes_the_confirmed_repository_candidate() {
    let fixture = Fixture::new().await;
    let (_, target) = fixture.add(1, WorktreeKind::Item, false).await;
    let (_, other) = fixture.add(2, WorktreeKind::Verdict, false).await;
    fixture.quarantine(&target).await;
    fixture.quarantine(&other).await;
    with_server(fixture.world, async |addr, token| {
        let preview = inventory(addr, token, "alpha").await;
        let id = entry(&preview, &target.path)
            .candidate_id
            .as_deref()
            .unwrap();
        let other_id = entry(&preview, &other.path)
            .candidate_id
            .as_deref()
            .unwrap();
        let headers = writer(addr, token).await;
        let wrong_repo = browser_rpc(addr, &headers, APPLY, selected("gamma", id)).await;
        assert_eq!(
            wrong_repo["result"],
            refused(&json!({"type": "candidate_changed"}))
        );
        assert!(target.path.is_dir());
        assert!(other.path.is_dir());

        fs::write(other.path.join("keep.txt"), "local work\n").unwrap();
        let changed = browser_rpc(addr, &headers, APPLY, selected("alpha", other_id)).await;
        assert_eq!(
            changed["result"],
            refused(&json!({"type": "protected", "reason": "dirty"}))
        );
        let removed = browser_rpc(addr, &headers, APPLY, selected("alpha", id)).await;
        assert_eq!(
            removed["result"],
            json!({"type": "removed", "recorded": true})
        );
        assert!(!target.path.exists());
        assert!(target.path.with_extension("quarantined").is_file());
        assert_eq!(
            fs::read_to_string(other.path.join("keep.txt")).unwrap(),
            "local work\n"
        );
        let replay = browser_rpc(addr, &headers, APPLY, selected("alpha", id)).await;
        assert_eq!(
            replay["result"],
            refused(&json!({"type": "candidate_changed"}))
        );
    })
    .await;
}
