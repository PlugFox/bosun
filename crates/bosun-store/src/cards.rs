//! The identity's board (#300, #322, migration 39).
//!
//! Cards are shown as C-12, with one increasing id counter per identity. An import keeps its
//! explicit id if it is free and raises the counter when needed. A creation key makes retries
//! no-ops, and a separate, unique origin key identifies a daemon proposal or follow-up. Read a
//! creation back with [`Reader::card_by_key`].
//!
//! A card stores its title, the body including its fenced `bosun` block, fixed board column,
//! daemon note, labels, origin and lifecycle timestamps. Its repository is the configuration
//! name, empty only for a Backlog inbox card. New cards go below every card of the identity.
//! Ranking puts a card before another or at the bottom and renumbers all ranks in the same
//! transaction, across repositories, columns and archived cards.
//!
//! Each change and its append-only event are part of the writer's transaction. Events record
//! the actor, UTC millisecond time and details of the change. Title and body edits increment
//! the revision once. An unchanged edit writes nothing, and a same-column move updates only
//! the note. Closing and archiving are independent and reversible. A write that names a
//! missing card is refused.
//!
//! The journal keeps removed comments as tombstones. A plain keyed post can appear only once,
//! even after removal. An upsert can replace the body or revive a removed row once. The row's
//! key and recreation count survive a restart. Unkeyed comments each get their own row.
//!
//! [`Reader::cards`] returns either shown or archived cards in board order, optionally filtered
//! by repository. It and the lookups by id, creation key and origin key include the live
//! journal in chronological order. [`Reader::card_events`] reads the history oldest first.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use bosun_core::{Ctx, Event, Item, ItemId, UserCommand, step};
use serde_json::{Value, json};
use sqlx::sqlite::SqliteConnection;

use crate::error::{Error, from_db, to_db};
use crate::read::Reader;
use crate::work::{NewItem, write as work};

macro_rules! card_enum {
    ($(#[$doc:meta])* pub enum $name:ident { $($variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $($variant),+
        }

        impl $name {
            /// The spelling stored in the database.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }

            /// Parses the stored spelling, returning `None` for an unknown value.
            #[must_use]
            pub fn parse(value: &str) -> Option<Self> {
                match value {
                    $($text => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

pub(crate) mod links;
pub(crate) mod page;
pub(crate) mod placement;
pub(crate) mod summary;

card_enum! {
    /// The six columns of the identity's board.
    pub enum CardColumn {
        Backlog = "backlog",
        Ready = "ready",
        InProgress = "in_progress",
        Verify = "verify",
        Done = "done",
        NeedsYou = "needs_you",
    }
}

card_enum! {
    /// How a card came to be on the board.
    pub enum CardOrigin {
        User = "user",
        Import = "import",
        Heat = "heat",
        FollowUp = "follow-up",
    }
}

card_enum! {
    /// Who made a change recorded in the card's history.
    pub enum CardActor {
        User = "user",
        Bosun = "bosun",
        Session = "session",
        Import = "import",
    }
}

card_enum! {
    /// A change recorded in a card's history.
    pub enum CardEventKind {
        Created = "created",
        Edited = "edited",
        Moved = "moved",
        Ranked = "ranked",
        Labelled = "labelled",
        Commented = "commented",
        Closed = "closed",
        Reopened = "reopened",
        Archived = "archived",
        Restored = "restored",
        Linked = "linked",
        Unlinked = "unlinked",
    }
}

/// A creation to be replayed under its caller's key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCard {
    pub key: String,
    /// An import's original number, or `None` to allocate the next id.
    pub id: Option<u64>,
    /// The repository's configuration name. An inbox card uses an empty name.
    pub repo: String,
    pub title: String,
    pub body: String,
    pub column: CardColumn,
    pub labels: Vec<String>,
    pub origin: CardOrigin,
    pub origin_key: Option<String>,
    pub actor: CardActor,
    pub at_ms: i64,
}

/// A card and the data that must be copied in the transaction that assigns its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedCard {
    pub card: NewCard,
    pub migrated_from: Option<u64>,
    pub closed: bool,
    pub comments: Vec<ImportedComment>,
    /// Create a manually closed item if this card has no item history.
    pub done: bool,
}

/// A source comment copied verbatim into the imported card's journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedComment {
    pub author: String,
    pub key: Option<String>,
    pub body: String,
}

/// A card and its live comments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardRow {
    pub id: u64,
    pub key: String,
    pub repo: String,
    pub title: String,
    pub body: String,
    pub column: CardColumn,
    pub rank: i64,
    pub labels: Vec<String>,
    pub note: Option<String>,
    pub origin: CardOrigin,
    pub origin_key: Option<String>,
    pub revision: u64,
    pub closed_ms: Option<i64>,
    pub archived_ms: Option<i64>,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub comments: Vec<CardCommentRow>,
}

/// A row in a card's journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardCommentRow {
    pub id: u64,
    pub card_id: u64,
    pub author: String,
    pub key: Option<String>,
    pub body: String,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub removed_ms: Option<i64>,
    pub recreated: u64,
}

/// One entry in the append-only card history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardEventRow {
    pub id: u64,
    pub card_id: u64,
    pub kind: CardEventKind,
    pub actor: CardActor,
    pub detail_json: String,
    pub at_ms: i64,
}

/// A backup image of one card, including the removed journal rows and its history.
/// The card id is portable. The creation key and the journal and event row ids are local.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardImage {
    pub card: CardRow,
    pub events: Vec<CardEventRow>,
}

impl CardEventRow {
    /// The legacy item key in a renumbered card's creation event.
    #[must_use]
    pub fn migrated_from(&self) -> Option<String> {
        if self.kind != CardEventKind::Created {
            return None;
        }
        let detail: Value = serde_json::from_str(&self.detail_json).ok()?;
        detail.get("migrated_from")?.as_str().map(str::to_owned)
    }

    /// Whether this edit changed the body.
    #[must_use]
    pub fn edited_body(&self) -> bool {
        self.kind == CardEventKind::Edited
            && serde_json::from_str::<Value>(&self.detail_json).is_ok_and(|detail| {
                detail["fields"]
                    .as_array()
                    .is_some_and(|fields| fields.iter().any(|field| field == "body"))
            })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Change {
    pub actor: CardActor,
    pub at_ms: i64,
}

impl Change {
    async fn touch(&self, conn: &mut SqliteConnection, card: i64) -> Result<(), Error> {
        sqlx::query!(
            "UPDATE card SET updated_ms = ? WHERE id = ?",
            self.at_ms,
            card
        )
        .execute(conn)
        .await?;
        Ok(())
    }

    async fn record(
        &self,
        conn: &mut SqliteConnection,
        card: i64,
        kind: CardEventKind,
        detail: &Value,
    ) -> Result<(), Error> {
        insert_event(
            conn,
            card,
            kind,
            self.actor,
            &detail.to_string(),
            self.at_ms,
        )
        .await
    }
}

async fn insert_event(
    conn: &mut SqliteConnection,
    card: i64,
    kind: CardEventKind,
    actor: CardActor,
    detail: &str,
    at_ms: i64,
) -> Result<(), Error> {
    let kind = kind.as_str();
    let actor = actor.as_str();
    sqlx::query!(
        "INSERT INTO card_event (card_id, kind, actor, detail_json, at_ms)
             VALUES (?, ?, ?, ?, ?)",
        card,
        kind,
        actor,
        detail,
        at_ms,
    )
    .execute(conn)
    .await?;
    Ok(())
}

fn write_id(id: u64) -> Result<i64, Error> {
    to_db(id, "the card id")
        .map_err(|_| Error::Refused(format!("card C-{id} is outside the database id range")))
}

fn missing_card(card: i64) -> Error {
    Error::Refused(format!("card C-{card} does not exist"))
}

async fn require_card(conn: &mut SqliteConnection, card: i64) -> Result<(), Error> {
    sqlx::query_scalar!("SELECT id FROM card WHERE id = ?", card)
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| missing_card(card))?;
    Ok(())
}

/// Checks the card's routing inside the same transaction as the queued writes.
pub(crate) async fn require_on_board(
    conn: &mut SqliteConnection,
    card: u64,
    repo: &str,
) -> Result<(), Error> {
    let id = to_db(card, "the card id").map_err(|_| Error::CardNotOnBoard(card))?;
    sqlx::query_scalar!(
        "SELECT id FROM card WHERE id = ? AND repo = ? AND repo != '' AND archived_ms IS NULL",
        id,
        repo,
    )
    .fetch_optional(conn)
    .await?
    .ok_or(Error::CardNotOnBoard(card))?;
    Ok(())
}

fn validate_title(title: &str) -> Result<(), Error> {
    if title.is_empty() {
        return Err(Error::Refused("a card needs a title".into()));
    }
    Ok(())
}

fn validate_repo(repo: &str, column: CardColumn) -> Result<(), Error> {
    if repo.is_empty() && column != CardColumn::Backlog {
        return Err(Error::Refused(
            "a card outside Backlog needs a repository".into(),
        ));
    }
    Ok(())
}

fn read_column(column: &str) -> Result<CardColumn, Error> {
    CardColumn::parse(column).ok_or_else(|| Error::Corrupt(format!("card column {column:?}")))
}

fn read_labels(labels: &str) -> Result<Vec<String>, Error> {
    serde_json::from_str(labels).map_err(|e| Error::Corrupt(format!("card labels: {e}")))
}

pub(crate) async fn create(
    conn: &mut SqliteConnection,
    new: &NewCard,
    migrated_from: Option<u64>,
) -> Result<Option<u64>, Error> {
    let existing = sqlx::query_scalar!("SELECT id FROM card WHERE card_key = ?", new.key)
        .fetch_optional(&mut *conn)
        .await?;
    // Mutant (`mutant_store_card_key_twice`): a replay gets a fresh key and creates another card.
    let replay = existing.is_some() && bosun_mutant::mutant!("mutant_store_card_key_twice");
    if existing.is_some() && !replay {
        return Ok(None);
    }
    let id = new.id.map(write_id).transpose()?;
    validate_title(&new.title)?;
    validate_repo(&new.repo, new.column)?;
    if let Some(key) = &new.origin_key
        && sqlx::query_scalar!("SELECT id FROM card WHERE origin_key = ?", key)
            .fetch_optional(&mut *conn)
            .await?
            .is_some()
    {
        return Err(Error::Refused(format!(
            "a card with origin key {key:?} exists"
        )));
    }

    let column = new.column.as_str();
    let origin = new.origin.as_str();
    let labels = json!(new.labels).to_string();
    let title_folded = page::fold_title(&new.title);
    // Mutant (`mutant_store_card_explicit_id_overwrites`): an import overwrites an occupied id.
    let overwrite = bosun_mutant::mutant!("mutant_store_card_explicit_id_overwrites");
    let card = sqlx::query_scalar!(
        r#"INSERT INTO card (id, card_key, repo, title, title_folded, body, column_name, rank, labels_json,
                            origin, origin_key, created_ms, updated_ms)
           VALUES (?, CASE WHEN ? THEN lower(hex(randomblob(16))) ELSE ? END, ?, ?, ?, ?, ?,
                   (SELECT coalesce(max(rank), 0) + 1 FROM card), ?, ?, ?, ?, ?)
           ON CONFLICT (id) DO UPDATE SET card_key = excluded.card_key, repo = excluded.repo,
               title = excluded.title, title_folded = excluded.title_folded, body = excluded.body,
               column_name = excluded.column_name, completed_ms = NULL,
               rank = excluded.rank, labels_json = excluded.labels_json, note = NULL,
               origin = excluded.origin, origin_key = excluded.origin_key, revision = 1,
               closed_ms = NULL, archived_ms = NULL, created_ms = excluded.created_ms,
               updated_ms = excluded.updated_ms
           WHERE ?
           RETURNING id AS "id!: i64""#,
        id,
        replay,
        new.key,
        new.repo,
        new.title,
        title_folded,
        new.body,
        column,
        labels,
        origin,
        new.origin_key,
        new.at_ms,
        new.at_ms,
        overwrite,
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| Error::Refused(format!("card C-{} already exists", id.unwrap_or_default())))?;
    let mut detail = json!({ "column": column });
    if let Some(old) = migrated_from {
        detail["migrated_from"] = json!(format!("{}#{old}", new.repo));
    }
    Change {
        actor: new.actor,
        at_ms: new.at_ms,
    }
    .record(conn, card, CardEventKind::Created, &detail)
    .await?;
    Ok(Some(from_db(card, "the card id")?))
}

pub(crate) async fn import(
    conn: &mut SqliteConnection,
    repo_key: &str,
    source: &[ImportedCard],
) -> Result<(), Error> {
    if let Some(copy) = source.iter().find(|copy| copy.card.id.is_none()) {
        reserve_item_numbers(conn, &copy.card.repo).await?;
    }
    for copy in source {
        let new = &copy.card;
        let Some(id) = create(conn, new, copy.migrated_from).await? else {
            continue;
        };
        let change = Change {
            actor: new.actor,
            at_ms: new.at_ms,
        };
        if copy.closed {
            close(conn, id, true, change).await?;
        }
        for entry in &copy.comments {
            comment(
                conn,
                id,
                &entry.author,
                entry.key.as_deref(),
                &entry.body,
                false,
                change,
            )
            .await?;
        }
        if copy.done {
            ensure_done_item(conn, new, repo_key, id).await?;
        }
    }
    Ok(())
}

pub(crate) async fn restore(conn: &mut SqliteConnection, image: &CardImage) -> Result<(), Error> {
    let card = &image.card;
    let id = write_id(card.id)?;
    let key = format!("restore:{id}");
    let column = card.column.as_str();
    let origin = card.origin.as_str();
    let labels = json!(card.labels).to_string();
    let title_folded = page::fold_title(&card.title);
    let revision = to_db(card.revision, "the card revision")?;
    validate_title(&card.title)?;
    validate_repo(&card.repo, card.column)?;

    // Mutant (`mutant_card_restore_overwrites`): replace an occupied id and its history.
    if bosun_mutant::mutant!("mutant_card_restore_overwrites") {
        sqlx::query("DELETE FROM card_comment WHERE card_id = ?")
            .bind(id)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM card_event WHERE card_id = ?")
            .bind(id)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM card WHERE id = ?")
            .bind(id)
            .execute(&mut *conn)
            .await?;
    }

    let inserted = sqlx::query!(
        "INSERT INTO card (id, card_key, repo, title, title_folded, body, column_name, rank, labels_json, note,
                           origin, origin_key, revision, closed_ms, archived_ms, created_ms, updated_ms)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(id) DO NOTHING",
        id,
        key,
        card.repo,
        card.title,
        title_folded,
        card.body,
        column,
        card.rank,
        labels,
        card.note,
        origin,
        card.origin_key,
        revision,
        card.closed_ms,
        card.archived_ms,
        card.created_ms,
        card.updated_ms,
    )
    .execute(&mut *conn)
    .await?;
    if inserted.rows_affected() == 0 {
        return Err(Error::Refused(format!("card C-{id} already exists")));
    }
    for entry in &card.comments {
        let recreated = to_db(entry.recreated, "the comment recreation count")?;
        sqlx::query!(
            "INSERT INTO card_comment (card_id, author, comment_key, body, created_ms, updated_ms,
                                       removed_ms, recreated) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            id,
            entry.author,
            entry.key,
            entry.body,
            entry.created_ms,
            entry.updated_ms,
            entry.removed_ms,
            recreated,
        )
        .execute(&mut *conn)
        .await?;
    }
    for event in &image.events {
        insert_event(
            conn,
            id,
            event.kind,
            event.actor,
            &event.detail_json,
            event.at_ms,
        )
        .await?;
    }
    let at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or_default();
    insert_event(
        conn,
        id,
        CardEventKind::Restored,
        CardActor::Import,
        "{}",
        at_ms,
    )
    .await
}

/// Old item history can predate the card counter. Keep its numbers reserved when a board
/// moves under new ids, including for later allocations after the old queue is retired.
async fn reserve_item_numbers(conn: &mut SqliteConnection, repo: &str) -> Result<(), Error> {
    let prefix = format!("{repo}#");
    let end = format!("{repo}$");
    let keys: Vec<String> =
        sqlx::query_scalar("SELECT item_key FROM item WHERE item_key >= ? AND item_key < ?")
            .bind(&prefix)
            .bind(end)
            .fetch_all(&mut *conn)
            .await?;
    if let Some(highest) = keys
        .iter()
        .filter_map(|key| key.strip_prefix(&prefix)?.parse::<i64>().ok())
        .filter(|number| *number > 0)
        .max()
    {
        // SQLite creates this row on the first regular insert. An import can be the first
        // to allocate, so initialize the sequence too when it has no row yet.
        sqlx::query(
            "INSERT INTO sqlite_sequence (name, seq)
             SELECT 'card', ? WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'card')",
        )
        .bind(highest)
        .execute(&mut *conn)
        .await?;
        sqlx::query("UPDATE sqlite_sequence SET seq = ? WHERE name = 'card' AND seq < ?")
            .bind(highest)
            .bind(highest)
            .execute(conn)
            .await?;
    }
    Ok(())
}

async fn ensure_done_item(
    conn: &mut SqliteConnection,
    card: &NewCard,
    repo_key: &str,
    id: u64,
) -> Result<(), Error> {
    let item = ItemId::new(format!("{}#{id}", card.repo));
    match work::item_id(conn, &item).await {
        Ok(_) => return Ok(()),
        Err(Error::UnknownItem(_)) => {}
        Err(error) => return Err(error),
    }
    let at_ms = card.at_ms;
    let stepped = step(
        &Item::new(item.clone()),
        &Event::User(UserCommand::ManualDone),
        &Ctx::at(at_ms),
    )
    .ok_or_else(|| Error::Refused(format!("could not close new item {item}")))?;
    work::upsert_item(
        conn,
        &NewItem {
            item,
            name: card.repo.clone(),
            repo: repo_key.to_owned(),
            card_key: Some(id.to_string()),
            at_ms,
        },
    )
    .await?;
    work::record_transition(conn, &stepped, at_ms).await
}

pub(crate) enum LabelEdit<'a> {
    Replace(&'a [String]),
    Set { label: &'a str, present: bool },
}

impl LabelEdit<'_> {
    fn apply(self, mut old: Vec<String>) -> Option<Vec<String>> {
        match self {
            Self::Replace(labels) => (labels != old).then(|| labels.to_vec()),
            Self::Set {
                label,
                present: true,
            } => {
                if old.iter().any(|existing| existing == label) {
                    return None;
                }
                old.push(label.to_owned());
                Some(old)
            }
            Self::Set {
                label,
                present: false,
            } => {
                let before = old.len();
                old.retain(|existing| existing != label);
                (old.len() != before).then_some(old)
            }
        }
    }
}

pub(crate) async fn edit(
    conn: &mut SqliteConnection,
    card: u64,
    title: Option<&str>,
    body: Option<&str>,
    labels: Option<LabelEdit<'_>>,
    repo: Option<&str>,
    change: Change,
) -> Result<(), Error> {
    let card = write_id(card)?;
    let old = sqlx::query!(
        "SELECT title, body, labels_json, repo, column_name FROM card WHERE id = ?",
        card,
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| missing_card(card))?;
    let old_labels = read_labels(&old.labels_json)?;
    let title = title.filter(|value| *value != old.title);
    let body = body.filter(|value| *value != old.body);
    let labels = labels.and_then(|edit| edit.apply(old_labels));
    let repo = repo.filter(|value| *value != old.repo);
    let fields = [
        title.map(|_| "title"),
        body.map(|_| "body"),
        labels.as_ref().map(|_| "labels"),
        repo.map(|_| "repo"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    if fields.is_empty() {
        return Ok(());
    }
    if let Some(title) = title {
        validate_title(title)?;
    }
    if let Some(repo) = repo {
        validate_repo(repo, read_column(&old.column_name)?)?;
    }
    let labels = labels.map(|labels| json!(labels).to_string());
    let title_folded = title.map(page::fold_title);
    let bump = title.is_some() || body.is_some();
    let revision = sqlx::query_scalar!(
        r#"UPDATE card SET title = coalesce(?, title), body = coalesce(?, body),
                           title_folded = coalesce(?, title_folded),
                           labels_json = coalesce(?, labels_json), repo = coalesce(?, repo),
                           revision = revision + ?, updated_ms = ?
           WHERE id = ? RETURNING revision AS "revision!: i64""#,
        title,
        body,
        title_folded,
        labels,
        repo,
        bump,
        change.at_ms,
        card,
    )
    .fetch_one(&mut *conn)
    .await?;
    let kind = if fields == ["labels"] {
        CardEventKind::Labelled
    } else {
        CardEventKind::Edited
    };
    change
        .record(
            conn,
            card,
            kind,
            &json!({ "fields": fields, "revision": revision }),
        )
        .await
}

pub(crate) async fn move_card(
    conn: &mut SqliteConnection,
    card: u64,
    column: CardColumn,
    note: Option<&str>,
    change: Change,
) -> Result<(), Error> {
    let card = write_id(card)?;
    let old = sqlx::query!(
        "SELECT repo, column_name, note FROM card WHERE id = ?",
        card
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| missing_card(card))?;
    validate_repo(&old.repo, column)?;
    let column = column.as_str();
    let moved = old.column_name != column;
    if moved || old.note.as_deref() != note {
        sqlx::query!(
            "UPDATE card SET column_name = ?, note = ?,
                             updated_ms = CASE WHEN ? THEN ? ELSE updated_ms END
             WHERE id = ?",
            column,
            note,
            moved,
            change.at_ms,
            card,
        )
        .execute(&mut *conn)
        .await?;
    }
    // Mutant (`mutant_store_card_event_skipped`): moving a card skips its history entry.
    if moved && !bosun_mutant::mutant!("mutant_store_card_event_skipped") {
        change
            .record(
                conn,
                card,
                CardEventKind::Moved,
                &json!({ "from": old.column_name, "to": column }),
            )
            .await?;
    }
    Ok(())
}

/// The requested placement of a card within one live column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardRankGuard {
    pub column: CardColumn,
    pub anchor: u64,
    pub after: bool,
}

pub(crate) async fn rank(
    conn: &mut SqliteConnection,
    card: u64,
    before: Option<u64>,
    guard: Option<CardRankGuard>,
    change: Change,
) -> Result<(), Error> {
    // Mutant (`mutant_night_web_rank_ignores_column`): reorder against the whole identity.
    let scope = guard.filter(|_| !bosun_mutant::mutant!("mutant_night_web_rank_ignores_column"));
    if let Some(guard) = scope
        && (!matches!(guard.column, CardColumn::Backlog | CardColumn::Ready)
            || guard.anchor == card)
    {
        return Err(Error::CardRankConflict);
    }
    let conflict = |error| scope.map_or(error, |_| Error::CardRankConflict);
    let card = write_id(card).map_err(conflict)?;
    let anchor = guard.map(|guard| guard.anchor).or(before);
    let anchor = anchor.map(write_id).transpose().map_err(conflict)?;
    let target = match anchor {
        Some(id) if guard.is_some_and(|guard| guard.after) => RankTarget::After(id),
        Some(id) => RankTarget::Before(id),
        None => RankTarget::Bottom,
    };
    rank_within(conn, card, scope.map(|guard| guard.column), target, change).await
}

#[derive(Clone, Copy)]
enum RankTarget {
    Before(i64),
    After(i64),
    Top,
    Bottom,
}

async fn rank_within(
    conn: &mut SqliteConnection,
    card: i64,
    scope: Option<CardColumn>,
    target: RankTarget,
    change: Change,
) -> Result<(), Error> {
    let conflict = |error| scope.map_or(error, |_| Error::CardRankConflict);
    let column = scope.map(CardColumn::as_str);
    // The writer's connection belongs to the selected identity. Only this transaction's
    // live rows in the expected column can supply the card and anchor for a guarded reorder.
    let mut rows = sqlx::query!(
        "SELECT id, rank FROM card
         WHERE (? IS NULL OR (column_name = ? AND archived_ms IS NULL))
         ORDER BY rank, id",
        column,
        column,
    )
    .fetch_all(&mut *conn)
    .await?;
    let from = rows
        .iter()
        .position(|row| row.id == card)
        .ok_or_else(|| conflict(missing_card(card)))?;
    // Keep the column's existing rank slots when distinct. Imported ties need new slots for
    // the requested order to survive the ID tie-break. Only these column rows get new ranks.
    let slots = scope
        .map(|_| rows.iter().map(|row| row.rank).collect::<Vec<_>>())
        .filter(|slots| slots.windows(2).all(|pair| pair[0] != pair[1]));
    let before = if matches!(target, RankTarget::Before(id) | RankTarget::After(id) if id == card) {
        Some(card)
    } else {
        let row = rows.remove(from);
        let to = match target {
            RankTarget::Top => 0,
            RankTarget::Bottom => rows.len(),
            RankTarget::Before(id) | RankTarget::After(id) => {
                let index = rows
                    .iter()
                    .position(|row| row.id == id)
                    .ok_or_else(|| conflict(missing_card(id)))?;
                index + usize::from(matches!(target, RankTarget::After(_)))
            }
        };
        let before = rows.get(to).map(|row| row.id);
        rows.insert(to, row);
        before
    };
    for (rank, row) in slots.into_iter().flatten().chain(1_i64..).zip(rows) {
        if rank != row.rank {
            sqlx::query!("UPDATE card SET rank = ? WHERE id = ?", rank, row.id)
                .execute(&mut *conn)
                .await?;
        }
    }
    change.touch(conn, card).await?;
    change
        .record(
            conn,
            card,
            CardEventKind::Ranked,
            &json!({ "before": before }),
        )
        .await
}

pub(crate) async fn close(
    conn: &mut SqliteConnection,
    card: u64,
    closed: bool,
    change: Change,
) -> Result<(), Error> {
    let card = write_id(card)?;
    let closed_ms = closed.then_some(change.at_ms);
    let updated = sqlx::query!(
        "UPDATE card SET closed_ms = ?, updated_ms = ?
         WHERE id = ? AND (closed_ms IS NOT NULL) <> ?",
        closed_ms,
        change.at_ms,
        card,
        closed,
    )
    .execute(&mut *conn)
    .await?;
    if updated.rows_affected() == 0 {
        return require_card(conn, card).await;
    }
    let kind = if closed {
        CardEventKind::Closed
    } else {
        CardEventKind::Reopened
    };
    change.record(conn, card, kind, &json!({})).await
}

pub(crate) async fn archive_observed(
    conn: &mut SqliteConnection,
    identity: &str,
    card: u64,
    archived: bool,
    guard: &str,
    at_ms: i64,
) -> Result<(), Error> {
    let id = write_id(card).map_err(|_| Error::CardArchiveConflict)?;
    let row = find_stored_card(conn, Some(id), None, None)
        .await?
        .ok_or(Error::CardArchiveConflict)?;
    if row.column_name != CardColumn::Done.as_str()
        || row.archived_ms.is_some() == archived
        || !placement::item_allows_card_change(conn, &row, &["done", "cancelled", "needs_you"])
            .await?
    {
        return Err(Error::CardArchiveConflict);
    }
    // Mutant (`mutant_expand_history_archive_ignores_state_guard`): accept a stale archive observation.
    if !(archived && bosun_mutant::mutant!("mutant_expand_history_archive_ignores_state_guard"))
        && placement::placement_guard(conn, identity, &row).await? != guard
    {
        return Err(Error::CardArchiveConflict);
    }
    let change = Change {
        actor: CardActor::User,
        at_ms,
    };
    archive(conn, card, archived, change).await?;
    // Mutant (`mutant_expand_history_restore_promotes_to_ready`): make a restored card runnable.
    if !archived && bosun_mutant::mutant!("mutant_expand_history_restore_promotes_to_ready") {
        move_card(conn, card, CardColumn::Ready, row.note.as_deref(), change).await?;
    }
    Ok(())
}

pub(crate) async fn archive(
    conn: &mut SqliteConnection,
    card: u64,
    archived: bool,
    change: Change,
) -> Result<(), Error> {
    let card = write_id(card)?;
    let archived_ms = archived.then_some(change.at_ms);
    let updated = sqlx::query!(
        "UPDATE card SET archived_ms = ?, updated_ms = ?
         WHERE id = ? AND (archived_ms IS NOT NULL) <> ?",
        archived_ms,
        change.at_ms,
        card,
        archived,
    )
    .execute(&mut *conn)
    .await?;
    if updated.rows_affected() == 0 {
        return require_card(conn, card).await;
    }
    let kind = if archived {
        CardEventKind::Archived
    } else {
        CardEventKind::Restored
    };
    change.record(conn, card, kind, &json!({})).await
}

pub(crate) async fn comment(
    conn: &mut SqliteConnection,
    card: u64,
    author: &str,
    key: Option<&str>,
    body: &str,
    upsert: bool,
    change: Change,
) -> Result<(), Error> {
    let card = write_id(card)?;
    require_card(conn, card).await?;
    let existing = sqlx::query!(
        "SELECT id, body, removed_ms, recreated FROM card_comment
         WHERE card_id = ? AND comment_key = ?",
        card,
        key,
    )
    .fetch_optional(&mut *conn)
    .await?;
    let (id, action) = if let Some(old) = existing {
        let removed = old.removed_ms.is_some();
        // Mutant (`mutant_store_card_comment_reposted`): a plain post revives a removed comment.
        let repost = removed && bosun_mutant::mutant!("mutant_store_card_comment_reposted");
        if !(upsert || repost) || (removed && old.recreated != 0) || (!removed && old.body == body)
        {
            return Ok(());
        }
        sqlx::query!(
            "UPDATE card_comment SET body = ?, updated_ms = ?, removed_ms = NULL,
                                     recreated = recreated + ?,
                                     created_ms = CASE WHEN ? THEN ? ELSE created_ms END
             WHERE id = ?",
            body,
            change.at_ms,
            removed,
            removed,
            change.at_ms,
            old.id,
        )
        .execute(&mut *conn)
        .await?;
        (old.id, if removed { "recreated" } else { "edited" })
    } else {
        let id = sqlx::query!(
            "INSERT INTO card_comment (card_id, author, comment_key, body, created_ms, updated_ms)
             VALUES (?, ?, ?, ?, ?, ?)",
            card,
            author,
            key,
            body,
            change.at_ms,
            change.at_ms,
        )
        .execute(&mut *conn)
        .await?
        .last_insert_rowid();
        (id, "created")
    };
    change.touch(conn, card).await?;
    change
        .record(
            conn,
            card,
            CardEventKind::Commented,
            &json!({ "comment_id": id, "action": action }),
        )
        .await
}

pub(crate) async fn remove_comment(
    conn: &mut SqliteConnection,
    card: u64,
    comment: u64,
    change: Change,
) -> Result<(), Error> {
    let card = write_id(card)?;
    require_card(conn, card).await?;
    let comment = to_db(comment, "the comment id")?;
    let old = sqlx::query!(
        "SELECT removed_ms FROM card_comment WHERE card_id = ? AND id = ?",
        card,
        comment
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| Error::Refused(format!("card C-{card} has no comment {comment}")))?;
    if old.removed_ms.is_some() {
        return Ok(());
    }
    sqlx::query!(
        "UPDATE card_comment SET removed_ms = ?, updated_ms = ? WHERE id = ?",
        change.at_ms,
        change.at_ms,
        comment,
    )
    .execute(&mut *conn)
    .await?;
    change.touch(conn, card).await?;
    change
        .record(
            conn,
            card,
            CardEventKind::Commented,
            &json!({ "comment_id": comment, "action": "removed" }),
        )
        .await
}

struct StoredCard {
    id: i64,
    card_key: String,
    repo: String,
    title: String,
    body: String,
    column_name: String,
    rank: i64,
    labels_json: String,
    note: Option<String>,
    origin: String,
    origin_key: Option<String>,
    revision: i64,
    closed_ms: Option<i64>,
    archived_ms: Option<i64>,
    created_ms: i64,
    updated_ms: i64,
}

impl StoredCard {
    fn into_row(self, comments: Vec<CardCommentRow>) -> Result<CardRow, Error> {
        Ok(CardRow {
            id: from_db(self.id, "the card id")?,
            key: self.card_key,
            repo: self.repo,
            title: self.title,
            body: self.body,
            column: read_column(&self.column_name)?,
            rank: self.rank,
            labels: read_labels(&self.labels_json)?,
            note: self.note,
            origin: CardOrigin::parse(&self.origin)
                .ok_or_else(|| Error::Corrupt(format!("card origin {:?}", self.origin)))?,
            origin_key: self.origin_key,
            revision: from_db(self.revision, "the card revision")?,
            closed_ms: self.closed_ms,
            archived_ms: self.archived_ms,
            created_ms: self.created_ms,
            updated_ms: self.updated_ms,
            comments,
        })
    }
}

async fn find_stored_card(
    conn: &mut SqliteConnection,
    id: Option<i64>,
    key: Option<&str>,
    origin_key: Option<&str>,
) -> Result<Option<StoredCard>, Error> {
    Ok(sqlx::query_as!(
        StoredCard,
        "SELECT id, card_key, repo, title, body, column_name, rank, labels_json, note,
                    origin, origin_key, revision, closed_ms, archived_ms, created_ms, updated_ms
             FROM card WHERE id = coalesce(?, (SELECT id FROM card WHERE card_key = ?),
                                               (SELECT id FROM card WHERE origin_key = ?))",
        id,
        key,
        origin_key,
    )
    .fetch_optional(conn)
    .await?)
}

pub(crate) async fn require_unchanged(
    conn: &mut SqliteConnection,
    expected: &CardRow,
) -> Result<(), Error> {
    let id = write_id(expected.id)?;
    let row = find_stored_card(conn, Some(id), None, None)
        .await?
        .ok_or_else(|| missing_card(id))?;
    if row.repo != expected.repo
        || row.column_name != expected.column.as_str()
        || row.body != expected.body
        || read_labels(&row.labels_json)? != expected.labels
    {
        return Err(Error::Refused(format!(
            "card C-{id} changed while the request was being validated"
        )));
    }
    Ok(())
}

async fn live_comments(
    conn: &mut SqliteConnection,
    cards: &[StoredCard],
) -> Result<BTreeMap<i64, Vec<CardCommentRow>>, Error> {
    // One bound array keeps the query within SQLite's parameter limit for any board size.
    let ids = json!(cards.iter().map(|card| card.id).collect::<Vec<_>>()).to_string();
    comments_for(conn, &ids, false).await
}

async fn comments_for(
    conn: &mut SqliteConnection,
    ids: &str,
    include_removed: bool,
) -> Result<BTreeMap<i64, Vec<CardCommentRow>>, Error> {
    let rows = sqlx::query!(
        "SELECT id, card_id, author, comment_key, body, created_ms, updated_ms, removed_ms, recreated
         FROM card_comment
         WHERE (? OR removed_ms IS NULL) AND card_id IN (SELECT value FROM json_each(?))
         ORDER BY card_id, created_ms, id",
        include_removed,
        ids,
    )
    .fetch_all(conn)
    .await?;
    let mut comments: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for row in rows {
        comments
            .entry(row.card_id)
            .or_default()
            .push(CardCommentRow {
                id: from_db(row.id, "the comment id")?,
                card_id: from_db(row.card_id, "the card id")?,
                author: row.author,
                key: row.comment_key,
                body: row.body,
                created_ms: row.created_ms,
                updated_ms: row.updated_ms,
                removed_ms: row.removed_ms,
                recreated: from_db(row.recreated, "the comment recreation count")?,
            });
    }
    Ok(comments)
}

async fn events_for(
    conn: &mut SqliteConnection,
    ids: &str,
    portable: bool,
) -> Result<BTreeMap<i64, Vec<CardEventRow>>, Error> {
    // Restore appends its local audit entry after inserting all the file's events. It has
    // the latest row id of any restore entry for this card, even if imported times are ahead.
    // Backup events keep their append order so a restore can replay completion transitions.
    let rows = sqlx::query!(
        "SELECT e.id, e.card_id, e.kind, e.actor, e.detail_json, e.at_ms
         FROM card_event AS e JOIN card AS c ON c.id = e.card_id
         WHERE e.card_id IN (SELECT value FROM json_each(?)) AND (
             NOT ? OR c.card_key <> 'restore:' || c.id OR e.id IS NOT (
                 SELECT max(audit.id) FROM card_event AS audit
                 WHERE audit.card_id = e.card_id AND audit.kind = 'restored' AND audit.actor = 'import'
             )
         ) ORDER BY e.card_id, CASE WHEN NOT ? THEN e.at_ms END, e.id",
        ids,
        portable,
        portable,
    )
    .fetch_all(conn)
    .await?;
    let mut events: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for row in rows {
        events.entry(row.card_id).or_default().push(CardEventRow {
            id: from_db(row.id, "the card event id")?,
            card_id: from_db(row.card_id, "the card id")?,
            kind: CardEventKind::parse(&row.kind)
                .ok_or_else(|| Error::Corrupt(format!("card event kind {:?}", row.kind)))?,
            actor: CardActor::parse(&row.actor)
                .ok_or_else(|| Error::Corrupt(format!("card event actor {:?}", row.actor)))?,
            detail_json: row.detail_json,
            at_ms: row.at_ms,
        });
    }
    Ok(events)
}

impl Reader {
    /// A consistent backup of the identity's cards in id order, including removed comments.
    ///
    /// # Errors
    ///
    /// A database error, or a stored value that does not read back.
    pub async fn card_images(
        &self,
        repo: Option<&str>,
        include_archived: bool,
    ) -> Result<Vec<CardImage>, Error> {
        let mut tx = self.pool.begin().await?;
        let rows = sqlx::query_as!(
            StoredCard,
            "SELECT id, card_key, repo, title, body, column_name, rank, labels_json, note,
                    origin, origin_key, revision, closed_ms, archived_ms, created_ms, updated_ms
             FROM card WHERE (? IS NULL OR repo = ?) AND (? OR archived_ms IS NULL) ORDER BY id",
            repo,
            repo,
            include_archived,
        )
        .fetch_all(&mut *tx)
        .await?;
        let ids = json!(rows.iter().map(|card| card.id).collect::<Vec<_>>()).to_string();
        let mut comments = comments_for(&mut tx, &ids, true).await?;
        let mut history = events_for(&mut tx, &ids, true).await?;
        tx.commit().await?;
        rows.into_iter()
            .map(|row| {
                let journal = comments.remove(&row.id).unwrap_or_default();
                let events = history.remove(&row.id).unwrap_or_default();
                Ok(CardImage {
                    card: row.into_row(journal)?,
                    events,
                })
            })
            .collect()
    }

    /// The ids and origin keys reserved by the identity's cards, including archived cards.
    ///
    /// # Errors
    ///
    /// A database error, or a stored value that does not read back.
    pub async fn card_ids_and_origins(&self) -> Result<BTreeMap<u64, Option<String>>, Error> {
        let rows = sqlx::query!("SELECT id, origin_key FROM card")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| Ok((from_db(row.id, "the card id")?, row.origin_key)))
            .collect()
    }

    /// The shown or archived cards of the identity, optionally by repository, in board order.
    ///
    /// # Errors
    ///
    /// A database error, or a stored value that does not read back.
    pub async fn cards(&self, repo: Option<&str>, archived: bool) -> Result<Vec<CardRow>, Error> {
        let mut tx = self.pool.begin().await?;
        let rows = sqlx::query_as!(
            StoredCard,
            "SELECT id, card_key, repo, title, body, column_name, rank, labels_json, note,
                    origin, origin_key, revision, closed_ms, archived_ms, created_ms, updated_ms
             FROM card
             WHERE (? IS NULL OR repo = ?) AND (archived_ms IS NOT NULL) = ?
             ORDER BY CASE column_name WHEN 'backlog' THEN 1 WHEN 'ready' THEN 2
                      WHEN 'in_progress' THEN 3 WHEN 'verify' THEN 4 WHEN 'done' THEN 5
                      WHEN 'needs_you' THEN 6 END, rank, id",
            repo,
            repo,
            archived,
        )
        .fetch_all(&mut *tx)
        .await?;
        let mut comments = live_comments(&mut tx, &rows).await?;
        tx.commit().await?;
        rows.into_iter()
            .map(|row| {
                let journal = comments.remove(&row.id).unwrap_or_default();
                row.into_row(journal)
            })
            .collect()
    }

    /// A card and its live comments by id, including an archived card.
    ///
    /// # Errors
    ///
    /// A database error, or a value that cannot be read or represented in SQLite.
    pub async fn card(&self, id: u64) -> Result<Option<CardRow>, Error> {
        self.find_card(Some(to_db(id, "the card id")?), None, None)
            .await
    }

    /// A card and its live comments by creation key, including an archived card.
    ///
    /// # Errors
    ///
    /// A database error, or a stored value that does not read back.
    pub async fn card_by_key(&self, key: &str) -> Result<Option<CardRow>, Error> {
        self.find_card(None, Some(key), None).await
    }

    /// A card and its live comments by origin key, including an archived card.
    ///
    /// # Errors
    ///
    /// A database error, or a stored value that does not read back.
    pub async fn card_by_origin_key(&self, key: &str) -> Result<Option<CardRow>, Error> {
        self.find_card(None, None, Some(key)).await
    }

    async fn find_card(
        &self,
        id: Option<i64>,
        key: Option<&str>,
        origin_key: Option<&str>,
    ) -> Result<Option<CardRow>, Error> {
        let mut tx = self.pool.begin().await?;
        let row = find_stored_card(&mut tx, id, key, origin_key).await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let mut comments = live_comments(&mut tx, std::slice::from_ref(&row)).await?;
        tx.commit().await?;
        let journal = comments.remove(&row.id).unwrap_or_default();
        Ok(Some(row.into_row(journal)?))
    }

    /// A card's history, oldest first. An unknown id has no history.
    ///
    /// # Errors
    ///
    /// A database error, or a value that cannot be read or represented in SQLite.
    pub async fn card_events(&self, id: u64) -> Result<Vec<CardEventRow>, Error> {
        let id = to_db(id, "the card id")?;
        let mut conn = self.pool.acquire().await?;
        let mut events = events_for(&mut conn, &format!("[{id}]"), false).await?;
        Ok(events.remove(&id).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests;
