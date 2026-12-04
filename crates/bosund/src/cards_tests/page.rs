//! Page reads through the local RPC, on synthetic boards large enough to cross the limit.

use bosun_api::CardPage;
use bosun_store::{
    BoardPageQuery, CachedIssue, CardImage, CardLinkRole, CardLinkTarget, CardOrigin, CardRow,
    IssueRef, IssueState,
};

use super::*;

pub(super) fn image(id: u64, rank: i64, repo: &str, column: CardColumn, title: &str) -> CardImage {
    CardImage {
        card: CardRow {
            id,
            key: String::new(),
            repo: repo.into(),
            title: title.into(),
            body: VALID_BODY.into(),
            column,
            rank,
            labels: vec!["synthetic".into()],
            note: None,
            origin: CardOrigin::User,
            origin_key: None,
            revision: 1,
            closed_ms: None,
            archived_ms: None,
            created_ms: 100,
            updated_ms: 100,
            comments: Vec::new(),
        },
        events: Vec::new(),
    }
}

async fn write(world: &World, writes: Vec<Write>) {
    store(world).writer().write(writes).await.unwrap();
}

async fn page(world: &World, params: Value) -> CardPage {
    serde_json::from_value(world.ok("card.page", params).await).unwrap()
}

async fn refused(world: &World, params: Value, code: i32) {
    assert_eq!(
        world.call("card.page", params).await.unwrap_err()["code"],
        code
    );
}

fn ids(page: &CardPage) -> Vec<u64> {
    page.rows.iter().map(|row| row.row.card).collect()
}

pub(super) async fn link_issue(world: &World, cards: [u64; 2]) -> String {
    let issue = IssueRef {
        host: "github.com".into(),
        owner: "synthetic-owner".into(),
        repo: "synthetic-repo".into(),
        number: 42,
    };
    let mut writes = vec![Write::IssueCached {
        issue: Box::new(CachedIssue {
            reference: issue.clone(),
            node_id: "synthetic".into(),
            title: "Synthetic issue".into(),
            body: "Synthetic issue body".into(),
            state: IssueState::Open,
            author: None,
            editor: None,
            comments_json: "[]".into(),
            comments_cut: 0,
            updated_at: "2000-01-01T00:00:00Z".into(),
            fetched_ms: 200,
        }),
        require_link: false,
    }];
    writes.extend(cards.map(|card| Write::CardLinked {
        card: CardLinkTarget::Id(card),
        issue: issue.clone(),
        role: CardLinkRole::Refs,
        inline: true,
        at_ms: 200,
    }));
    write(world, writes).await;
    issue.url()
}

#[tokio::test]
async fn board_page_can_list_card_repositories_independently_of_the_page() {
    let world = world().await;
    let mut archived = image(4, 4, "retired", CardColumn::Done, "Archived card");
    archived.card.archived_ms = Some(200);
    write(
        &world,
        vec![
            Write::CardRestored(image(1, 1, "", CardColumn::Backlog, "Inbox card")),
            Write::CardRestored(image(2, 2, "alpha", CardColumn::Backlog, "First card")),
            Write::CardRestored(image(3, 3, "alpha", CardColumn::Backlog, "Second card")),
            Write::CardRestored(archived),
        ],
    )
    .await;

    let mut params = json!({"identity": "a", "column": "Backlog", "repo": "alpha", "limit": 1});
    assert!(page(&world, params.clone()).await.repositories.is_none());
    params["include_repositories"] = json!(true);
    let first = page(&world, params.clone()).await;
    assert_eq!((first.total, ids(&first)), (2, vec![2]));
    assert_eq!(first.repositories.unwrap(), ["alpha", "retired"]);
    params["cursor"] = json!(first.next_cursor.unwrap());
    let next = page(&world, params).await;
    assert_eq!(ids(&next), [3]);
    assert!(next.repositories.is_none());
}

#[tokio::test]
async fn board_page_applies_filters_and_resumes_after_the_rank_and_id() {
    let world = World::with_repos("", true, &[("alpha", "a"), ("gamma", "a"), ("beta", "b")]).await;
    let mut expected = Vec::new();
    let writes = (1..=420)
        .map(|id| {
            let repo = if id % 11 == 0 { "gamma" } else { "alpha" };
            let column = if id % 13 == 0 {
                CardColumn::Ready
            } else {
                CardColumn::Backlog
            };
            let title = if id % 9 == 0 {
                "Synthetic"
            } else {
                "Synthetic Résumé"
            };
            let rank = i64::try_from(id % 41).unwrap();
            let mut image = image(id, rank, repo, column, title);
            if id % 17 == 0 {
                image.card.archived_ms = Some(200);
            } else if repo == "alpha" && column == CardColumn::Backlog && id % 9 != 0 {
                expected.push((rank, id));
            }
            Write::CardRestored(image)
        })
        .collect();
    write(&world, writes).await;
    expected.sort_unstable();
    assert!(expected.len() > 250);

    let issue = link_issue(&world, [expected[0].1, expected[55].1]).await;
    let mut params = json!({
        "identity": "a", "column": "Backlog", "repo": "alpha", "search": " RÉSUMÉ "
    });
    let mut cursor = None;
    for (index, chunk) in expected.chunks(50).enumerate() {
        params["cursor"] = json!(cursor);
        let result = page(&world, params.clone()).await;
        let found = result
            .rows
            .iter()
            .map(|row| (row.row.rank, row.row.card))
            .collect::<Vec<_>>();
        assert_eq!(found, chunk, "page {}", index + 1);
        assert_eq!(result.total, u64::try_from(expected.len()).unwrap());
        let linked: Vec<_> = result
            .rows
            .iter()
            .filter_map(|row| row.row.issue.as_deref())
            .collect();
        if index < 2 {
            assert_eq!(linked, [issue.as_str()]);
        } else {
            assert_eq!(linked, [] as [&str; 0]);
        }
        cursor = result.next_cursor;
    }
    assert!(cursor.is_none());

    let exact = page(&world, json!({"identity": "a", "search": "c-12"})).await;
    assert_eq!((exact.total, ids(&exact)), (1, vec![12]));
    let other = page(&world, json!({"identity": "b", "search": "Résumé"})).await;
    assert_eq!((other.total, ids(&other)), (0, vec![]));
    world.close().await;
}

#[tokio::test]
async fn board_page_matches_exact_labels_before_counting_and_paging() {
    let world = World::with_repos("", true, &[("alpha", "a"), ("gamma", "a")]).await;
    let label = "run:pilot";
    let mut visible = Vec::new();
    let mut archived = Vec::new();
    let writes = (1..=480)
        .map(|id| {
            let repo = if id % 7 == 0 { "gamma" } else { "alpha" };
            let title = if id % 5 == 0 { "Draft" } else { "Review" };
            let stored_label = match id % 4 {
                0 => "run:Pilot",
                1 => label,
                2 => "run:pilot-next",
                _ => "run:other",
            };
            let mut fixture = image(id, 1, repo, CardColumn::Backlog, title);
            fixture.card.labels.push(stored_label.into());
            if id % 11 == 0 {
                fixture.card.archived_ms = Some(200);
            }
            if stored_label == label && repo == "alpha" && title == "Review" {
                if fixture.card.archived_ms.is_some() {
                    archived.push(id);
                } else {
                    visible.push(id);
                }
            }
            Write::CardRestored(fixture)
        })
        .collect();
    write(&world, writes).await;
    assert!(visible.len() > 50 && archived.len() > 5);

    for (is_archived, expected, limit) in [(false, &visible, 25), (true, &archived, 5)] {
        let mut params = json!({
            "identity": "a", "column": "Backlog", "repo": "alpha", "search": " ReViEw ",
            "label": label, "archived": is_archived, "limit": limit,
        });
        for chunk in expected.chunks(limit) {
            let result = page(&world, params.clone()).await;
            assert_eq!(result.total, u64::try_from(expected.len()).unwrap());
            assert_eq!(ids(&result), chunk);
            params["cursor"] = json!(result.next_cursor);
        }
        assert!(params["cursor"].is_null());
    }

    let exact = page(
        &world,
        json!({"identity": "a", "repo": "alpha", "search": "c-13", "label": label}),
    )
    .await;
    assert_eq!((exact.total, ids(&exact)), (1, vec![13]));
    let wrong_label = page(
        &world,
        json!({"identity": "a", "repo": "alpha", "search": "13", "label": "run:pilot-next"}),
    )
    .await;
    assert_eq!((wrong_label.total, ids(&wrong_label)), (0, vec![]));
    world.close().await;
}

#[tokio::test]
async fn board_page_binds_the_cursor_to_the_label_and_detects_label_edits() {
    let world = world().await;
    write(
        &world,
        (1..=3)
            .map(|id| {
                let mut fixture = image(id, 1, "alpha", CardColumn::Backlog, "Synthetic");
                fixture
                    .card
                    .labels
                    .push(if id < 3 { "run:one" } else { "run:two" }.into());
                Write::CardRestored(fixture)
            })
            .collect(),
    )
    .await;

    let params = json!({"identity": "a", "repo": "alpha", "label": "run:one", "limit": 1});
    let first = page(&world, params.clone()).await;
    assert_eq!(ids(&first), [1]);
    let mut continuation = params.clone();
    continuation["cursor"] = json!(first.next_cursor.unwrap());
    assert_eq!(ids(&page(&world, continuation.clone()).await), [2]);
    for label in [json!("run:two"), Value::Null] {
        let mut switched = continuation.clone();
        switched["label"] = label;
        refused(&world, switched, code::INVALID_PARAMS).await;
    }

    write(
        &world,
        vec![Write::CardLabelChanged {
            card: 2,
            label: "run:one".into(),
            present: false,
            actor: CardActor::Bosun,
            at_ms: 200,
        }],
    )
    .await;
    refused(&world, continuation, code::BOARD_PAGE_CHANGED).await;
    let restarted = page(&world, params).await;
    assert_eq!((restarted.total, ids(&restarted)), (1, vec![1]));
    assert!(restarted.next_cursor.is_none());
    world.close().await;
}

#[tokio::test]
async fn board_page_limits_are_enforced_by_the_store() {
    let world = world().await;
    write(
        &world,
        (1..=251)
            .map(|id| Write::CardRestored(image(id, 1, "alpha", CardColumn::Backlog, "Synthetic")))
            .collect(),
    )
    .await;
    let reader = store(&world).reader();
    let query = |limit| BoardPageQuery {
        column: None,
        repo: None,
        archived: false,
        search: None,
        label: None,
        limit,
        after: None,
    };
    let result = reader.board_page(query(100)).await.unwrap();
    assert_eq!(result.total, 251);
    assert_eq!(result.rows.len(), 100);
    assert!(result.next.is_some());
    for limit in [0, 101] {
        assert!(reader.board_page(query(limit)).await.is_err());
        refused(
            &world,
            json!({"identity": "a", "limit": limit}),
            code::INVALID_PARAMS,
        )
        .await;
    }
    world.close().await;
}

#[tokio::test]
async fn board_page_rejects_incompatible_cursors_and_restarts_after_changes() {
    let world = world().await;
    write(
        &world,
        (1..=3)
            .map(|id| Write::CardRestored(image(id, 1, "alpha", CardColumn::Backlog, "Synthetic")))
            .collect(),
    )
    .await;
    let params = json!({
        "identity": "a", "column": "Backlog", "repo": "alpha", "search": "synthetic", "limit": 1
    });
    let first = page(&world, params.clone()).await;
    assert_eq!(ids(&first), [1]);
    let mut continuation = params.clone();
    continuation["cursor"] = json!(first.next_cursor.unwrap());
    for (field, value) in [
        ("identity", json!("b")),
        ("column", json!("Ready")),
        ("repo", json!("beta")),
        ("search", json!("different")),
        ("archived", json!(true)),
        ("limit", json!(2)),
        ("cursor", json!("malformed")),
    ] {
        let mut incompatible = continuation.clone();
        incompatible[field] = value;
        refused(&world, incompatible, code::INVALID_PARAMS).await;
    }

    write(
        &world,
        vec![Write::CardRanked {
            card: 3,
            before: Some(1),
            guard: None,
            actor: CardActor::User,
            at_ms: 200,
        }],
    )
    .await;
    refused(&world, continuation.clone(), code::BOARD_PAGE_CHANGED).await;
    let restarted = page(&world, params.clone()).await;
    assert_eq!((restarted.total, ids(&restarted)), (3, vec![3]));
    continuation["cursor"] = json!(restarted.next_cursor.unwrap());
    let second = page(&world, continuation.clone()).await;
    assert_eq!(ids(&second), [1]);

    write(&world, vec![archive(2)]).await;
    refused(&world, continuation.clone(), code::BOARD_PAGE_CHANGED).await;
    let restarted = page(&world, params.clone()).await;
    assert_eq!(restarted.total, 2);
    continuation["cursor"] = json!(restarted.next_cursor.unwrap());

    world
        .ok(
            "card.edit",
            user(json!({"card": 1, "title": "Retitled card"})),
        )
        .await;
    refused(&world, continuation, code::BOARD_PAGE_CHANGED).await;
    assert_eq!(page(&world, params).await.total, 1);
    assert_eq!(
        ids(&page(&world, json!({"identity": "a", "search": "RETITLED"})).await),
        [1]
    );
    world.close().await;
}

fn move_to(card: u64, column: CardColumn, at_ms: i64) -> Write {
    Write::CardMoved {
        card,
        column,
        note: None,
        actor: CardActor::Bosun,
        at_ms,
    }
}

fn archive(card: u64) -> Write {
    Write::CardArchived {
        card,
        archived: true,
        actor: CardActor::User,
        at_ms: 800,
    }
}

#[tokio::test]
async fn board_page_done_orders_by_completion_even_after_an_edit() {
    let world = world().await;
    let mut writes: Vec<_> = (1..=5)
        .map(|id| {
            let title = if id == 1 {
                "Oldest summary"
            } else {
                "Synthetic"
            };
            Write::CardRestored(image(id, 1, "alpha", CardColumn::Backlog, title))
        })
        .collect();
    writes.extend((1..=5).map(|id| move_to(id, CardColumn::Done, if id == 1 { 110 } else { 120 })));
    writes.extend([archive(4), archive(5)]);
    writes.extend((40..=41).map(|id| {
        Write::CardCreated(bosun_store::NewCard {
            id: Some(id),
            key: format!("import:{id}"),
            repo: "alpha".into(),
            title: "Imported Done card".into(),
            body: VALID_BODY.into(),
            column: CardColumn::Done,
            labels: Vec::new(),
            origin: CardOrigin::Import,
            origin_key: None,
            actor: CardActor::Import,
            at_ms: 900,
        })
    }));
    write(&world, writes).await;

    let params = json!({"identity": "a", "column": "Done", "limit": 2});
    let first = page(&world, params.clone()).await;
    assert_eq!((first.total, ids(&first)), (5, vec![3, 2]));
    assert_eq!(first.rows[0].completed_ms, Some(120));
    write(
        &world,
        vec![Write::CardEdited {
            card: 1,
            title: None,
            body: Some("A later edit".into()),
            labels: None,
            repo: None,
            actor: CardActor::User,
            at_ms: 9_999,
        }],
    )
    .await;
    assert_eq!(ids(&page(&world, params.clone()).await), [3, 2]);
    let mut continuation = params;
    continuation["cursor"] = json!(first.next_cursor.unwrap());
    let second = page(&world, continuation.clone()).await;
    assert_eq!(ids(&second), [1, 41]);
    assert_eq!(second.rows[0].completed_ms, Some(110));
    assert_eq!(second.rows[1].completed_ms, None);
    continuation["cursor"] = json!(second.next_cursor.unwrap());
    let last = page(&world, continuation).await;
    assert_eq!(ids(&last), [40]);
    assert!(last.next_cursor.is_none());

    let mut archived = json!({"identity": "a", "column": "Done", "archived": true, "limit": 1});
    let first = page(&world, archived.clone()).await;
    assert_eq!((first.total, ids(&first)), (2, vec![5]));
    assert_eq!(first.rows[0].archived_ms, Some(800));
    archived["cursor"] = json!(first.next_cursor.unwrap());
    assert_eq!(ids(&page(&world, archived).await), [4]);
    assert_eq!(show(&world, 4).await["archived_ms"], 800);

    let search = page(&world, json!({"identity": "a", "search": "oldest"})).await;
    assert_eq!((search.total, ids(&search)), (1, vec![1]));
    assert_eq!(show(&world, 1).await["body"], "A later edit");

    // Reopening and completing again uses the new transition.
    write(
        &world,
        vec![
            move_to(1, CardColumn::Backlog, 130),
            move_to(1, CardColumn::Done, 140),
        ],
    )
    .await;
    let recent = page(
        &world,
        json!({"identity": "a", "column": "Done", "limit": 1}),
    )
    .await;
    assert_eq!(ids(&recent), [1]);
    assert_eq!(recent.rows[0].completed_ms, Some(140));
    world.close().await;
}
