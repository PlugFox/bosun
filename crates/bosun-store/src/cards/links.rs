//! Issue cache and links on one identity's board.

use std::collections::BTreeMap;

use serde_json::json;
use sqlx::SqliteConnection;

use super::{CardActor, CardColumn, CardEventKind, Change, read_column, require_card, write_id};
use crate::Reader;
use crate::error::{Error, from_db, to_db};

/// A GitHub issue's address within its host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueRef {
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

impl IssueRef {
    /// The canonical URL form of the reference.
    #[must_use]
    pub fn url(&self) -> String {
        format!(
            "https://{}/{}/{}/issues/{}",
            self.host, self.owner, self.repo, self.number
        )
    }
}

/// Text and provenance returned by GitHub, before applying any allowlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedIssue {
    pub reference: IssueRef,
    pub node_id: String,
    pub title: String,
    pub body: String,
    pub state: IssueState,
    pub author: Option<String>,
    pub editor: Option<String>,
    /// The newest comments in chronological order, within 100 comments and 256 KiB.
    pub comments_json: String,
    pub comments_cut: i64,
    pub updated_at: String,
    pub fetched_ms: i64,
}

card_enum! {
    /// GitHub's state of the cached issue.
    pub enum IssueState {
        Open = "open",
        Closed = "closed",
    }
}

card_enum! {
    /// What the card's relationship to the issue means.
    pub enum CardLinkRole {
        Refs = "refs",
        Closes = "closes",
    }
}

/// How the writer finds the card in the transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardLinkTarget {
    Id(u64),
    /// The creation key, including for a card created earlier in the same batch.
    Key(String),
}

/// A card's link and the shared cached issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardLinkRow {
    pub issue: CachedIssue,
    pub role: CardLinkRole,
    pub inline: bool,
    pub created_ms: i64,
}

pub(crate) async fn cache(
    conn: &mut SqliteConnection,
    issue: &CachedIssue,
    require_link: bool,
) -> Result<(), Error> {
    let reference = &issue.reference;
    let number = to_db(reference.number, "the issue number")?;
    let state = issue.state.as_str();
    let written = sqlx::query!(
        "INSERT INTO issue (host, owner, repo, number, node_id, title, body, state, author, editor,
                            comments_json, comments_cut, updated_at, fetched_ms)
         SELECT ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?
         WHERE NOT ? OR EXISTS (
             SELECT 1 FROM issue i JOIN card_link l ON l.issue_id = i.id
             WHERE i.host = ? AND i.owner = ? AND i.repo = ? AND i.number = ?
         )
         ON CONFLICT (host, owner, repo, number) DO UPDATE SET
             node_id = excluded.node_id, title = excluded.title, body = excluded.body,
             state = excluded.state, author = excluded.author, editor = excluded.editor,
             comments_json = excluded.comments_json, comments_cut = excluded.comments_cut,
             updated_at = excluded.updated_at, fetched_ms = excluded.fetched_ms",
        reference.host,
        reference.owner,
        reference.repo,
        number,
        issue.node_id,
        issue.title,
        issue.body,
        state,
        issue.author,
        issue.editor,
        issue.comments_json,
        issue.comments_cut,
        issue.updated_at,
        issue.fetched_ms,
        require_link,
        reference.host,
        reference.owner,
        reference.repo,
        number,
    )
    .execute(conn)
    .await?;
    if written.rows_affected() == 0 {
        return Err(Error::Refused(format!("no card links {}", reference.url())));
    }
    Ok(())
}

pub(crate) async fn link(
    conn: &mut SqliteConnection,
    target: CardLinkTarget,
    issue: &IssueRef,
    role: CardLinkRole,
    inline: bool,
    at_ms: i64,
) -> Result<(), Error> {
    let card = match target {
        CardLinkTarget::Id(id) => write_id(id)?,
        CardLinkTarget::Key(key) => {
            sqlx::query_scalar!("SELECT id FROM card WHERE card_key = ?", key)
                .fetch_optional(&mut *conn)
                .await?
                .ok_or_else(|| Error::Refused("the created card could not be found".into()))?
        }
    };
    require_card(conn, card).await?;
    if sqlx::query_scalar!("SELECT issue_id FROM card_link WHERE card_id = ?", card)
        .fetch_optional(&mut *conn)
        .await?
        .is_some()
    {
        return Err(Error::Refused(format!(
            "card C-{card} already has an issue; unlink first"
        )));
    }
    let number = to_db(issue.number, "the issue number")?;
    let role = role.as_str();
    let inserted = sqlx::query!(
        "INSERT INTO card_link (card_id, issue_id, role, inline, created_ms)
             SELECT ?, id, ?, ?, ? FROM issue WHERE host = ? AND owner = ? AND repo = ? AND number = ?",
        card, role, inline, at_ms, issue.host, issue.owner, issue.repo, number,
    )
    .execute(&mut *conn)
    .await?;
    if inserted.rows_affected() == 0 {
        return Err(Error::Refused(format!(
            "no cached issue at {}",
            issue.url()
        )));
    }
    let change = Change {
        actor: CardActor::User,
        at_ms,
    };
    change.touch(conn, card).await?;
    change
        .record(
            conn,
            card,
            CardEventKind::Linked,
            &json!({ "issue": issue.url(), "role": role }),
        )
        .await
}

pub(crate) async fn unlink(
    conn: &mut SqliteConnection,
    card: u64,
    at_ms: i64,
) -> Result<(), Error> {
    let card = write_id(card)?;
    let Some(issue) = sqlx::query_scalar!(
        "DELETE FROM card_link WHERE card_id = ? RETURNING issue_id",
        card,
    )
    .fetch_optional(&mut *conn)
    .await?
    else {
        require_card(conn, card).await?;
        return Err(Error::Refused(format!("card C-{card} has no linked issue")));
    };
    sqlx::query!(
        "DELETE FROM issue WHERE id = ? AND NOT EXISTS (SELECT 1 FROM card_link WHERE issue_id = ?)",
        issue, issue,
    )
    .execute(&mut *conn)
    .await?;
    let change = Change {
        actor: CardActor::User,
        at_ms,
    };
    change.touch(conn, card).await?;
    change
        .record(conn, card, CardEventKind::Unlinked, &json!({}))
        .await
}

impl Reader {
    /// Reads a card's link and the shared issue, including archived cards.
    ///
    /// # Errors
    ///
    /// A database error or an invalid stored value.
    pub async fn card_link(&self, card: u64) -> Result<Option<CardLinkRow>, Error> {
        let card = write_id(card)?;
        let row = sqlx::query!(
            "SELECT l.role, l.inline, l.created_ms, i.host, i.owner, i.repo, i.number,
                    i.node_id, i.title, i.body, i.state, i.author, i.editor, i.comments_json,
                    i.comments_cut, i.updated_at, i.fetched_ms
             FROM card_link l JOIN issue i ON i.id = l.issue_id WHERE l.card_id = ?",
            card,
        )
        .fetch_optional(&self.pool)
        .await?;
        row.map(|r| {
            Ok(CardLinkRow {
                issue: CachedIssue {
                    reference: IssueRef {
                        host: r.host,
                        owner: r.owner,
                        repo: r.repo,
                        number: from_db(r.number, "the issue number")?,
                    },
                    node_id: r.node_id,
                    title: r.title,
                    body: r.body,
                    state: IssueState::parse(&r.state).ok_or_else(|| {
                        Error::Refused(format!("unknown issue state {:?}", r.state))
                    })?,
                    author: r.author,
                    editor: r.editor,
                    comments_json: r.comments_json,
                    comments_cut: r.comments_cut,
                    updated_at: r.updated_at,
                    fetched_ms: r.fetched_ms,
                },
                role: CardLinkRole::parse(&r.role)
                    .ok_or_else(|| Error::Refused(format!("unknown link role {:?}", r.role)))?,
                inline: r.inline != 0,
                created_ms: r.created_ms,
            })
        })
        .transpose()
    }

    /// The references of cards, without loading the cached text.
    ///
    /// # Errors
    ///
    /// A database error or an invalid stored value.
    pub async fn card_issue_refs(&self) -> Result<BTreeMap<u64, IssueRef>, Error> {
        sqlx::query!(
            "SELECT l.card_id, i.host, i.owner, i.repo, i.number
             FROM card_link l JOIN issue i ON i.id = l.issue_id",
        )
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(|r| {
            Ok((
                from_db(r.card_id, "the card id")?,
                IssueRef {
                    host: r.host,
                    owner: r.owner,
                    repo: r.repo,
                    number: from_db(r.number, "the issue number")?,
                },
            ))
        })
        .collect()
    }

    /// The cards linked to an issue and their columns, including archived cards.
    ///
    /// # Errors
    ///
    /// A database error or an invalid stored value.
    pub async fn issue_cards(&self, issue: &IssueRef) -> Result<BTreeMap<u64, CardColumn>, Error> {
        let number = to_db(issue.number, "the issue number")?;
        sqlx::query!(
            "SELECT c.id, c.column_name FROM issue i
             JOIN card_link l ON l.issue_id = i.id JOIN card c ON c.id = l.card_id
             WHERE i.host = ? AND i.owner = ? AND i.repo = ? AND i.number = ?",
            issue.host,
            issue.owner,
            issue.repo,
            number,
        )
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(|r| Ok((from_db(r.id, "the card id")?, read_column(&r.column_name)?)))
        .collect()
    }

    /// One visible, unfinished card per linked issue, preferring a card on a repository board.
    ///
    /// # Errors
    ///
    /// A database error or an invalid stored value.
    pub async fn active_issue_cards(&self) -> Result<Vec<u64>, Error> {
        sqlx::query_scalar!(
            r#"SELECT coalesce(min(CASE WHEN c.repo <> '' THEN c.id END), min(c.id)) AS "card!: i64"
               FROM card_link l JOIN card c ON c.id = l.card_id
               WHERE c.archived_ms IS NULL AND c.column_name <> 'done'
               GROUP BY l.issue_id ORDER BY min(c.id)"#,
        )
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(|card| from_db(card, "the card id"))
        .collect()
    }
}
