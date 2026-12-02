//! The read-only pool and the queries over it. Every derived number is computed here, at query
//! time, from raw token counts and the stored price rows (#3, "The bill").

use std::collections::BTreeMap;
use std::ops::Range;

use bosun_core::{
    Cost, Eqv, Message, Origin, PriceRow, PriceTable, Rates, Tokens, ToolCall, Usage, WindowKey,
};
use sqlx::SqlitePool;
use sqlx::sqlite::SqliteConnection;

use crate::error::{Error, from_db};
use crate::writer::SourceFile;

/// Queries over the read-only pool. Cloning it is cheap; every clone shares the pool.
#[derive(Debug, Clone)]
pub struct Reader {
    pub(crate) pool: SqlitePool,
}

/// The bill of the messages in a time range, priced by the stored table at each message's time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bill {
    /// Messages in the range.
    pub messages: u64,
    /// Raw token sums per category: exact, whatever the prices.
    pub tokens: Tokens,
    /// The cost of the priced messages.
    pub cost: Cost,
    /// `cost` in input-equivalent tokens of the table's reference model.
    pub eqv: Eqv,
    /// Models with no price at the time of some message, with how many messages each. Their
    /// messages are in `tokens` and not in `cost`.
    pub unpriced: BTreeMap<String, u64>,
}

/// A stored repository: its configuration name, if it has one, and its current path key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRow {
    pub name: Option<String>,
    pub path: String,
}

impl Reader {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    #[cfg(test)]
    pub(crate) fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub(crate) async fn close(&self) {
        self.pool.close().await;
    }

    /// The stored message with key (`provider`, `id`), as the merge left it.
    ///
    /// # Errors
    ///
    /// A database error, or a stored value that does not read back.
    pub async fn message(&self, provider: &str, id: &str) -> Result<Option<Message>, Error> {
        let mut conn = self.pool.acquire().await?;
        load_message(&mut conn, provider, id).await
    }

    /// Every stored repository, by path.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn repos(&self) -> Result<Vec<RepoRow>, Error> {
        Ok(
            sqlx::query!("SELECT name, path FROM repo ORDER BY path, id")
                .fetch_all(&self.pool)
                .await?
                .into_iter()
                .map(|row| RepoRow {
                    name: row.name,
                    path: row.path,
                })
                .collect(),
        )
    }

    /// Every transcript file of `provider` and how far it has been parsed, by file key.
    ///
    /// # Errors
    ///
    /// A database error, or a stored value that does not read back.
    pub async fn source_files(&self, provider: &str) -> Result<Vec<SourceFile>, Error> {
        let rows = sqlx::query!(
            "SELECT file_key, path, size, parsed_offset, parser_version, last_line_hash,
                    parsed_lines, unknown_lines, usage_lines, unbilled_lines, last_ts_ms, context
             FROM source_file WHERE provider = ? ORDER BY file_key",
            provider,
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(SourceFile {
                    provider: provider.to_owned(),
                    file_key: row.file_key,
                    path: row.path,
                    size: from_db(row.size, "file size")?,
                    parsed_offset: from_db(row.parsed_offset, "parsed offset")?,
                    parser_version: u32::try_from(row.parser_version).map_err(|_| {
                        Error::Corrupt(format!("parser version {}", row.parser_version))
                    })?,
                    last_line_hash: row.last_line_hash,
                    parsed_lines: row
                        .parsed_lines
                        .map(|n| from_db(n, "parsed lines"))
                        .transpose()?,
                    unknown_lines: row
                        .unknown_lines
                        .map(|n| from_db(n, "unknown lines"))
                        .transpose()?,
                    usage_lines: row
                        .usage_lines
                        .map(|n| from_db(n, "usage lines"))
                        .transpose()?,
                    unbilled_lines: row
                        .unbilled_lines
                        .map(|n| from_db(n, "unbilled lines"))
                        .transpose()?,
                    last_ts_ms: row.last_ts_ms,
                    context: row.context,
                })
            })
            .collect()
    }

    /// The price table as stored now.
    ///
    /// # Errors
    ///
    /// A database error, or rows that do not form a valid table.
    pub async fn price_table(&self) -> Result<PriceTable, Error> {
        let mut conn = self.pool.acquire().await?;
        load_price_table(&mut conn).await
    }

    /// The bill of the messages with `from_ms <= ts < to_ms`, each priced by the row valid at
    /// its time.
    ///
    /// # Errors
    ///
    /// A database error, or a stored value that does not read back.
    pub async fn bill(&self, from_ms: i64, to_ms: i64) -> Result<Bill, Error> {
        let mut conn = self.pool.acquire().await?;
        // One read transaction, so the prices and the messages are one snapshot.
        let mut tx = sqlx::Connection::begin(&mut *conn).await?;
        let table = load_price_table(&mut tx).await?;
        let rows = sqlx::query!(
            r#"SELECT md.name AS model, m.ts_ms,
                      m.input_tokens, m.cache_write_5m_tokens, m.cache_write_1h_tokens,
                      m.cache_read_tokens, m.output_tokens
               FROM message m JOIN model md ON md.id = m.model_id
               WHERE m.ts_ms >= ? AND m.ts_ms < ?"#,
            from_ms,
            to_ms,
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;

        let mut tokens = Tokens::default();
        let mut cost = Cost::ZERO;
        let mut unpriced = BTreeMap::new();
        for row in &rows {
            let t = Tokens {
                input: from_db(row.input_tokens, "input tokens")?,
                cache_write_5m: from_db(row.cache_write_5m_tokens, "cache write tokens")?,
                cache_write_1h: from_db(row.cache_write_1h_tokens, "cache write tokens")?,
                cache_read: from_db(row.cache_read_tokens, "cache read tokens")?,
                output: from_db(row.output_tokens, "output tokens")?,
            };
            tokens.input += t.input;
            tokens.cache_write_5m += t.cache_write_5m;
            tokens.cache_write_1h += t.cache_write_1h;
            tokens.cache_read += t.cache_read;
            tokens.output += t.output;
            match table.cost(&row.model, row.ts_ms, &t) {
                Ok(c) => cost = cost + c,
                Err(unknown) => *unpriced.entry(unknown.model).or_insert(0) += 1,
            }
        }
        Ok(Bill {
            messages: rows.len() as u64,
            tokens,
            cost,
            eqv: table.eqv(cost),
            unpriced,
        })
    }

    /// The bills of the messages with `from_ms <= ts < to_ms`, one per group of `by`, each
    /// message priced by the row valid at its time, with the price table they were priced by.
    /// A group with no message has no entry.
    ///
    /// # Errors
    ///
    /// A database error, or a stored value that does not read back.
    pub async fn bills(
        &self,
        from_ms: i64,
        to_ms: i64,
        by: By,
    ) -> Result<(PriceTable, BTreeMap<Group, Bill>), Error> {
        let mut conn = self.pool.acquire().await?;
        // One read transaction, so the prices and the messages are one snapshot.
        let mut tx = sqlx::Connection::begin(&mut *conn).await?;
        let table = load_price_table(&mut tx).await?;
        let rows = sqlx::query!(
            r#"SELECT md.name AS model, m.ts_ms, s.session_key, s.agent_key,
                      r.path AS "repo?: String",
                      m.input_tokens, m.cache_write_5m_tokens, m.cache_write_1h_tokens,
                      m.cache_read_tokens, m.output_tokens
               FROM message m
               JOIN model md ON md.id = m.model_id
               JOIN session s ON s.id = m.session_id
               LEFT JOIN repo r ON r.id = m.repo_id
               WHERE m.ts_ms >= ? AND m.ts_ms < ?"#,
            from_ms,
            to_ms,
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;

        let mut groups: BTreeMap<Group, Fold> = BTreeMap::new();
        for row in rows {
            let tokens = Tokens {
                input: from_db(row.input_tokens, "input tokens")?,
                cache_write_5m: from_db(row.cache_write_5m_tokens, "cache write tokens")?,
                cache_write_1h: from_db(row.cache_write_1h_tokens, "cache write tokens")?,
                cache_read: from_db(row.cache_read_tokens, "cache read tokens")?,
                output: from_db(row.output_tokens, "output tokens")?,
            };
            let group = match by {
                By::Session => Group::Session {
                    session: row.session_key,
                    agent: row.agent_key,
                },
                By::Repo => Group::Repo(row.repo),
                By::Model => Group::Model(row.model.clone()),
            };
            groups
                .entry(group)
                .or_default()
                .add(&table, &row.model, row.ts_ms, tokens);
        }
        let bills = finish_bills(groups, &table);
        Ok((table, bills))
    }

    /// The model and provider/model bills of the same half-open range and price snapshot.
    /// Each message contributes to one bill in each breakdown.
    ///
    /// # Errors
    ///
    /// A database error, or a stored value that does not read back.
    pub async fn model_bills(
        &self,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<(PriceTable, BTreeMap<Group, Bill>), Error> {
        let (table, bills, _) = self
            .scoped_model_bills(from_ms..to_ms, None, None, &[])
            .await?;
        Ok((table, bills))
    }

    /// Model bills and time bins, using one message and price snapshot.
    /// The bins are ordered, contiguous and cover the range, or empty for totals only.
    ///
    /// # Errors
    ///
    /// A database error, or a stored value that does not read back.
    pub async fn scoped_model_bills(
        &self,
        range: Range<i64>,
        repo: Option<&str>,
        provider: Option<&str>,
        bins: &[Range<i64>],
    ) -> Result<(PriceTable, BTreeMap<Group, Bill>, Vec<Bill>), Error> {
        let (table, rows) = self.usage(range.start, range.end).await?;
        let mut groups = BTreeMap::<Group, Fold>::new();
        let mut buckets: Vec<_> = bins.iter().map(|_| Fold::default()).collect();
        for row in rows {
            if repo.is_some_and(|repo| row.repo.as_deref() != Some(repo))
                || provider.is_some_and(|provider| row.provider != provider)
            {
                continue;
            }
            let cost = table.cost(&row.model, row.ts_ms, &row.tokens);
            let bin = bins.partition_point(|bin| bin.end <= row.ts_ms);
            if let Some(bucket) = buckets.get_mut(bin) {
                bucket.add_priced(row.tokens, &cost);
            }
            groups
                .entry(Group::Model(row.model.clone()))
                .or_default()
                .add_priced(row.tokens, &cost);
            groups
                .entry(Group::ProviderModel {
                    provider: row.provider,
                    model: row.model,
                })
                .or_default()
                .add_priced(row.tokens, &cost);
        }
        let bills = finish_bills(groups, &table);
        let buckets = buckets
            .into_iter()
            .map(|fold| fold.finish(&table))
            .collect();
        Ok((table, bills, buckets))
    }
}

/// How [`Reader::bills`] groups messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    /// Per context window: the window that owns each message.
    Session,
    /// Per repository each message's working directory is attributed to.
    Repo,
    /// Per model.
    Model,
}

/// The key of one group of [`Reader::bills`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    /// The provider's session id and the sub-agent id (`None` for the main transcript).
    Session {
        session: String,
        agent: Option<String>,
    },
    /// The repository's canonical path key; `None` for messages in no repository.
    Repo(Option<String>),
    /// The model id as transcripts name it.
    Model(String),
    /// The message's provider and the model id as the transcript names it.
    ProviderModel { provider: String, model: String },
}

fn finish_bills(groups: BTreeMap<Group, Fold>, table: &PriceTable) -> BTreeMap<Group, Bill> {
    groups
        .into_iter()
        .map(|(group, fold)| (group, fold.finish(table)))
        .collect()
}

/// The sums of one bill as its messages are added.
#[derive(Debug, Default)]
struct Fold {
    messages: u64,
    tokens: Tokens,
    cost: Cost,
    unpriced: BTreeMap<String, u64>,
}

impl Fold {
    fn add(&mut self, table: &PriceTable, model: &str, ts_ms: i64, t: Tokens) {
        self.add_priced(t, &table.cost(model, ts_ms, &t));
    }

    fn add_priced(&mut self, t: Tokens, cost: &Result<Cost, bosun_core::UnknownModel>) {
        self.messages += 1;
        self.tokens.input += t.input;
        self.tokens.cache_write_5m += t.cache_write_5m;
        self.tokens.cache_write_1h += t.cache_write_1h;
        self.tokens.cache_read += t.cache_read;
        self.tokens.output += t.output;
        match cost {
            Ok(c) => self.cost = self.cost + *c,
            Err(unknown) => *self.unpriced.entry(unknown.model.clone()).or_insert(0) += 1,
        }
    }

    fn finish(self, table: &PriceTable) -> Bill {
        Bill {
            messages: self.messages,
            tokens: self.tokens,
            cost: self.cost,
            eqv: table.eqv(self.cost),
            unpriced: self.unpriced,
        }
    }
}

/// Reads back a stored message in the shape [`bosun_core::merge`] takes.
pub(crate) async fn load_message(
    conn: &mut SqliteConnection,
    provider: &str,
    id: &str,
) -> Result<Option<Message>, Error> {
    let Some(row) = sqlx::query!(
        r#"SELECT m.id AS "row_id!: i64", m.ts_ms, f.file_key, s.session_key, s.agent_key,
                  md.name AS model, m.cwd,
                  m.input_tokens, m.cache_write_5m_tokens, m.cache_write_1h_tokens,
                  m.cache_read_tokens, m.output_tokens, m.usage_json
           FROM message m
           JOIN source_file f ON f.id = m.source_file_id
           JOIN session s ON s.id = m.session_id
           JOIN model md ON md.id = m.model_id
           WHERE m.provider = ? AND m.message_key = ?"#,
        provider,
        id,
    )
    .fetch_optional(&mut *conn)
    .await?
    else {
        return Ok(None);
    };

    let calls = sqlx::query!(
        "SELECT tool_use_key, name, target, input_bytes, result_bytes, is_error,
                command_hash, command_text, call_ts_ms, result_ts_ms, result_media_bytes
         FROM tool_call WHERE message_id = ?",
        row.row_id,
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut tool_calls = BTreeMap::new();
    for call in calls {
        tool_calls.insert(
            call.tool_use_key,
            ToolCall {
                name: call.name,
                target: call.target,
                input_bytes: from_db(call.input_bytes, "tool input bytes")?,
                result_bytes: from_db(call.result_bytes, "tool result bytes")?,
                is_error: call.is_error != 0,
                command_hash: call.command_hash,
                command_text: call.command_text,
                call_ts_ms: call.call_ts_ms,
                result_ts_ms: call.result_ts_ms,
                result_media_bytes: match call.result_media_bytes {
                    Some(media) => from_db(media, "tool result media bytes")?,
                    None => 0,
                },
            },
        );
    }

    let raw = serde_json::from_str(&row.usage_json)
        .map_err(|e| Error::Corrupt(format!("usage of message {provider}/{id}: {e}")))?;
    Ok(Some(Message {
        provider: provider.to_owned(),
        id: id.to_owned(),
        origin: Origin {
            ts_ms: row.ts_ms,
            file: row.file_key,
            window: WindowKey {
                session_id: row.session_key,
                agent_id: row.agent_key,
            },
        },
        model: row.model,
        cwd: row.cwd,
        usage: Usage {
            tokens: Tokens {
                input: from_db(row.input_tokens, "input tokens")?,
                cache_write_5m: from_db(row.cache_write_5m_tokens, "cache write tokens")?,
                cache_write_1h: from_db(row.cache_write_1h_tokens, "cache write tokens")?,
                cache_read: from_db(row.cache_read_tokens, "cache read tokens")?,
                output: from_db(row.output_tokens, "output tokens")?,
            },
            raw,
        },
        tool_calls,
    }))
}

/// The stored price rows as a [`PriceTable`]. The reference model is the one whose rows carry
/// the reference flag; there must be exactly one.
pub(crate) async fn load_price_table(conn: &mut SqliteConnection) -> Result<PriceTable, Error> {
    let rows = sqlx::query!(
        "SELECT model, valid_from_ms, valid_to_ms, prompt_threshold,
                input, cache_write_5m, cache_write_1h, cache_read, output, is_reference
         FROM price ORDER BY id"
    )
    .fetch_all(conn)
    .await?;
    let mut reference: Option<String> = None;
    let mut table = Vec::with_capacity(rows.len());
    for row in rows {
        if row.is_reference != 0 {
            match &reference {
                Some(model) if *model != row.model => {
                    return Err(Error::Corrupt(format!(
                        "two reference models in the price table: {model} and {}",
                        row.model
                    )));
                }
                _ => reference = Some(row.model.clone()),
            }
        }
        table.push(PriceRow {
            model: row.model,
            valid_from_ms: row.valid_from_ms,
            valid_to_ms: row.valid_to_ms,
            prompt_threshold: row
                .prompt_threshold
                .map(|t| from_db(t, "prompt threshold"))
                .transpose()?,
            rates: Rates {
                input: from_db(row.input, "price")?,
                cache_write_5m: from_db(row.cache_write_5m, "price")?,
                cache_write_1h: from_db(row.cache_write_1h, "price")?,
                cache_read: from_db(row.cache_read, "price")?,
                output: from_db(row.output, "price")?,
            },
        });
    }
    let reference =
        reference.ok_or_else(|| Error::Corrupt("the price table has no reference model".into()))?;
    Ok(PriceTable::new(table, &reference)?)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use bosun_core::default_table;
    use sqlx::Connection;
    use sqlx::sqlite::SqliteConnectOptions;

    use super::*;
    use crate::writer::tests::{record, source_file, write};
    use crate::{Options, PriceChange, Store, Write};

    /// Every column of every message row, in key order.
    async fn message_rows(store: &Store) -> Vec<String> {
        sqlx::query!(
            r#"SELECT id AS "id!: i64", provider, message_key, session_id, source_file_id, ts_ms,
                      model_id, cwd, repo_id, input_tokens, cache_write_5m_tokens,
                      cache_write_1h_tokens, cache_read_tokens, output_tokens, usage_json,
                      parser_version
               FROM message ORDER BY id"#
        )
        .fetch_all(store.reader().pool())
        .await
        .unwrap()
        .into_iter()
        .map(|r| format!("{r:?}"))
        .collect()
    }

    #[tokio::test]
    async fn the_price_table_is_seeded_from_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("bosun.db"), Options::default())
            .await
            .unwrap();
        assert_eq!(store.reader().price_table().await.unwrap(), default_table());
        store.close().await.unwrap();
    }

    async fn price_fixture(path: &Path) -> SqliteConnection {
        let store = Store::open(path, Options::default()).await.unwrap();
        store.close().await.unwrap();
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_database_seeded_before_a_model_existed_gains_its_rows_at_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bosun.db");
        let mut conn = price_fixture(&path).await;
        sqlx::query("DELETE FROM price WHERE model LIKE 'gpt-%'")
            .execute(&mut conn)
            .await
            .unwrap();
        conn.close().await.unwrap();

        // The first reopen adds the GPT rows. The second sees the same rows and version.
        let defaults = default_table();
        for _ in 0..2 {
            let store = Store::open(&path, Options::default()).await.unwrap();
            assert_eq!(store.reader().price_table().await.unwrap(), defaults);
            let versions: Vec<i64> =
                sqlx::query_scalar("SELECT DISTINCT version FROM price WHERE model LIKE 'gpt-%'")
                    .fetch_all(store.reader().pool())
                    .await
                    .unwrap();
            assert_eq!(versions, [2]);
            store.close().await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_model_the_user_priced_is_never_topped_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bosun.db");
        let mut conn = price_fixture(&path).await;
        // A closed row with a threshold could coexist with a default row for all prompts.
        sqlx::raw_sql(
            "DELETE FROM price WHERE is_reference = 0;
             UPDATE price SET model = 'user-reference' WHERE is_reference = 1;
             INSERT INTO price (version, model, valid_from_ms, valid_to_ms, prompt_threshold,
                                input, cache_write_5m, cache_write_1h, cache_read, output)
             VALUES (4, 'gpt-6.2-sol', 1000, 2000, 100000, 3000000, 3000000, 3000000,
                     200000, 12000000);",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        conn.close().await.unwrap();

        let store = Store::open(&path, Options::default()).await.unwrap();
        let table = store.reader().price_table().await.unwrap();
        assert_eq!(table.reference_model(), "user-reference");
        let model_rows: Vec<_> = table
            .rows()
            .iter()
            .filter(|row| row.model == "gpt-6.2-sol")
            .collect();
        assert_eq!(
            model_rows,
            [&PriceRow {
                model: "gpt-6.2-sol".to_owned(),
                valid_from_ms: 1_000,
                valid_to_ms: Some(2_000),
                prompt_threshold: Some(100_000),
                rates: Rates {
                    input: 3_000_000,
                    cache_write_5m: 3_000_000,
                    cache_write_1h: 3_000_000,
                    cache_read: 200_000,
                    output: 12_000_000,
                },
            }]
        );
        let versions: Vec<i64> =
            sqlx::query_scalar("SELECT DISTINCT version FROM price ORDER BY version")
                .fetch_all(store.reader().pool())
                .await
                .unwrap();
        assert_eq!(versions, [1, 4, 5]);
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn grouped_bills_partition_the_bill() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("bosun.db"), Options::default())
            .await
            .unwrap();
        let mut elsewhere = record("m3", "f2", 3_000, 30, &[]);
        elsewhere.cwd = "/elsewhere".to_owned();
        elsewhere.model = "claude-sonnet-5".to_owned();
        store
            .writer()
            .write(vec![
                Write::Repo(crate::Repo {
                    name: None,
                    path: "/work/repo".to_owned(),
                    remote: None,
                    default_branch: None,
                }),
                source_file("f1"),
                source_file("f2"),
                write(record("m1", "f1", 1_000, 10, &[])),
                write(record("m2", "f1", 2_000, 20, &[])),
                write(elsewhere),
            ])
            .await
            .unwrap();
        let reader = store.reader();
        let whole = reader.bill(0, i64::MAX).await.unwrap();
        for by in [By::Session, By::Repo, By::Model] {
            let (_, bills) = reader.bills(0, i64::MAX, by).await.unwrap();
            assert_eq!(bills.len(), 2, "{by:?}: {bills:?}");
            let messages: u64 = bills.values().map(|b| b.messages).sum();
            let output: u64 = bills.values().map(|b| b.tokens.output).sum();
            let cost: Cost = bills.values().map(|b| b.cost).sum();
            assert_eq!(
                (messages, output, cost),
                (whole.messages, whole.tokens.output, whole.cost),
                "{by:?}"
            );
        }
        let (_, by_session) = reader.bills(0, i64::MAX, By::Session).await.unwrap();
        let f1 = &by_session[&Group::Session {
            session: "session-f1".to_owned(),
            agent: None,
        }];
        assert_eq!((f1.messages, f1.tokens.output), (2, 30));
        let (_, by_repo) = reader.bills(0, i64::MAX, By::Repo).await.unwrap();
        assert_eq!(by_repo[&Group::Repo(None)].tokens.output, 30);
        let (_, in_range) = reader.bills(1_500, 3_000, By::Model).await.unwrap();
        assert_eq!(
            in_range.keys().collect::<Vec<_>>(),
            [&Group::Model("claude-opus-5-5".to_owned())]
        );
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn changing_a_price_changes_the_bill_and_no_message_row() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("bosun.db"), Options::default())
            .await
            .unwrap();
        let mut unknown = record("m3", "f1", 3_000, 9, &[]);
        unknown.model = "no-such-model".to_owned();
        store
            .writer()
            .write(vec![
                source_file("f1"),
                write(record("m1", "f1", 1_000, 100, &["a"])),
                write(record("m2", "f1", 2_000, 200, &[])),
                write(unknown),
            ])
            .await
            .unwrap();

        let before = store.reader().bill(0, i64::MAX).await.unwrap();
        let rows_before = message_rows(&store).await;
        assert_eq!(before.messages, 3);
        assert_eq!(
            before.unpriced,
            BTreeMap::from([("no-such-model".to_owned(), 1)])
        );

        // Opus 5.5 at twice its price from 1 500 ms on: m1 keeps its price, m2 doubles.
        let opus = default_table()
            .rows()
            .iter()
            .find(|r| r.model == "claude-opus-5-5")
            .unwrap()
            .rates;
        let double = Rates {
            input: opus.input * 2,
            cache_write_5m: opus.cache_write_5m * 2,
            cache_write_1h: opus.cache_write_1h * 2,
            cache_read: opus.cache_read * 2,
            output: opus.output * 2,
        };
        store
            .writer()
            .write(vec![Write::ChangePrice(PriceChange {
                model: "claude-opus-5-5".to_owned(),
                prompt_threshold: None,
                from_ms: 1_500,
                rates: double,
            })])
            .await
            .unwrap();

        let after = store.reader().bill(0, i64::MAX).await.unwrap();
        let m2 = store.reader().bill(2_000, 2_001).await.unwrap();
        let m2_before = opus.cost(&record("m2", "f1", 2_000, 200, &[]).usage.tokens);
        assert_eq!(
            m2.cost,
            m2_before + m2_before,
            "m2 is priced at the new rate"
        );
        assert_eq!(after.cost, before.cost + m2_before, "m1 keeps the old rate");
        assert_eq!(
            after.tokens, before.tokens,
            "raw tokens do not depend on prices"
        );
        assert_eq!(
            message_rows(&store).await,
            rows_before,
            "a message row changed"
        );

        // A change that does not follow the current row is refused, and nothing changes.
        let err = store
            .writer()
            .write(vec![Write::ChangePrice(PriceChange {
                model: "claude-opus-5-5".to_owned(),
                prompt_threshold: None,
                from_ms: 1_000,
                rates: opus,
            })])
            .await
            .unwrap_err();
        assert!(matches!(err, Error::PriceChange(_)), "{err}");
        assert_eq!(store.reader().bill(0, i64::MAX).await.unwrap(), after);
        store.close().await.unwrap();
    }
}
