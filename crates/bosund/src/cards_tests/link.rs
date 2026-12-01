//! Link commands through the line handler, with a fake transport for each identity.

use bosun_queue::projects_v2::fake::{FakeComment, FakeGitHub, Fault};
use bosun_store::IssueState;

use super::*;

const REPO: &str = "synthetic-owner/synthetic-repo";
const ISSUE: &str = "synthetic-owner/synthetic-repo#1";
const URL: &str = "https://github.com/synthetic-owner/synthetic-repo/issues/1";

async fn github_world() -> (World, Arc<FakeGitHub>) {
    let mut world = world().await;
    let github = Arc::new(FakeGitHub::new());
    github.issue(REPO, 1, |issue| {
        issue.title = "An example issue".into();
        issue.body = "Synthetic GitHub text".into();
        issue.author = Some("me".into());
        issue.comments = vec![FakeComment::by("me", "Synthetic GitHub comment")];
    });
    world.state.identities.get_mut("a").unwrap().issue_github = Some(github.clone());
    world.state.identities.get_mut("b").unwrap().issue_github = Some(Arc::new(FakeGitHub::new()));
    (world, github)
}

async fn create_linked(world: &World, issue: &str) -> u64 {
    world
        .ok(
            "card.new",
            user(json!({"title": "Follow up", "body": VALID_BODY, "issue": issue})),
        )
        .await["card"]
        .as_u64()
        .unwrap()
}

async fn link(world: &World, card: u64) -> Value {
    world
        .ok(
            "card.link",
            user(json!({"card": card, "issue": URL, "role": "closes"})),
        )
        .await
}

#[tokio::test]
async fn a_card_links_an_issue_and_the_cache_holds_it() {
    let (world, github) = github_world().await;
    let card = new_card(&world, Some("alpha"), VALID_BODY).await;
    assert_eq!(link(&world, card).await["card"], card);
    let stored = store(&world)
        .reader()
        .card_link(card)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.issue.reference.url(), URL);
    assert_eq!(stored.issue.title, "An example issue");
    assert_eq!(stored.issue.body, "Synthetic GitHub text");
    assert_eq!(stored.issue.state, IssueState::Open);
    assert_eq!(stored.issue.author.as_deref(), Some("me"));
    assert_eq!(stored.issue.editor, None);
    assert_eq!(
        serde_json::from_str::<Value>(&stored.issue.comments_json).unwrap(),
        json!([{
            "author": "me", "editor": null, "body": "Synthetic GitHub comment",
            "created_at": "2030-01-01T00:00:00Z",
        }])
    );
    let detail = show(&world, card).await;
    assert_eq!(detail["link"]["role"], "closes");
    assert_eq!(detail["link"]["issue"], URL);
    assert_user_history(&detail, &["created", "linked"]);
    let error = world
        .call("card.link", user(json!({"card": card, "issue": ISSUE})))
        .await
        .unwrap_err();
    assert!(error["message"].as_str().unwrap().contains("unlink first"));
    assert_eq!(github.requests(), ["ReadIssue"]);
    world.close().await;
}

#[tokio::test]
async fn linking_and_syncing_send_no_mutation() {
    let (world, github) = github_world().await;
    let first = create_linked(&world, ISSUE).await;
    let second = new_card(&world, Some("alpha"), VALID_BODY).await;
    link(&world, second).await;
    let sync = world.ok("card.sync", user(json!({}))).await;
    for card in [first, second] {
        world.ok("card.unlink", user(json!({"card": card}))).await;
        let detail = show(&world, card).await;
        assert!(detail["link"].is_null());
        assert_user_history(&detail, &["created", "linked", "unlinked"]);
    }
    assert_eq!(github.requests(), ["ReadIssue", "ReadIssue", "ReadIssue"]);
    assert_eq!(
        sync["issues"],
        json!([{"issue": URL, "status": "unchanged"}])
    );
    assert_eq!(github.issue_now(REPO, 1).comments.len(), 1);
    world.close().await;
}

#[tokio::test]
async fn a_failed_read_links_nothing_and_creates_no_card() {
    let (world, _) = github_world().await;
    let card = new_card(&world, Some("alpha"), VALID_BODY).await;
    let missing = format!("{REPO}#99");
    let link = world
        .call("card.link", user(json!({"card": card, "issue": missing})))
        .await;
    let new = world
        .call(
            "card.new",
            user(json!({"title": "Missing", "body": VALID_BODY, "issue": missing})),
        )
        .await;
    assert_eq!(link.unwrap_err()["code"], code::NOT_FOUND);
    assert_eq!(new.unwrap_err()["code"], code::NOT_FOUND);
    assert!(
        store(&world)
            .reader()
            .card_link(card)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store(&world)
            .reader()
            .cards(None, false)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_user_history(&show(&world, card).await, &["created"]);
    world.close().await;
}

#[tokio::test]
async fn sync_updates_the_cache_and_reports_a_closed_issue() {
    let (world, github) = github_world().await;
    let card = create_linked(&world, ISSUE).await;
    let original = store(&world)
        .reader()
        .card_link(card)
        .await
        .unwrap()
        .unwrap()
        .issue;
    github.issue(REPO, 1, |issue| {
        issue.body = "Revised synthetic text".into();
        issue
            .comments
            .push(FakeComment::by("synthetic-author", "Another comment"));
        issue.closed = true;
    });
    let sync = world.ok("card.sync", user(json!({"card": card}))).await;
    assert_eq!(
        sync["issues"],
        json!([{"issue": URL, "status": "now_closed"}])
    );
    let updated = store(&world)
        .reader()
        .card_link(card)
        .await
        .unwrap()
        .unwrap()
        .issue;
    assert_eq!(updated.state, IssueState::Closed);
    assert_eq!(updated.body, "Revised synthetic text");
    assert!(updated.comments_json.contains("Another comment"));
    assert!(updated.updated_at > original.updated_at);
    assert!(updated.fetched_ms >= original.fetched_ms);
    github.delete_issue(REPO, 1);
    let sync = world.ok("card.sync", user(json!({"card": card}))).await;
    assert_eq!(sync["issues"][0]["status"], "failed");
    assert!(
        sync["issues"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("does not exist")
    );
    assert_eq!(
        store(&world)
            .reader()
            .card_link(card)
            .await
            .unwrap()
            .unwrap()
            .issue,
        updated
    );
    world.close().await;
}

#[tokio::test]
async fn an_issue_of_another_host_is_refused() {
    let (world, github) = github_world().await;
    let card = new_card(&world, Some("alpha"), VALID_BODY).await;
    let issue = URL.replace("github.com", "git.example");
    let error = world
        .call("card.link", user(json!({"card": card, "issue": issue})))
        .await
        .unwrap_err();
    assert_eq!(error["code"], code::INVALID_PARAMS);
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("GitHub host github.com")
    );
    assert_eq!(github.requests(), Vec::<String>::new());
    assert!(
        store(&world)
            .reader()
            .card_link(card)
            .await
            .unwrap()
            .is_none()
    );
    world.close().await;
}

#[tokio::test]
async fn show_counts_the_text_off_the_allowlist_and_does_not_print_it() {
    let (world, github) = github_world().await;
    github.issue(REPO, 1, |issue| {
        issue.editor = Some("synthetic-editor".into());
        issue.comments.extend([
            FakeComment::by("synthetic-author", "Private first comment"),
            FakeComment {
                editor: Some("synthetic-editor".into()),
                ..FakeComment::by("me", "Private edited comment")
            },
            FakeComment {
                body: "Private anonymous comment".into(),
                ..FakeComment::default()
            },
            FakeComment::by("ME", "Allowed comment"),
        ]);
    });
    let card = create_linked(&world, ISSUE).await;
    let detail = show(&world, card).await;
    assert_eq!(detail["link"]["role"], "refs");
    assert_eq!(detail["link"]["state"], "open");
    assert_eq!(detail["link"]["title"], "An example issue");
    assert!(detail["link"]["fetched_ms"].is_i64());
    assert_eq!(detail["link"]["body_off_allowlist"], true);
    assert_eq!(detail["link"]["comments_off_allowlist"], 3);
    let serialized = detail.to_string();
    for hidden in [
        "Synthetic GitHub text",
        "Synthetic GitHub comment",
        "Private",
        "Allowed comment",
    ] {
        assert!(!serialized.contains(hidden), "{serialized}");
    }
    let stored = store(&world)
        .reader()
        .card_link(card)
        .await
        .unwrap()
        .unwrap();
    assert!(
        stored
            .issue
            .comments_json
            .contains("Private edited comment")
    );
    let mut config = world.config();
    config
        .identities
        .get_mut("a")
        .unwrap()
        .author_allowlist
        .extend(["synthetic-author".into(), "synthetic-editor".into()]);
    world.reload(config).await;
    let detail = show(&world, card).await;
    assert_eq!(detail["link"]["body_off_allowlist"], false);
    assert_eq!(detail["link"]["comments_off_allowlist"], 1);
    assert_eq!(github.requests(), ["ReadIssue"]);
    world.close().await;
}

#[tokio::test]
async fn an_issues_cards_are_listed_with_their_progress() {
    let (world, _) = github_world().await;
    let first = create_linked(&world, ISSUE).await;
    let second = new_card(&world, Some("alpha"), VALID_BODY).await;
    link(&world, second).await;
    set_column(&world, second, CardColumn::Done).await;
    let unlinked = new_card(&world, Some("alpha"), VALID_BODY).await;
    let result = world.ok("card.list", json!({"identity": "a", "issue": "https://GITHUB.COM/Synthetic-Owner/Synthetic-Repo/issues/1"})).await;
    assert_eq!(result["type"], "issue");
    assert_eq!(result["done"], 1);
    assert_eq!(result["total"], 2);
    let cards = result["cards"].as_array().unwrap();
    assert_eq!(cards.len(), 2);
    assert_eq!(cards[0]["card"], first);
    assert_eq!(cards[1]["card"], second);
    assert!(cards.iter().all(|card| card["issue"] == URL));
    let all = world.ok("card.list", json!({"identity": "a"})).await;
    let all = all.as_array().unwrap();
    assert_eq!(all.len(), 3);
    assert!(
        all.iter()
            .any(|card| card["card"] == unlinked && card["issue"].is_null())
    );
    world.close().await;
}

#[tokio::test]
async fn a_link_of_another_identitys_card_is_not_found() {
    let (world, github) = github_world().await;
    let card = world.ok("card.new", json!({
        "identity": "b", "operator": TOKEN, "repo": "beta", "title": "Beta", "body": VALID_BODY,
    })).await["card"].as_u64().unwrap();
    for method in ["card.link", "card.unlink", "card.sync"] {
        let error = world
            .call(
                method,
                json!({"identity": "b", "card": card, "issue": ISSUE}),
            )
            .await
            .unwrap_err();
        assert_eq!(error["code"], code::UNAUTHORIZED, "{method}: {error}");
        let error = world
            .call(method, user(json!({"card": card, "issue": ISSUE})))
            .await
            .unwrap_err();
        assert_eq!(error["code"], code::NOT_FOUND, "{method}: {error}");
    }
    assert_eq!(github.requests(), Vec::<String>::new());
    world.close().await;
}

#[tokio::test]
async fn bulk_sync_skips_done_and_archived_and_stops_at_the_rate_limit() {
    let (world, github) = github_world().await;
    for issue in 2..=5 {
        github.issue(REPO, issue, |_| {});
    }
    create_linked(&world, ISSUE).await;
    for issue in 2..=5 {
        let card = new_card(&world, Some("alpha"), VALID_BODY).await;
        world
            .ok(
                "card.link",
                user(json!({"card": card, "issue": format!("{REPO}#{issue}")})),
            )
            .await;
        match issue {
            2 => set_column(&world, card, CardColumn::Done).await,
            3 => {
                world
                    .ok(
                        "card.archive",
                        user(json!({"card": card, "archived": true})),
                    )
                    .await;
            }
            _ => {}
        }
    }
    let before = github.requests().len();
    github.after_next("ReadIssue", |fake| {
        fake.fail_next("ReadIssue", Fault::SecondaryRateLimit { retry_after: 30 });
    });
    let sync = world.ok("card.sync", user(json!({}))).await;
    assert_eq!(sync["rate_limited"], true);
    let results = sync["issues"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0], json!({"issue": URL, "status": "unchanged"}));
    assert_eq!(results[1]["issue"], URL.replace("/1", "/4"));
    assert_eq!(results[1]["status"], "failed");
    assert_eq!(github.requests().len() - before, 2);
    world.close().await;
}

#[tokio::test]
async fn a_cache_keeps_only_the_newest_comments_within_both_limits() {
    let (world, github) = github_world().await;
    github.issue(REPO, 1, |issue| {
        issue.comments = (0..105)
            .map(|n| FakeComment::by("me", &n.to_string()))
            .collect();
    });
    let card = create_linked(&world, ISSUE).await;
    let reader = store(&world).reader();
    let issue = reader.card_link(card).await.unwrap().unwrap().issue;
    assert_eq!(issue.comments_cut, 5);
    let comments: Vec<Value> = serde_json::from_str(&issue.comments_json).unwrap();
    assert_eq!(comments.len(), 100);
    assert_eq!(comments[0]["body"], "5");
    assert_eq!(comments[99]["body"], "104");
    let large = "Ж\"".repeat(40_000);
    github.issue(REPO, 1, |issue| {
        issue.comments = vec![
            FakeComment::by("me", &format!("old {large}")),
            FakeComment::by("me", &large),
            FakeComment::by("me", "newest"),
        ];
    });
    world.ok("card.sync", user(json!({"card": card}))).await;
    let issue = reader.card_link(card).await.unwrap().unwrap().issue;
    assert!(issue.comments_json.len() <= 256 * 1024);
    assert_eq!(issue.comments_cut, 1);
    let comments: Vec<Value> = serde_json::from_str(&issue.comments_json).unwrap();
    assert_eq!(comments[0]["body"], large);
    assert_eq!(comments.last().unwrap()["body"], "newest");
    world.close().await;
}
