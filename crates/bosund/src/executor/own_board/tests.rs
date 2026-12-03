use std::collections::{HashMap, HashSet};

use bosun_queue::testsuite::{CHECKS, Harness, card};
use bosun_store::{CardCommentRow, CardLinkRole, CardLinkTarget, IssueRef, Options, Store};
use serde_json::json;
use tempfile::TempDir;
use tokio::runtime::{Builder, Runtime};

use super::*;

const REPO: &str = "alpha";

struct StoreHarness {
    board: OwnBoard,
    store: Store,
    runtime: Runtime,
    dir: TempDir,
}

impl StoreHarness {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        Self::open(runtime, dir)
    }

    fn open(runtime: Runtime, dir: TempDir) -> Self {
        let store = runtime
            .block_on(Store::open(dir.path().join("board.db"), Options::default()))
            .unwrap();
        let board = make_board(&store, &runtime, REPO);
        Self {
            board,
            store,
            runtime,
            dir,
        }
    }

    fn reopen(self) -> Self {
        let Self {
            board,
            store,
            runtime,
            dir,
        } = self;
        drop(board);
        runtime.block_on(store.close()).unwrap();
        Self::open(runtime, dir)
    }

    fn write(&self, writes: Vec<Write>) {
        self.runtime
            .block_on(self.store.writer().write(writes))
            .unwrap();
    }

    fn row(&self, id: ItemId) -> CardRow {
        self.runtime
            .block_on(self.store.reader().card(id.0))
            .unwrap()
            .unwrap()
    }

    fn remove_comment(&self, item: ItemId, comment: u64) {
        self.write(vec![remove_comment(item.0, comment, now_ms())]);
    }
}

fn make_board(store: &Store, runtime: &Runtime, repo: &str) -> OwnBoard {
    OwnBoard::new(
        store.reader().clone(),
        store.writer().clone(),
        repo.into(),
        BTreeSet::from(["trusted".to_owned(), "collaborator".to_owned()]),
        runtime.handle().clone(),
    )
}

fn create(card: &Card, repo: &str, at_ms: i64) -> Write {
    Write::CardCreated(NewCard {
        key: format!("fixture:{}", card.id.0),
        id: Some(card.id.0),
        repo: repo.into(),
        title: card.title.clone(),
        body: card.body.clone(),
        column: store_column(card.column),
        labels: card.labels.clone(),
        origin: CardOrigin::Import,
        origin_key: None,
        actor: CardActor::User,
        at_ms,
    })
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

fn remove_comment(card: u64, comment: u64, at_ms: i64) -> Write {
    Write::CardCommentRemoved {
        card,
        comment,
        actor: CardActor::User,
        at_ms,
    }
}

fn issue() -> CachedIssue {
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
        author: Some("Trusted".into()),
        editor: None,
        comments_json: "[]".into(),
        comments_cut: 0,
        updated_at: "2030-01-01T00:00:00Z".into(),
        fetched_ms: 20,
    }
}

fn link(card: ItemId, issue: CachedIssue, inline: bool) -> [Write; 2] {
    let link = Write::CardLinked {
        card: CardLinkTarget::Id(card.0),
        issue: issue.reference.clone(),
        role: CardLinkRole::Refs,
        inline,
        at_ms: issue.fetched_ms,
    };
    [
        Write::IssueCached {
            issue: Box::new(issue),
            require_link: false,
        },
        link,
    ]
}

fn comment(author: &str, body: &str) -> Comment {
    Comment {
        author: author.into(),
        key: None,
        body: body.into(),
    }
}

const ISSUE_TEXT: &str =
    "Linked issue synthetic-owner/upstream#42: Keep an audit trail\n\nRecord edits in order.";

#[test]
fn a_linked_issue_is_reported_before_the_journal() {
    let harness = StoreHarness::new();
    let card = card(1, Column::Ready, "true");
    let mut issue = issue();
    issue.editor = Some("COLLABORATOR".into());
    issue.comments_json = json!([
        {"author": "Collaborator", "editor": null, "body": "First comment",
         "created_at": "2030-01-01T00:01:00Z"},
        {"author": "Trusted", "editor": "Collaborator", "body": "Second comment",
         "created_at": "2030-01-01T00:02:00Z"},
    ])
    .to_string();
    harness.write(vec![
        create(&card, REPO, 10),
        Write::CardCommented {
            card: card.id.0,
            author: "user".into(),
            key: None,
            body: "Card journal".into(),
            upsert: false,
            actor: CardActor::User,
            at_ms: 15,
        },
    ]);
    harness.write(Vec::from(link(card.id, issue, true)));
    let expected = [
        comment("Trusted", ISSUE_TEXT),
        comment("Collaborator", "First comment"),
        comment("Trusted", "Second comment"),
        comment(OPERATOR_AUTHOR, "Card journal"),
    ];
    let polled = harness.board.poll(None).unwrap().cards.pop().unwrap();
    assert_eq!(polled.body, card.body);
    assert_eq!(polled.comments, expected);
    assert_eq!(harness.board.lint_target(card.id).unwrap(), polled);
}

#[test]
fn linked_prompt_context_rejects_untrusted_issue_authors_and_editors() {
    let harness = StoreHarness::new();
    let card = card(1, Column::Ready, "true");
    let mut issue = issue();
    issue.author = Some("stranger".into());
    issue.comments_json = json!([
        {"author": "stranger", "editor": null, "body": "Stranger's comment"},
        {"author": "Trusted", "editor": "stranger", "body": "Stranger's edit"},
        {"author": "Collaborator", "editor": null, "body": "Allowed comment"},
    ])
    .to_string();
    harness.write(vec![create(&card, REPO, 10)]);
    harness.write(Vec::from(link(card.id, issue.clone(), true)));
    for (author, editor) in [("stranger", None), ("Trusted", Some("stranger"))] {
        issue.author = Some(author.into());
        issue.editor = editor.map(str::to_owned);
        harness.write(vec![Write::IssueCached {
            issue: Box::new(issue.clone()),
            require_link: true,
        }]);
        let polled = harness.board.poll(None).unwrap().cards.pop().unwrap();
        assert_eq!(polled.body, card.body);
        assert_eq!(
            polled.comments,
            [comment("Collaborator", "Allowed comment")]
        );
        assert_eq!(harness.board.lint_target(card.id).unwrap(), polled);
    }
}

#[test]
fn a_link_marked_not_inline_reports_nothing() {
    let harness = StoreHarness::new();
    let card = card(1, Column::Ready, "true");
    let mut issue = issue();
    issue.state = IssueState::Closed;
    harness.write(vec![create(&card, REPO, 10)]);
    harness.write(Vec::from(link(card.id, issue, false)));
    let polled = harness.board.poll(None).unwrap().cards.pop().unwrap();
    assert!(polled.comments.is_empty(), "{:?}", polled.comments);
    assert!(polled.closed);
    assert_eq!(harness.board.lint_target(card.id).unwrap(), polled);
}

#[test]
fn a_closed_issue_closes_an_unclaimed_card_only() {
    let harness = StoreHarness::new();
    let mut issue = issue();
    issue.state = IssueState::Closed;
    for (i, (column, closed)) in [
        (Column::Backlog, true),
        (Column::Ready, true),
        (Column::InProgress, false),
        (Column::Verify, false),
        (Column::Done, false),
        (Column::NeedsYou, false),
    ]
    .into_iter()
    .enumerate()
    {
        let card = card(i as u64 + 1, column, "true");
        harness.write(vec![create(&card, REPO, 10)]);
        harness.write(Vec::from(link(card.id, issue.clone(), true)));
        let polled = harness.board.poll(None).unwrap();
        assert_eq!(polled.card(card.id).unwrap().closed, closed, "{column:?}");
        assert_eq!(harness.board.lint_target(card.id).unwrap().closed, closed);
    }
}

#[test]
fn two_cards_of_one_issue_both_report_it() {
    let harness = StoreHarness::new();
    let first = card(1, Column::Ready, "true");
    let second = card(2, Column::Backlog, "true");
    harness.write(vec![create(&first, REPO, 10), create(&second, REPO, 10)]);
    let mut issue = issue();
    harness.write(Vec::from(link(first.id, issue.clone(), true)));
    harness.write(Vec::from(link(second.id, issue.clone(), true)));
    let original = harness.board.poll(None).unwrap();
    issue.body = "Keep every version.".into();
    harness.write(vec![Write::IssueCached {
        issue: Box::new(issue),
        require_link: true,
    }]);
    let refreshed = harness.board.poll(Some(&original.cursor)).unwrap();
    for id in [first.id, second.id] {
        assert_eq!(
            original.card(id).unwrap().comments,
            [comment("Trusted", ISSUE_TEXT)]
        );
        assert_eq!(
            refreshed.card(id).unwrap().comments,
            [comment(
                "Trusted",
                "Linked issue synthetic-owner/upstream#42: Keep an audit trail\n\nKeep every version.",
            )]
        );
    }
}

impl Harness for StoreHarness {
    fn queue(&self) -> &dyn Queue {
        &self.board
    }

    fn proposals_have_draft_flag(&self) -> bool {
        false
    }

    fn user_writes(&mut self, cards: &[Card]) {
        let reader = self.store.reader();
        let previous: HashMap<_, _> = self.runtime.block_on(async {
            let live = reader.cards(Some(REPO), false).await.unwrap();
            let archived = reader.cards(Some(REPO), true).await.unwrap();
            live.into_iter()
                .chain(archived)
                .map(|row| (row.id, row))
                .collect()
        });
        let ids: HashSet<_> = cards.iter().map(|card| card.id.0).collect();
        let mut writes = Vec::new();
        let at_ms = now_ms();
        for row in previous.values() {
            if row.archived_ms.is_none() && !ids.contains(&row.id) {
                writes.push(archive(row.id, true, at_ms));
            }
        }
        for card in cards {
            let id = card.id.0;
            let row = previous.get(&id);
            if let Some(row) = row {
                if row.archived_ms.is_some() {
                    writes.push(archive(id, false, at_ms));
                }
                let title = (row.title != card.title).then(|| card.title.clone());
                let body = (row.body != card.body).then(|| card.body.clone());
                let labels = (row.labels != card.labels).then(|| card.labels.clone());
                if title.is_some() || body.is_some() || labels.is_some() {
                    writes.push(Write::CardEdited {
                        card: id,
                        title,
                        body,
                        labels,
                        repo: None,
                        actor: CardActor::User,
                        at_ms,
                    });
                }
                let column = store_column(card.column);
                if row.column != column {
                    writes.push(Write::CardMoved {
                        card: id,
                        column,
                        note: None,
                        actor: CardActor::User,
                        at_ms,
                    });
                }
            } else {
                writes.push(create(card, REPO, at_ms));
            }
            if row.is_some_and(|row| row.closed_ms.is_some()) != card.closed {
                writes.push(Write::CardClosed {
                    card: id,
                    closed: card.closed,
                    actor: CardActor::User,
                    at_ms,
                });
            }
            sync_comments(
                &mut writes,
                card,
                row.map_or(&[], |row| &row.comments),
                at_ms,
            );
        }
        // Place each card just before its successor, starting with the bottom of the board.
        let mut before = None;
        for card in cards.iter().rev() {
            writes.push(rank(card.id.0, before, at_ms));
            before = Some(card.id.0);
        }
        self.write(writes);
    }
}

fn sync_comments(writes: &mut Vec<Write>, card: &Card, previous: &[CardCommentRow], at_ms: i64) {
    let mut retained = HashSet::new();
    for (position, comment) in card.comments.iter().enumerate() {
        let unchanged = match &comment.key {
            Some(key) => previous
                .iter()
                .find(|row| row.key.as_deref() == Some(key))
                .is_some_and(|row| {
                    assert_eq!(row.author, comment.author);
                    retained.insert(row.id);
                    marker::without(key, &row.body) == comment.body
                }),
            None => previous
                .get(position)
                .filter(|row| {
                    row.key.is_none() && row.author == comment.author && row.body == comment.body
                })
                .is_some_and(|row| retained.insert(row.id)),
        };
        if !unchanged {
            writes.push(Write::CardCommented {
                card: card.id.0,
                author: comment.author.clone(),
                key: comment.key.clone(),
                body: comment.body.clone(),
                upsert: comment.key.is_some(),
                actor: CardActor::User,
                at_ms,
            });
        }
    }
    for row in previous {
        if !retained.contains(&row.id) {
            writes.push(remove_comment(card.id.0, row.id, at_ms));
        }
    }
}

macro_rules! suite_tests {
    ($($test:ident),+ $(,)?) => {
        $(
            #[test]
            fn $test() {
                let name = stringify!($test).strip_prefix("suite_").unwrap();
                let (_, check) = CHECKS.iter().find(|(check, _)| *check == name).unwrap();
                check(&mut StoreHarness::new());
            }
        )+
    };
}

suite_tests!(
    suite_edit_addition_and_reorder_appear_in_the_next_poll,
    suite_a_reorder_alone_appears_in_the_next_poll,
    suite_comment_replayed_with_one_key_leaves_one_comment,
    suite_upsert_replayed_with_one_key_leaves_one_comment,
    suite_upsert_recreates_a_deleted_comment,
    suite_a_sticky_deleted_twice_is_recreated_once,
    suite_a_deleted_comment_is_not_posted_again,
    suite_a_body_with_its_marker_keeps_one_marker,
    suite_project_is_idempotent,
    suite_unknown_items_and_keys_are_refused,
    suite_lint_target_reads_the_live_card,
    suite_remove_label_is_idempotent,
    suite_add_label_is_idempotent,
    suite_a_closed_card_is_read_closed,
    suite_one_key_is_one_draft,
);

#[test]
fn a_board_serves_only_its_repositorys_cards() {
    let harness = StoreHarness::new();
    let alpha = card(1, Column::Ready, "true");
    let beta = card(2, Column::Ready, "true");
    let inbox = card(3, Column::Backlog, "true");
    let at_ms = now_ms();
    harness.write(vec![
        create(&alpha, REPO, at_ms),
        create(&beta, "beta", at_ms),
        create(&inbox, "", at_ms),
    ]);
    let beta_board = make_board(&harness.store, &harness.runtime, "beta");
    for (board, own, other) in [
        (&harness.board, &alpha, &beta),
        (&beta_board, &beta, &alpha),
    ] {
        assert_eq!(
            board.poll(None).unwrap().cards.as_slice(),
            std::slice::from_ref(own)
        );
        for id in [other.id, inbox.id] {
            let before = harness.row(id);
            assert!(
                matches!(board.lint_target(id), Err(QueueError::NotFound(missing)) if missing == id)
            );
            for result in [
                board.project(id, Owned::Done, Some("done")),
                board.comment(id, "body", "key"),
                board.upsert_comment(id, "key", "body"),
                board.add_label(id, "restart"),
                board.remove_label(id, "restart"),
            ] {
                assert!(matches!(result, Err(QueueError::NotFound(missing)) if missing == id));
            }
            assert_eq!(harness.row(id), before);
        }
    }
}

#[test]
fn the_board_order_is_the_identitys_rank() {
    let mut harness = StoreHarness::new();
    harness.user_writes(&[
        card(1, Column::Ready, "true"),
        card(2, Column::Ready, "true"),
    ]);
    let first = harness.board.poll(None).unwrap();
    assert_eq!(first.added, [ItemId(1), ItemId(2)]);
    harness.write(vec![rank(2, Some(1), now_ms())]);
    let second = harness.board.poll(Some(&first.cursor)).unwrap();
    assert_eq!(
        second.cards.iter().map(|card| card.id).collect::<Vec<_>>(),
        [ItemId(2), ItemId(1)]
    );
    assert_eq!(second.reordered, [Column::Ready]);
}

#[test]
fn an_archived_card_leaves_the_board() {
    let mut harness = StoreHarness::new();
    let card = card(1, Column::Ready, "true");
    let item = card.id;
    harness.user_writes(&[card]);
    let first = harness.board.poll(None).unwrap();
    harness.write(vec![archive(item.0, true, now_ms())]);
    let second = harness.board.poll(Some(&first.cursor)).unwrap();
    assert_eq!(second.removed, [item]);
    assert_eq!(second.cards, Vec::<Card>::new());
    assert!(matches!(
        harness.board.lint_target(item),
        Err(QueueError::NotFound(_))
    ));
    assert!(matches!(
        harness.board.project(item, Owned::Done, None),
        Err(QueueError::NotFound(_))
    ));
}

#[test]
fn a_draft_is_one_backlog_card_per_key() {
    let harness = StoreHarness::new();
    let key = "proposal:one";
    let body = marker::embed(key, "A proposal body");
    let first = harness.board.create_draft(key, "Proposal", &body).unwrap();
    let again = harness
        .board
        .create_draft(key, "Another title", "Another body")
        .unwrap();
    assert_eq!(first, again);
    let id = first.item.unwrap();
    assert_eq!(first.card_key, format!("C-{}", id.0));
    let row = harness.row(id);
    assert_eq!(row.repo, REPO);
    assert_eq!(row.origin, CardOrigin::Heat);
    assert_eq!(row.origin_key.as_deref(), Some(key));
    assert_eq!(row.title, "Proposal");
    assert_eq!(row.body, body);
    let other = make_board(&harness.store, &harness.runtime, "beta");
    assert!(
        matches!(other.create_draft(key, "Other", "Other body"), Err(QueueError::NotFound(missing)) if missing == id)
    );
    assert_eq!(harness.row(id), row);
    let board = harness.board.poll(None).unwrap();
    assert_eq!(board.cards.len(), 1);
    assert_eq!(board.cards[0].column, Column::Backlog);
    assert!(!board.cards[0].draft);
}

#[test]
fn the_keyed_comments_survive_a_reopen() {
    let mut harness = StoreHarness::new();
    let item = ItemId(1);
    let key = "report:1";
    harness.user_writes(&[card(item.0, Column::InProgress, "true")]);
    harness.board.comment(item, "Claimed.", "claim:1").unwrap();
    harness.board.upsert_comment(item, key, "Running.").unwrap();
    let row = harness.row(item);
    let sticky = row
        .comments
        .iter()
        .find(|row| row.key.as_deref() == Some(key))
        .unwrap();
    harness.remove_comment(item, sticky.id);

    let harness = harness.reopen();
    let updated = marker::embed(key, "Verifying.");
    harness.board.upsert_comment(item, key, &updated).unwrap();
    let row = harness.row(item);
    assert_eq!(row.comments.len(), 2);
    let revived = &row.comments[1];
    assert_eq!(revived.id, sticky.id);
    assert_eq!(revived.author, AUTHOR);
    assert_eq!(revived.body, updated);
    assert_eq!(revived.recreated, 1);
    harness.remove_comment(item, revived.id);

    let harness = harness.reopen();
    harness.board.upsert_comment(item, key, "Done.").unwrap();
    let comments = harness.board.lint_target(item).unwrap().comments;
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].key.as_deref(), Some("claim:1"));
    assert_eq!(comments[0].body, "Claimed.");
}

#[test]
fn a_call_from_the_blocking_pool_and_from_a_thread_both_answer() {
    let mut harness = StoreHarness::new();
    harness.user_writes(&[card(1, Column::Ready, "true")]);
    let board = Arc::new(make_board(&harness.store, &harness.runtime, REPO));
    let blocking_board = Arc::clone(&board);
    let first = harness
        .runtime
        .block_on(super::super::blocking(move || blocking_board.poll(None)))
        .unwrap();
    let second = std::thread::spawn(move || board.poll(None))
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(second.added, [ItemId(1)]);
}
