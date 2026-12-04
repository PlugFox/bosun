//! Bounded keyset reads of one identity's board, with count, rows and links from one snapshot.

use std::collections::BTreeMap;

use sqlx::{Connection as _, QueryBuilder, Sqlite, SqliteConnection};
use unicase::UniCase;

use super::{CardColumn, read_column, read_labels};
use crate::error::{Error, from_db};
use crate::{IssueRef, Reader};

/// The most rows returned by a board page.
pub const MAX_BOARD_PAGE: u16 = 100;

/// Filters and continuation for one page. None of the filters depend on the cursor.
#[derive(Debug)]
pub struct BoardPageQuery<'a> {
    pub column: Option<CardColumn>,
    pub repo: Option<&'a str>,
    pub archived: bool,
    pub search: Option<&'a str>,
    pub label: Option<&'a str>,
    pub limit: u16,
    pub after: Option<BoardPagePosition>,
}

/// The key after which a page resumes in a given board revision.
#[derive(Debug, Clone, Copy)]
pub struct BoardPagePosition {
    pub revision: i64,
    pub group: i64,
    pub order: i64,
    pub tie: i64,
}

/// A page and the count before the cursor filter.
#[derive(Debug)]
pub struct BoardPage {
    pub rows: Vec<BoardPageRow>,
    pub total: u64,
    pub next: Option<BoardPagePosition>,
}

/// Board fields and the linked issue's address, without the card or issue text.
#[derive(Debug)]
pub struct BoardPageRow {
    pub id: u64,
    pub repo: String,
    pub title: String,
    pub column: CardColumn,
    pub rank: i64,
    pub labels: Vec<String>,
    pub archived_ms: Option<i64>,
    pub completed_ms: Option<i64>,
    pub issue: Option<IssueRef>,
}

#[derive(sqlx::FromRow)]
struct PageRow {
    id: i64,
    repo: String,
    title: String,
    column_name: String,
    rank: i64,
    labels_json: String,
    archived_ms: Option<i64>,
    completed_ms: Option<i64>,
    page_group: i64,
    sort_order: i64,
    page_id: i64,
}

impl PageRow {
    fn position(&self, revision: i64) -> BoardPagePosition {
        BoardPagePosition {
            revision,
            group: self.page_group,
            order: self.sort_order,
            tie: self.page_id,
        }
    }

    fn into_row(self, issue: Option<IssueRef>) -> Result<BoardPageRow, Error> {
        Ok(BoardPageRow {
            id: from_db(self.id, "the card id")?,
            repo: self.repo,
            title: self.title,
            column: read_column(&self.column_name)?,
            rank: self.rank,
            labels: read_labels(&self.labels_json)?,
            archived_ms: self.archived_ms,
            completed_ms: self.completed_ms,
            issue,
        })
    }
}

enum Search {
    Id(i64),
    Title(String),
}

impl Search {
    fn parse(search: &str) -> Self {
        let id = search
            .strip_prefix("c-")
            .or_else(|| search.strip_prefix("C-"))
            .unwrap_or(search);
        if !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()) {
            // Numbers outside SQLite's integer range cannot match a card either.
            Self::Id(id.parse().unwrap_or(0))
        } else {
            Self::Title(fold_title(search))
        }
    }
}

fn matching(
    mut sql: QueryBuilder<Sqlite>,
    query: &BoardPageQuery<'_>,
    search: Option<&Search>,
) -> QueryBuilder<Sqlite> {
    sql.push(if query.archived {
        " FROM card WHERE archived_ms IS NOT NULL"
    } else {
        " FROM card WHERE archived_ms IS NULL"
    });
    if let Some(column) = query.column {
        sql.push(" AND column_name = ").push_bind(column.as_str());
    }
    if let Some(repo) = query.repo {
        sql.push(" AND repo = ").push_bind(repo);
    }
    match search {
        Some(Search::Id(id)) => {
            sql.push(" AND id = ").push_bind(*id);
        }
        Some(Search::Title(title)) => {
            sql.push(" AND instr(title_folded, ")
                .push_bind(title.as_str())
                .push(") > 0");
        }
        None => {}
    }
    // Mutant (`mutant_expand_board_label_filters_after_paging`): defer the match until rows are loaded.
    if let Some(label) = query.label
        && !bosun_mutant::mutant!("mutant_expand_board_label_filters_after_paging")
    {
        sql.push(" AND EXISTS (SELECT 1 FROM json_each(card.labels_json) WHERE value = ")
            .push_bind(label)
            .push(")");
    }
    sql
}

impl Reader {
    /// Counts the unarchived cards in each populated column for one repository.
    ///
    /// # Errors
    ///
    /// A database error or an invalid stored column.
    pub async fn card_column_counts(&self, repo: &str) -> Result<Vec<(CardColumn, u64)>, Error> {
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT column_name, count(*) FROM card WHERE repo = ? AND archived_ms IS NULL
             GROUP BY column_name",
        )
        .bind(repo)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(column, count)| Ok((read_column(&column)?, from_db(count, "card count")?)))
            .collect()
    }

    /// The repository names represented by cards, including archived cards.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn card_repositories(&self) -> Result<Vec<String>, Error> {
        Ok(
            sqlx::query_scalar("SELECT DISTINCT repo FROM card WHERE repo <> '' ORDER BY repo")
                .fetch_all(&self.pool)
                .await?,
        )
    }

    /// The selected board's revision for Ready observations (zero before its first change).
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn ready_board_revision(&self, repo: &str) -> Result<i64, Error> {
        Ok(
            sqlx::query_scalar("SELECT revision FROM ready_board_revision WHERE repo = ?")
                .bind(repo)
                .fetch_optional(&self.pool)
                .await?
                .unwrap_or(0),
        )
    }

    /// A bounded page of visible or archived cards. The limit must be between 1 and 100.
    ///
    /// # Errors
    ///
    /// A bad limit, a stale board revision, a database error, or an invalid stored value.
    pub async fn board_page(&self, query: BoardPageQuery<'_>) -> Result<BoardPage, Error> {
        if !(1..=MAX_BOARD_PAGE).contains(&query.limit) {
            return Err(Error::OutOfRange("the board page limit"));
        }
        let mut tx = self.pool.begin().await?;
        let revision: i64 = sqlx::query_scalar("SELECT revision FROM card_board_revision")
            .fetch_one(&mut *tx)
            .await?;
        if query.after.is_some_and(|after| after.revision != revision) {
            return Err(Error::BoardPageChanged);
        }

        let search = query
            .search
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Search::parse);
        let total: i64 = matching(
            QueryBuilder::new("SELECT count(*)"),
            &query,
            search.as_ref(),
        )
        .build_query_scalar()
        .fetch_one(&mut *tx)
        .await?;

        // Mutant (`mutant_run_page_uses_edit_time`): reorder Done by the latest edit.
        let order = if bosun_mutant::mutant!("mutant_run_page_uses_edit_time") {
            "CASE WHEN column_name = 'done' THEN ~updated_ms ELSE rank END"
        } else {
            "page_order"
        };
        let keys = format!("page_group, {order}, page_id");
        let mut sql = QueryBuilder::new(format!(
            "SELECT id, repo, title, column_name, rank, labels_json, archived_ms,
                    CASE WHEN column_name = 'done' THEN completed_ms END AS completed_ms,
                    page_group, {order} AS sort_order, page_id"
        ));
        sql = matching(sql, &query, search.as_ref());
        // Mutant (`mutant_run_page_ignores_cursor_filter`): every page starts at the beginning.
        if let Some(after) = query.after
            && !bosun_mutant::mutant!("mutant_run_page_ignores_cursor_filter")
        {
            sql.push(format!(" AND ({keys}) > ("))
                .push_bind(after.group)
                .push(", ")
                .push_bind(after.order)
                .push(", ")
                .push_bind(after.tie)
                .push(")");
        }
        sql.push(format!(" ORDER BY {keys}"));
        let lookahead = query.limit + 1;
        // Mutant (`mutant_run_page_unbounded`): the store returns all matching rows.
        if !bosun_mutant::mutant!("mutant_run_page_unbounded") {
            sql.push(" LIMIT ").push_bind(i64::from(lookahead));
        }
        let mut rows: Vec<PageRow> = sql.build_query_as().fetch_all(&mut *tx).await?;
        let next = if rows.len() == usize::from(lookahead) {
            rows.pop();
            rows.last().map(|row| row.position(revision))
        } else {
            None
        };
        let mut issues = page_issues(&mut tx, &rows).await?;
        tx.commit().await?;
        let mut rows = rows
            .into_iter()
            .map(|row| {
                let issue = issues.remove(&row.id);
                row.into_row(issue)
            })
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(label) = query.label
            && bosun_mutant::mutant!("mutant_expand_board_label_filters_after_paging")
        {
            rows.retain(|row| row.labels.iter().any(|stored| stored == label));
        }
        Ok(BoardPage {
            rows,
            total: from_db(total, "the board page count")?,
            next,
        })
    }
}

async fn page_issues(
    conn: &mut SqliteConnection,
    rows: &[PageRow],
) -> Result<BTreeMap<i64, IssueRef>, Error> {
    let ids = serde_json::json!(rows.iter().map(|row| row.id).collect::<Vec<_>>()).to_string();
    let links = sqlx::query!(
        "SELECT l.card_id, i.host, i.owner, i.repo, i.number
         FROM card_link l JOIN issue i ON i.id = l.issue_id
         WHERE l.card_id IN (SELECT value FROM json_each(?))",
        ids,
    )
    .fetch_all(conn)
    .await?;
    links
        .into_iter()
        .map(|row| {
            Ok((
                row.card_id,
                IssueRef {
                    host: row.host,
                    owner: row.owner,
                    repo: row.repo,
                    number: from_db(row.number, "the issue number")?,
                },
            ))
        })
        .collect()
}

/// SQLite's built-in lowercase only handles ASCII. Bring forward existing titles
/// in bounded batches before the store is served, using the same mapping as writes.
pub(crate) async fn backfill_titles(conn: &mut SqliteConnection) -> Result<(), Error> {
    let mut tx = conn.begin().await?;
    let mut after = 0_i64;
    loop {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT id, title FROM card WHERE id > ? AND title_folded IS NULL ORDER BY id LIMIT 100",
        )
        .bind(after)
        .fetch_all(&mut *tx)
        .await?;
        if rows.is_empty() {
            break;
        }
        for (id, title) in rows {
            sqlx::query("UPDATE card SET title_folded = ? WHERE id = ?")
                .bind(fold_title(&title))
                .bind(id)
                .execute(&mut *tx)
                .await?;
            after = id;
        }
    }
    tx.commit().await?;
    Ok(())
}

pub(super) fn fold_title(title: &str) -> String {
    UniCase::new(title).to_folded_case()
}
