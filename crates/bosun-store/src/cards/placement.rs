//! Guards for operator placement, checked by the identity's SQLite writer.

use std::fmt::Write as _;

use serde_json::json;
use sha2::{Digest as _, Sha256};
use sqlx::SqliteConnection;

use super::{
    CardActor, CardColumn, CardRow, Change, RankTarget, StoredCard, find_stored_card,
    live_comments, move_card, rank_within, read_column, write_id,
};
use crate::{Error, Reader};

/// The source observation and the snapshot the daemon validated before the write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardPlaceMove {
    pub identity: String,
    pub card: u64,
    pub source: CardColumn,
    pub source_guard: String,
    pub validated_guard: String,
    pub destination: CardColumn,
    pub at_ms: i64,
}

impl CardPlaceMove {
    /// Reject stale input before lint. The writer repeats this check on the live row.
    ///
    /// # Errors
    ///
    /// The observed source, or the snapshot used for lint, differs from the current card.
    pub fn check_source(&self, column: CardColumn, guard: &str) -> Result<(), Error> {
        // Mutant (`mutant_run_place_ignores_stale_card`): use the daemon's fresh read in place of the caller's observation.
        if column != self.source
            || guard != self.validated_guard
            || (!bosun_mutant::mutant!("mutant_run_place_ignores_stale_card")
                && guard != self.source_guard)
        {
            return Err(conflict(format!(
                "card C-{} changed. Refresh the board",
                self.card
            )));
        }
        Ok(())
    }
}

/// The position in the destination of an operator placement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardPlaceTarget {
    Anchor {
        card: u64,
        guard: String,
        after: bool,
    },
    Top,
    Bottom,
}

impl Reader {
    /// Read a card and its placement guard from the same snapshot.
    ///
    /// # Errors
    ///
    /// A database error, or a card that cannot be read or represented in SQLite.
    pub async fn card_with_placement_guard(
        &self,
        identity: &str,
        id: u64,
    ) -> Result<Option<(CardRow, String)>, Error> {
        let mut tx = self.pool.begin().await?;
        let Some(row) = find_stored_card(&mut tx, Some(write_id(id)?), None, None).await? else {
            return Ok(None);
        };
        let guard = placement_guard(&mut tx, identity, &row).await?;
        let mut comments = live_comments(&mut tx, std::slice::from_ref(&row)).await?;
        tx.commit().await?;
        let journal = comments.remove(&row.id).unwrap_or_default();
        Ok(Some((row.into_row(journal)?, guard)))
    }
}

pub(super) async fn placement_guard(
    conn: &mut SqliteConnection,
    identity: &str,
    row: &StoredCard,
) -> Result<String, Error> {
    // Event IDs follow insertion order even when timestamps tie or a history was restored.
    let event = sqlx::query_scalar!("SELECT max(id) FROM card_event WHERE card_id = ?", row.id)
        .fetch_one(conn)
        .await?;
    let observation = json!([identity, row.id, row.card_key, event]);
    let mut guard = String::with_capacity(64);
    for byte in Sha256::digest(observation.to_string()) {
        let _ = write!(guard, "{byte:02x}");
    }
    Ok(guard)
}

fn conflict(message: String) -> Error {
    Error::CardPlaceConflict(message)
}

async fn live_card(
    conn: &mut SqliteConnection,
    card: u64,
    role: &str,
) -> Result<StoredCard, Error> {
    let unavailable = || conflict(format!("{role} C-{card} is missing, archived or closed"));
    let id = write_id(card).map_err(|_| unavailable())?;
    let row = find_stored_card(conn, Some(id), None, None)
        .await?
        .filter(|row| row.archived_ms.is_none() && row.closed_ms.is_none())
        .ok_or_else(unavailable)?;
    let linked_closed = sqlx::query_scalar!(
        "SELECT 1 FROM card_link JOIN issue ON issue.id = card_link.issue_id
         WHERE card_link.card_id = ? AND issue.state = 'closed'",
        id,
    )
    .fetch_optional(conn)
    .await?;
    if linked_closed.is_some() {
        return Err(conflict(format!(
            "{role} C-{card} is linked to a closed issue"
        )));
    }
    Ok(row)
}

pub(super) async fn item_allows_card_change(
    conn: &mut SqliteConnection,
    row: &StoredCard,
    allowed: &[&str],
) -> Result<bool, Error> {
    if row.repo.is_empty() {
        return Ok(true);
    }
    let item = format!("{}#{}", row.repo, row.id);
    let status = sqlx::query!(
        r#"SELECT state, EXISTS(SELECT 1 FROM outbox
             WHERE item_id = item.id AND op = 'project' AND acked_ms IS NULL) AS "pending!: bool"
           FROM item WHERE item_key = ?"#,
        item,
    )
    .fetch_optional(conn)
    .await?;
    Ok(status.is_none_or(|row| !row.pending && allowed.contains(&row.state.as_str())))
}

async fn require_available(conn: &mut SqliteConnection, row: &StoredCard) -> Result<(), Error> {
    if !item_allows_card_change(conn, row, &["ready", "cancelled", "needs_you"]).await? {
        return Err(conflict(format!(
            "C-{} cannot be placed while the daemon owns it or is updating its column. Refresh the board",
            row.id
        )));
    }
    Ok(())
}

pub(crate) async fn move_observed(
    conn: &mut SqliteConnection,
    p: &CardPlaceMove,
) -> Result<(), Error> {
    if !matches!(
        p.source,
        CardColumn::Backlog | CardColumn::Ready | CardColumn::NeedsYou
    ) || !matches!(p.destination, CardColumn::Backlog | CardColumn::Ready)
    {
        return Err(conflict(
            "place cards from Backlog, Ready or Needs you into Backlog or Ready".into(),
        ));
    }
    let row = live_card(conn, p.card, "card").await?;
    let current = placement_guard(conn, &p.identity, &row).await?;
    p.check_source(read_column(&row.column_name)?, &current)?;
    require_available(conn, &row).await?;
    if p.source == p.destination {
        return Ok(());
    }
    move_card(
        conn,
        p.card,
        p.destination,
        None,
        Change {
            actor: CardActor::User,
            at_ms: p.at_ms,
        },
    )
    .await
}

pub(crate) async fn rank_observed(
    conn: &mut SqliteConnection,
    identity: &str,
    card: u64,
    column: CardColumn,
    target: CardPlaceTarget,
    at_ms: i64,
) -> Result<(), Error> {
    let target = match target {
        CardPlaceTarget::Anchor {
            card: anchor,
            guard,
            after,
        } => {
            if anchor == card {
                return Err(conflict("choose a different card as the anchor".into()));
            }
            let row = live_card(conn, anchor, "anchor").await?;
            if row.column_name != column.as_str()
                || placement_guard(conn, identity, &row).await? != guard
            {
                return Err(conflict(format!(
                    "anchor C-{anchor} changed. Refresh the board"
                )));
            }
            require_available(conn, &row).await?;
            if after {
                RankTarget::After(row.id)
            } else {
                RankTarget::Before(row.id)
            }
        }
        CardPlaceTarget::Top => RankTarget::Top,
        CardPlaceTarget::Bottom => RankTarget::Bottom,
    };
    rank_within(
        conn,
        write_id(card)?,
        Some(column),
        target,
        Change {
            actor: CardActor::User,
            at_ms,
        },
    )
    .await
}
