//! Exact card and dependency reads for the compact summary.

use std::collections::BTreeMap;

use super::{CardColumn, read_column};
use crate::Reader;
use crate::error::{Error, from_db};

/// Fields used to read a card's local summary. The body is read only to parse its contract.
#[derive(Debug)]
pub struct CardSummarySource {
    pub repo: String,
    pub title: String,
    pub body: String,
    pub column: CardColumn,
    pub closed: bool,
    pub archived: bool,
    pub board_revision: i64,
}

#[derive(sqlx::FromRow)]
struct SummaryRow {
    repo: String,
    title: String,
    body: String,
    column_name: String,
    closed_ms: Option<i64>,
    archived_ms: Option<i64>,
    board_revision: i64,
}

impl Reader {
    /// Reads an exact card, optionally asserting its repository, including archived cards.
    ///
    /// # Errors
    ///
    /// A database error or an invalid stored column.
    pub async fn card_summary_source(
        &self,
        card: u64,
        repo: Option<&str>,
    ) -> Result<Option<CardSummarySource>, Error> {
        let Ok(card) = i64::try_from(card) else {
            return Ok(None);
        };
        sqlx::query_as::<_, SummaryRow>(
            "SELECT c.repo, c.title, c.body, c.column_name, c.closed_ms, c.archived_ms,
                    coalesce(r.revision, 0) AS board_revision
             FROM card c LEFT JOIN ready_board_revision r ON r.repo = c.repo
             WHERE c.id = ? AND (? IS NULL OR c.repo = ?)",
        )
        .bind(card)
        .bind(repo)
        .bind(repo)
        .fetch_optional(&self.pool)
        .await?
        .map(|row| {
            Ok(CardSummarySource {
                repo: row.repo,
                title: row.title,
                body: row.body,
                column: read_column(&row.column_name)?,
                closed: row.closed_ms.is_some(),
                archived: row.archived_ms.is_some(),
                board_revision: row.board_revision,
            })
        })
        .transpose()
    }

    /// Resolves dependency IDs on one board, including archived cards. Values are the column
    /// and archive flag. References outside this board have no entry.
    ///
    /// # Errors
    ///
    /// A database error or a stored value that could not be decoded.
    pub async fn card_dependency_states(
        &self,
        repo: &str,
        cards: &[u64],
    ) -> Result<BTreeMap<u64, (CardColumn, bool)>, Error> {
        if cards.is_empty() {
            return Ok(BTreeMap::new());
        }
        let ids: Vec<_> = cards
            .iter()
            .filter_map(|id| i64::try_from(*id).ok())
            .collect();
        sqlx::query_as::<_, (i64, String, Option<i64>)>(
            "SELECT id, column_name, archived_ms FROM card
             WHERE repo = ? AND id IN (SELECT value FROM json_each(?))",
        )
        .bind(repo)
        .bind(serde_json::json!(ids).to_string())
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(|(id, column, archived)| {
            Ok((
                from_db(id, "the card id")?,
                (read_column(&column)?, archived.is_some()),
            ))
        })
        .collect()
    }
}
