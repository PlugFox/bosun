use super::*;
use crate::{Options, Store, Write};
use links::{CachedIssue, CardLinkRole, CardLinkTarget, IssueRef, IssueState};

fn issue(number: u64) -> CachedIssue {
    CachedIssue {
        reference: IssueRef {
            host: "github.com".into(),
            owner: "synthetic-owner".into(),
            repo: "synthetic-repo".into(),
            number,
        },
        node_id: format!("I_fake_{number}"),
        title: "Synthetic issue".into(),
        body: "Original text".into(),
        state: IssueState::Open,
        author: Some("synthetic-author".into()),
        editor: None,
        comments_json: "[]".into(),
        comments_cut: 0,
        updated_at: "2030-01-01T00:00:00Z".into(),
        fetched_ms: 20,
    }
}

fn link(card: u64, issue: &CachedIssue) -> Write {
    Write::CardLinked {
        card: CardLinkTarget::Id(card),
        issue: issue.reference.clone(),
        role: CardLinkRole::Refs,
        inline: true,
        at_ms: 20,
    }
}

fn cache(issue: &CachedIssue, require_link: bool) -> Write {
    Write::IssueCached {
        issue: Box::new(issue.clone()),
        require_link,
    }
}

#[tokio::test]
async fn two_cards_link_one_issue_and_share_its_row() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    let a = create(&store, new_card("first")).await.id;
    let b = create(&store, new_card("second")).await.id;
    let mut issue = issue(1);
    store
        .writer()
        .write(vec![cache(&issue, false), link(a, &issue), link(b, &issue)])
        .await
        .unwrap();
    assert_eq!(
        store
            .reader()
            .issue_cards(&issue.reference)
            .await
            .unwrap()
            .len(),
        2
    );
    issue.body = "Refreshed text".into();
    apply(&store, cache(&issue, true)).await;
    for id in [a, b] {
        let linked = store.reader().card_link(id).await.unwrap().unwrap();
        assert_eq!(linked.role, CardLinkRole::Refs);
        assert!(linked.inline);
        assert_eq!(linked.issue, issue);
        assert_eq!(
            events(&store, id).await.last().unwrap().kind,
            CardEventKind::Linked
        );
    }
}

#[tokio::test]
async fn a_second_link_of_a_card_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    let card = create(&store, new_card("first")).await.id;
    let first = issue(1);
    let second = issue(2);
    store
        .writer()
        .write(vec![cache(&first, false), link(card, &first)])
        .await
        .unwrap();
    let error = store
        .writer()
        .write(vec![cache(&second, false), link(card, &second)])
        .await
        .unwrap_err();
    assert!(error.to_string().contains("unlink first"), "{error}");
    assert_eq!(
        store.reader().card_link(card).await.unwrap().unwrap().issue,
        first
    );
    let count = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM issue")
        .fetch_one(&store.reader().pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn the_cache_row_goes_with_its_last_link() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    let a = create(&store, new_card("first")).await.id;
    let b = create(&store, new_card("second")).await.id;
    let issue = issue(1);
    store
        .writer()
        .write(vec![cache(&issue, false), link(a, &issue), link(b, &issue)])
        .await
        .unwrap();
    apply(&store, Write::CardUnlinked { card: a, at_ms: 21 }).await;
    assert!(store.reader().card_link(a).await.unwrap().is_none());
    assert_eq!(
        store.reader().card_link(b).await.unwrap().unwrap().issue,
        issue
    );
    apply(&store, Write::CardUnlinked { card: b, at_ms: 22 }).await;
    assert_eq!(
        events(&store, b).await.last().unwrap().kind,
        CardEventKind::Unlinked
    );
    let refresh = store.writer().write(vec![cache(&issue, true)]).await;
    assert!(matches!(refresh, Err(Error::Refused(_))));
    let count = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM issue")
        .fetch_one(&store.reader().pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

async fn open_store(dir: &tempfile::TempDir) -> Store {
    Store::open(dir.path().join("bosun.db"), Options::default())
        .await
        .unwrap()
}

fn new_card(key: &str) -> NewCard {
    NewCard {
        key: key.into(),
        id: None,
        repo: "alpha".into(),
        title: key.into(),
        body: "Prose\n\n```bosun\nverdict = \"cargo test\"\n```".into(),
        column: CardColumn::Backlog,
        labels: vec!["storage".into()],
        origin: CardOrigin::User,
        origin_key: None,
        actor: CardActor::User,
        at_ms: 10,
    }
}

fn imported(key: &str, id: u64) -> NewCard {
    NewCard {
        id: Some(id),
        origin: CardOrigin::Import,
        actor: CardActor::Import,
        ..new_card(key)
    }
}

async fn apply(store: &Store, change: Write) {
    store.writer().write(vec![change]).await.unwrap();
}

async fn create(store: &Store, new: NewCard) -> CardRow {
    let key = new.key.clone();
    apply(store, Write::CardCreated(new)).await;
    store.reader().card_by_key(&key).await.unwrap().unwrap()
}

async fn card(store: &Store, id: u64) -> CardRow {
    store.reader().card(id).await.unwrap().unwrap()
}

async fn events(store: &Store, id: u64) -> Vec<CardEventRow> {
    store.reader().card_events(id).await.unwrap()
}

fn archive(card: u64, archived: bool, at_ms: i64) -> Write {
    Write::CardArchived {
        card,
        archived,
        actor: CardActor::User,
        at_ms,
    }
}

fn rank(card: u64, before: Option<u64>, at_ms: i64) -> Write {
    Write::CardRanked {
        card,
        before,
        guard: None,
        actor: CardActor::User,
        at_ms,
    }
}

fn comment(card: u64, key: Option<&str>, body: &str, upsert: bool, at_ms: i64) -> Write {
    Write::CardCommented {
        card,
        author: "bosun".into(),
        key: key.map(str::to_owned),
        body: body.into(),
        upsert,
        actor: CardActor::Bosun,
        at_ms,
    }
}

fn remove(card: u64, comment: u64, at_ms: i64) -> Write {
    Write::CardCommentRemoved {
        card,
        comment,
        actor: CardActor::User,
        at_ms,
    }
}

#[tokio::test]
async fn a_card_gets_the_next_id_and_an_id_is_never_reused() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    let first = create(&store, new_card("first")).await;
    let second = create(&store, new_card("second")).await;
    let third = create(&store, new_card("third")).await;
    assert_eq!([first.id, second.id, third.id], [1, 2, 3]);
    assert_eq!(create(&store, imported("imported", 40)).await.id, 40);
    assert_eq!(create(&store, new_card("after import")).await.id, 41);
    apply(&store, archive(41, true, 20)).await;
    assert_eq!(create(&store, imported("older import", 8)).await.id, 8);
    assert_eq!(create(&store, new_card("after archive")).await.id, 42);
    assert_eq!(card(&store, 41).await.archived_ms, Some(20));
}

#[tokio::test]
async fn a_restored_card_keeps_its_id_comments_and_events() {
    let source_dir = tempfile::tempdir().unwrap();
    let source = open_store(&source_dir).await;
    let id = create(&source, imported("source", 41)).await.id;
    apply(&source, comment(id, None, "Journal", false, 20)).await;
    apply(&source, comment(id, Some("sticky"), "Removed", true, 21)).await;
    let sticky = card(&source, id).await.comments[1].id;
    apply(&source, remove(id, sticky, 22)).await;
    let mut image = source
        .reader()
        .card_images(None, true)
        .await
        .unwrap()
        .remove(0);
    image.card.note = Some("Preserve this note.".into());
    image.card.closed_ms = Some(23);
    image.card.archived_ms = Some(24);
    image.card.revision = 3;
    image.card.origin_key = Some("original:41".into());
    image.events.push(CardEventRow {
        id: 5,
        card_id: id,
        kind: CardEventKind::Restored,
        actor: CardActor::Import,
        detail_json: "{ \"from\": \"an earlier backup\" }".into(),
        at_ms: 25,
    });

    let destination_dir = tempfile::tempdir().unwrap();
    let destination = open_store(&destination_dir).await;
    apply(&destination, Write::CardRestored(image.clone())).await;
    let live = card(&destination, id).await;
    assert_eq!(live.key, "restore:41");
    assert_eq!(live.comments.len(), 1);
    image.card.key = live.key;
    let copies = destination.reader().card_images(None, true).await.unwrap();
    assert_eq!(copies, [image]);
    let history = events(&destination, id).await;
    assert_eq!(&history[..copies[0].events.len()], copies[0].events);
    let audit = history.last().unwrap();
    assert_eq!(audit.kind, CardEventKind::Restored);
    assert_eq!(audit.actor, CardActor::Import);
}

#[tokio::test]
async fn a_restore_of_an_existing_id_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    let original = create(&store, new_card("original")).await;
    let mut image = store
        .reader()
        .card_images(None, true)
        .await
        .unwrap()
        .remove(0);
    let mut fresh = image.clone();
    fresh.card.id = 2;
    image.card.title = "Overwrite".into();
    let error = store
        .writer()
        .write(vec![Write::CardRestored(fresh), Write::CardRestored(image)])
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("C-1.md: card C-1 already exists")
    );
    assert_eq!(card(&store, original.id).await, original);
    assert!(store.reader().card(2).await.unwrap().is_none());
}

#[tokio::test]
async fn a_board_guard_checks_the_repository_and_visibility_in_the_batch() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    let id = create(&store, new_card("card")).await.id;
    let inbox = create(
        &store,
        NewCard {
            repo: String::new(),
            ..new_card("inbox")
        },
    )
    .await;
    let guard = |card, repo: &str| Write::CardOnBoard {
        card,
        repo: repo.into(),
    };
    apply(&store, guard(id, "alpha")).await;
    for (card, repo) in [(id, "beta"), (inbox.id, ""), (99, "alpha")] {
        let result = store.writer().write(vec![guard(card, repo)]).await;
        assert!(matches!(result, Err(Error::CardNotOnBoard(missing)) if missing == card));
    }
    let result = store
        .writer()
        .write(vec![archive(id, true, 11), guard(id, "alpha")])
        .await;
    assert!(matches!(result, Err(Error::CardNotOnBoard(missing)) if missing == id));
    assert!(
        card(&store, id).await.archived_ms.is_none(),
        "batch rolled back"
    );
}

#[tokio::test]
async fn a_card_read_for_validation_cannot_be_used_after_its_body_changes() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    let expected = create(&store, new_card("card")).await;
    let id = expected.id;
    apply(
        &store,
        Write::CardEdited {
            card: id,
            title: None,
            body: Some("Without a contract.".into()),
            labels: None,
            repo: None,
            actor: CardActor::User,
            at_ms: 11,
        },
    )
    .await;
    let moved = store
        .writer()
        .write(vec![
            Write::CardUnchanged(Box::new(expected)),
            Write::CardMoved {
                card: id,
                column: CardColumn::Ready,
                note: None,
                actor: CardActor::User,
                at_ms: 12,
            },
        ])
        .await;
    assert!(matches!(moved, Err(Error::Refused(_))), "{moved:?}");
    assert_eq!(card(&store, id).await.column, CardColumn::Backlog);
    assert_eq!(events(&store, id).await.len(), 2);
}

#[tokio::test]
async fn changing_one_label_preserves_the_other_labels_and_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    let id = create(&store, new_card("card")).await.id;
    let set = |label: &str, present| Write::CardLabelChanged {
        card: id,
        label: label.into(),
        present,
        actor: CardActor::Bosun,
        at_ms: 11,
    };
    store
        .writer()
        .write(vec![
            set("alpha", true),
            set("beta", true),
            set("alpha", true),
            set("storage", false),
            set("storage", false),
        ])
        .await
        .unwrap();
    let row = card(&store, id).await;
    assert_eq!(row.labels, ["alpha", "beta"]);
    assert_eq!(row.revision, 1);
    let history = events(&store, id).await;
    assert_eq!(history.len(), 4);
    assert!(
        history[1..].iter().all(|event| {
            event.kind == CardEventKind::Labelled && event.actor == CardActor::Bosun
        })
    );
}

#[tokio::test]
async fn an_explicit_id_that_exists_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    let original = create(&store, imported("original", 40)).await;
    let result = store
        .writer()
        .write(vec![Write::CardCreated(imported("duplicate", 40))])
        .await;
    assert!(matches!(result, Err(Error::Refused(_))), "{result:?}");
    assert_eq!(card(&store, 40).await, original);
    assert_eq!(events(&store, 40).await.len(), 1);
    assert!(
        store
            .reader()
            .card_by_key("duplicate")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_creation_replayed_with_its_key_makes_one_card() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    let new = new_card("replayed");
    let original = create(&store, new.clone()).await;
    apply(&store, Write::CardCreated(new)).await;
    assert_eq!(store.reader().cards(None, false).await.unwrap(), [original]);
    assert_eq!(events(&store, 1).await.len(), 1);
    assert_eq!(create(&store, new_card("next")).await.id, 2);
}

#[tokio::test]
async fn an_inbox_card_has_no_repository_only_in_backlog() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    let inbox = create(
        &store,
        NewCard {
            repo: String::new(),
            ..new_card("inbox")
        },
    )
    .await;
    let assign_repo = Write::CardEdited {
        card: inbox.id,
        title: None,
        body: None,
        labels: None,
        repo: Some("alpha".into()),
        actor: CardActor::User,
        at_ms: 20,
    };
    let move_to_ready = Write::CardMoved {
        card: inbox.id,
        column: CardColumn::Ready,
        note: None,
        actor: CardActor::User,
        at_ms: 21,
    };
    let result = store.writer().write(vec![move_to_ready.clone()]).await;
    assert!(matches!(result, Err(Error::Refused(_))), "{result:?}");
    assert_eq!(card(&store, inbox.id).await, inbox);
    assert_eq!(events(&store, inbox.id).await.len(), 1);
    store
        .writer()
        .write(vec![assign_repo, move_to_ready])
        .await
        .unwrap();
    let ready = card(&store, inbox.id).await;
    assert_eq!(ready.repo, "alpha");
    assert_eq!(ready.column, CardColumn::Ready);
    assert_eq!(ready.revision, 1);
}

#[tokio::test]
async fn ranking_renumbers_and_orders_across_repositories() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    let a = create(&store, new_card("a")).await;
    let b = create(
        &store,
        NewCard {
            repo: "beta".into(),
            ..new_card("b")
        },
    )
    .await;
    let c = create(&store, new_card("c")).await;
    assert_eq!([a.rank, b.rank, c.rank], [1, 2, 3]);
    apply(&store, archive(a.id, true, 11)).await;
    apply(&store, rank(c.id, Some(a.id), 12)).await;
    assert_eq!(card(&store, a.id).await.rank, 2);
    let board = store.reader().cards(None, false).await.unwrap();
    assert_eq!(
        board.iter().map(|c| (c.id, c.rank)).collect::<Vec<_>>(),
        [(c.id, 1), (b.id, 3)]
    );
    let beta = store.reader().cards(Some("beta"), false).await.unwrap();
    assert_eq!((beta[0].id, beta[0].rank), (b.id, 3));

    apply(&store, rank(c.id, None, 13)).await;
    for (id, expected) in [(a.id, 1), (b.id, 2), (c.id, 3)] {
        assert_eq!(card(&store, id).await.rank, expected);
    }
    let result = store.writer().write(vec![rank(c.id, Some(99), 14)]).await;
    assert!(matches!(result, Err(Error::Refused(_))), "{result:?}");
    assert_eq!(card(&store, c.id).await.rank, 3);
    assert_eq!(events(&store, c.id).await.len(), 3);
}

#[tokio::test]
async fn every_change_writes_one_event_with_its_actor() {
    use CardActor::{Bosun, Import, Session, User};
    use CardEventKind::{Archived, Closed, Commented, Created, Edited, Moved, Ranked};

    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    let id = create(&store, imported("tracked", 40)).await.id;
    let other = create(&store, new_card("other")).await.id;
    let edit = Write::CardEdited {
        card: id,
        title: Some("updated".into()),
        body: None,
        labels: None,
        repo: None,
        actor: User,
        at_ms: 11,
    };
    let moved = Write::CardMoved {
        card: id,
        column: CardColumn::InProgress,
        note: None,
        actor: Bosun,
        at_ms: 12,
    };
    store
        .writer()
        .write(vec![
            edit.clone(),
            moved,
            rank(id, None, 13),
            comment(id, None, "progress", false, 14),
            Write::CardClosed {
                card: id,
                closed: true,
                actor: Session,
                at_ms: 15,
            },
            archive(id, true, 16),
            edit,
            Write::CardMoved {
                card: id,
                column: CardColumn::InProgress,
                note: Some("parked".into()),
                actor: Bosun,
                at_ms: 17,
            },
        ])
        .await
        .unwrap();

    let history = events(&store, id).await;
    assert_eq!(
        history
            .iter()
            .map(|e| (e.kind, e.actor, e.at_ms))
            .collect::<Vec<_>>(),
        [
            (Created, Import, 10),
            (Edited, User, 11),
            (Moved, Bosun, 12),
            (Ranked, User, 13),
            (Commented, Bosun, 14),
            (Closed, Session, 15),
            (Archived, User, 16)
        ]
    );
    assert!(history.iter().all(|e| e.card_id == id));
    let changed = card(&store, id).await;
    assert_eq!(changed.note.as_deref(), Some("parked"));
    assert_eq!(changed.updated_ms, 16);
    assert_eq!(changed.rank, 2);
    assert_eq!(card(&store, other).await.rank, 1);
    let detail = |index: usize| serde_json::from_str::<Value>(&history[index].detail_json).unwrap();
    assert_eq!(detail(1), json!({ "fields": ["title"], "revision": 2 }));
    assert_eq!(detail(2), json!({ "from": "backlog", "to": "in_progress" }));
    assert_eq!(detail(4)["comment_id"], changed.comments[0].id);

    // A later refusal rolls back both the earlier card update and its event.
    let result = store
        .writer()
        .write(vec![
            archive(id, false, 18),
            Write::CardClosed {
                card: 999,
                closed: false,
                actor: User,
                at_ms: 19,
            },
        ])
        .await;
    assert!(matches!(result, Err(Error::Refused(_))), "{result:?}");
    assert_eq!(card(&store, id).await, changed);
    assert_eq!(events(&store, id).await, history);
}

#[tokio::test]
async fn an_edit_of_the_body_counts_a_revision() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    let original = create(&store, new_card("write")).await;
    assert_eq!(original.revision, 1);
    apply(
        &store,
        Write::CardEdited {
            card: original.id,
            title: None,
            body: Some("changed".into()),
            labels: None,
            repo: None,
            actor: CardActor::User,
            at_ms: 11,
        },
    )
    .await;
    apply(
        &store,
        Write::CardEdited {
            card: original.id,
            title: None,
            body: None,
            labels: Some(vec!["ready to review".into()]),
            repo: None,
            actor: CardActor::User,
            at_ms: 12,
        },
    )
    .await;
    let labelled = card(&store, original.id).await;
    assert_eq!(labelled.body, "changed");
    assert_eq!(labelled.revision, 2);
    assert_eq!(labelled.labels, ["ready to review"]);
    assert_eq!(
        events(&store, original.id).await[2].kind,
        CardEventKind::Labelled
    );

    apply(
        &store,
        Write::CardEdited {
            card: original.id,
            title: Some("new title".into()),
            body: Some("changed again".into()),
            labels: Some(Vec::new()),
            repo: None,
            actor: CardActor::User,
            at_ms: 13,
        },
    )
    .await;
    let changed = card(&store, original.id).await;
    assert_eq!(changed.revision, 3);
    assert_eq!(changed.title, "new title");
    assert_eq!(changed.body, "changed again");
    assert_eq!(changed.labels, Vec::<String>::new());
}

#[tokio::test]
async fn a_keyed_comment_posted_twice_is_one_and_a_removed_one_is_not_posted_again() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    let id = create(&store, new_card("journal")).await.id;
    apply(&store, comment(id, Some("once"), "first", false, 11)).await;
    apply(&store, comment(id, Some("once"), "second", false, 12)).await;
    let posted = card(&store, id).await.comments;
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].body, "first");
    apply(&store, remove(id, posted[0].id, 13)).await;
    apply(&store, comment(id, Some("once"), "third", false, 14)).await;
    assert_eq!(
        card(&store, id).await.comments,
        Vec::<CardCommentRow>::new()
    );
    assert_eq!(events(&store, id).await.len(), 3);
}

#[tokio::test]
async fn an_upsert_recreates_a_removed_comment_once() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    let id = create(&store, new_card("journal")).await.id;
    apply(&store, comment(id, Some("sticky"), "first", true, 11)).await;
    let original = card(&store, id).await.comments.remove(0);
    apply(&store, comment(id, Some("sticky"), "updated", true, 12)).await;
    let edited = card(&store, id).await.comments.remove(0);
    assert_eq!(
        (edited.id, edited.created_ms, edited.updated_ms),
        (original.id, 11, 12)
    );
    assert_eq!(edited.body, "updated");
    apply(&store, remove(id, edited.id, 13)).await;
    store.close().await.unwrap();

    let store = open_store(&dir).await;
    apply(&store, comment(id, Some("sticky"), "back", true, 14)).await;
    let revived = card(&store, id).await.comments.remove(0);
    assert_eq!(revived.id, original.id);
    assert_eq!(revived.created_ms, 14);
    assert_eq!(revived.recreated, 1);
    assert_eq!(revived.body, "back");
    apply(&store, remove(id, revived.id, 15)).await;
    store.close().await.unwrap();

    let store = open_store(&dir).await;
    apply(&store, comment(id, Some("sticky"), "gone", true, 16)).await;
    assert_eq!(
        card(&store, id).await.comments,
        Vec::<CardCommentRow>::new()
    );
    assert_eq!(events(&store, id).await.len(), 6);
}

#[tokio::test]
async fn cards_are_read_in_board_order_with_their_live_comments() {
    use CardColumn::{Backlog, Done, InProgress, NeedsYou, Ready, Verify};

    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    for column in [NeedsYou, Done, Verify, InProgress, Ready, Backlog] {
        create(
            &store,
            NewCard {
                column,
                ..new_card(column.as_str())
            },
        )
        .await;
    }
    let last_ready = create(
        &store,
        NewCard {
            column: Ready,
            ..new_card("last ready")
        },
    )
    .await;
    let hidden = create(&store, new_card("hidden")).await;
    apply(&store, archive(hidden.id, true, 11)).await;
    apply(&store, comment(last_ready.id, None, "later", false, 13)).await;
    apply(&store, comment(last_ready.id, None, "earlier", false, 12)).await;
    apply(&store, comment(last_ready.id, None, "removed", false, 14)).await;
    let removed = card(&store, last_ready.id).await.comments[2].id;
    apply(&store, remove(last_ready.id, removed, 15)).await;

    let cards = store.reader().cards(None, false).await.unwrap();
    assert_eq!(
        cards.iter().map(|row| row.key.as_str()).collect::<Vec<_>>(),
        [
            "backlog",
            "ready",
            "last ready",
            "in_progress",
            "verify",
            "done",
            "needs_you"
        ]
    );
    assert_eq!(
        cards[2]
            .comments
            .iter()
            .map(|row| row.body.as_str())
            .collect::<Vec<_>>(),
        ["earlier", "later"]
    );
    assert!(
        cards
            .iter()
            .filter(|row| row.id != last_ready.id)
            .all(|row| row.comments.is_empty())
    );
    assert_eq!(
        store.reader().cards(None, true).await.unwrap(),
        [card(&store, hidden.id).await]
    );
    apply(&store, archive(hidden.id, false, 16)).await;
    assert_eq!(
        store.reader().cards(None, true).await.unwrap(),
        Vec::<CardRow>::new()
    );
    assert_eq!(
        events(&store, hidden.id).await[2].kind,
        CardEventKind::Restored
    );
}

#[tokio::test]
async fn the_cards_survive_a_reopen_of_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir).await;
    let proposed = create(
        &store,
        NewCard {
            origin: CardOrigin::Heat,
            origin_key: Some("heat-1".into()),
            actor: CardActor::Bosun,
            ..new_card("proposal")
        },
    )
    .await;
    let duplicate = NewCard {
        origin_key: proposed.origin_key.clone(),
        ..new_card("duplicate")
    };
    let result = store
        .writer()
        .write(vec![Write::CardCreated(duplicate)])
        .await;
    assert!(matches!(result, Err(Error::Refused(_))), "{result:?}");

    apply(
        &store,
        comment(proposed.id, Some("once"), "removed", false, 11),
    )
    .await;
    let id = card(&store, proposed.id).await.comments[0].id;
    apply(&store, remove(proposed.id, id, 12)).await;
    apply(&store, comment(proposed.id, None, "live", false, 13)).await;
    let before = card(&store, proposed.id).await;
    let history = events(&store, proposed.id).await;
    store.close().await.unwrap();

    let store = open_store(&dir).await;
    apply(
        &store,
        comment(proposed.id, Some("once"), "already removed", false, 14),
    )
    .await;
    assert_eq!(
        store
            .reader()
            .card_by_key("proposal")
            .await
            .unwrap()
            .as_ref(),
        Some(&before)
    );
    assert_eq!(
        store.reader().card_by_origin_key("heat-1").await.unwrap(),
        Some(before)
    );
    assert_eq!(events(&store, proposed.id).await, history);
    assert_eq!(create(&store, new_card("next")).await.id, proposed.id + 1);
}
