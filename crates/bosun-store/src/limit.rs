//! The account's limit windows (#10, stage 4), since migration 0029: one row per window of a
//! provider seen at its limit, keyed by provider, kind and reset. In a database the account is
//! its provider (#2: one database per identity, at most one account per provider).
//! [`crate::Write::LimitWindow`] stores a window, keeping its first sighting when the same one
//! is seen again; [`Reader::limit_windows`] reads the windows that reset after a time, and #269
//! holds the account's repositories until a window's reset. [`Reader::spend`] is the eqv one
//! provider spent in a span, split into run and interactive sessions: what the account's reserve
//! reads (#10).
//! [`Reader::limit_samples`] reads the account's latest reported usage of each window, keyed
//! by provider, bucket and length (#334, migration 0040).

use bosun_core::{Cost, Eqv, LimitSample, Tokens};
use sqlx::sqlite::SqliteConnection;

use crate::error::{Error, from_db};
use crate::read::{Reader, load_price_table};

/// The eqv of a span's messages of one provider, split by the kind of their session's root (a
/// sub-agent window counts as the session that spawned it), each message priced by the row
/// valid at its time. An unpriced message adds nothing to either figure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spend {
    /// The eqv of the messages of run sessions (sessions bosun spawned).
    pub run: Eqv,
    /// The eqv of the messages of every other session.
    pub interactive: Eqv,
    /// The messages in the span, priced or not.
    pub messages: u64,
}

/// The longest stored kind, in characters.
pub const KIND_CAP: usize = 64;

/// The kind of a window whose provider named none.
const OTHER_KIND: &str = "other";

/// Where a window's reset came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowSource {
    /// Parsed from the provider's output (a message or a status).
    Reported,
    /// Learned from spend (later, #10); nothing writes it yet.
    Inferred,
}

impl WindowSource {
    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reported => "reported",
            Self::Inferred => "inferred",
        }
    }

    fn parse(s: &str) -> Result<Self, Error> {
        match s {
            "reported" => Ok(Self::Reported),
            "inferred" => Ok(Self::Inferred),
            other => Err(Error::Corrupt(format!("limit window source {other:?}"))),
        }
    }
}

/// One limit window of an account: the write and the row read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitWindow {
    /// The runner's provider: `claude`.
    pub provider: String,
    /// The window as the provider named it (`five_hour`, `seven_day`, ...); `other`
    /// when it named none. Stored cut to [`KIND_CAP`] characters.
    pub kind: String,
    /// The observed start: when bosun first saw the window at its limit, not its real start
    /// (the provider reports only the reset).
    pub start_ms: i64,
    /// When the window resets.
    pub reset_ms: i64,
    /// Where the reset came from.
    pub source: WindowSource,
}

/// `kind` as stored: cut to [`KIND_CAP`] characters, [`OTHER_KIND`] when empty.
fn stored_kind(kind: &str) -> String {
    let kind: String = kind.chars().take(KIND_CAP).collect();
    if kind.is_empty() {
        OTHER_KIND.to_owned()
    } else {
        kind
    }
}

/// Stores `window`: the same provider, kind and reset again keeps one row with the earlier
/// start, and `reported` wins over `inferred`.
pub(crate) async fn store(conn: &mut SqliteConnection, window: &LimitWindow) -> Result<(), Error> {
    let kind = stored_kind(&window.kind);
    let source = window.source.as_str();
    // Mutant (`mutant_store_window_keeps_last_sighting`): a sighting again replaces the start.
    if bosun_mutant::mutant!("mutant_store_window_keeps_last_sighting") {
        sqlx::query!(
            "INSERT INTO limit_window (provider, kind, start_ms, reset_ms, source)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (provider, kind, reset_ms) DO UPDATE SET
                 start_ms = excluded.start_ms,
                 source = CASE WHEN 'reported' IN (limit_window.source, excluded.source)
                               THEN 'reported' ELSE 'inferred' END",
            window.provider,
            kind,
            window.start_ms,
            window.reset_ms,
            source,
        )
        .execute(conn)
        .await?;
    } else {
        sqlx::query!(
            "INSERT INTO limit_window (provider, kind, start_ms, reset_ms, source)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (provider, kind, reset_ms) DO UPDATE SET
                 start_ms = min(limit_window.start_ms, excluded.start_ms),
                 source = CASE WHEN 'reported' IN (limit_window.source, excluded.source)
                               THEN 'reported' ELSE 'inferred' END",
            window.provider,
            kind,
            window.start_ms,
            window.reset_ms,
            source,
        )
        .execute(conn)
        .await?;
    }
    Ok(())
}

/// Stores the sample if its window has no sample or the stored sample was observed earlier.
pub(crate) async fn store_sample(
    conn: &mut SqliteConnection,
    sample: &LimitSample,
) -> Result<(), Error> {
    let bucket: String = sample
        .bucket
        .chars()
        .take(LimitSample::BUCKET_CAP)
        .collect();
    let window_minutes = i64::from(sample.window_minutes);
    let used_bp = i64::from(sample.used_bp);
    // Mutant (`mutant_store_limit_sample_last_write`): the last write replaces any sample.
    let last_write = bosun_mutant::mutant!("mutant_store_limit_sample_last_write");
    sqlx::query!(
        "INSERT INTO limit_sample (provider, bucket, window_minutes, used_bp, reset_ms, observed_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (provider, bucket, window_minutes) DO UPDATE SET
             used_bp = excluded.used_bp,
             reset_ms = excluded.reset_ms,
             observed_ms = excluded.observed_ms
         WHERE excluded.observed_ms > limit_sample.observed_ms OR ?7",
        sample.provider,
        bucket,
        window_minutes,
        used_bp,
        sample.reset_ms,
        sample.observed_ms,
        last_write,
    )
    .execute(conn)
    .await?;
    Ok(())
}

impl Reader {
    /// The limit windows whose reset is after `after_ms`, by provider, reset and kind
    /// (`after_ms = 0`: every window with a reset after the epoch).
    ///
    /// # Errors
    ///
    /// A database error, or a stored source this binary does not know.
    pub async fn limit_windows(&self, after_ms: i64) -> Result<Vec<LimitWindow>, Error> {
        // Mutant (`mutant_store_windows_unfiltered`): every window is read, reset or not.
        let after_ms = if bosun_mutant::mutant!("mutant_store_windows_unfiltered") {
            i64::MIN
        } else {
            after_ms
        };
        let rows = sqlx::query!(
            "SELECT provider, kind, start_ms, reset_ms, source FROM limit_window
             WHERE reset_ms > ?
             ORDER BY provider, reset_ms, kind",
            after_ms,
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(LimitWindow {
                    provider: row.provider,
                    kind: row.kind,
                    start_ms: row.start_ms,
                    reset_ms: row.reset_ms,
                    source: WindowSource::parse(&row.source)?,
                })
            })
            .collect()
    }

    /// The latest reported usage of each window of `provider`, ordered by bucket and length.
    ///
    /// # Errors
    ///
    /// A database error, or a stored value out of range.
    pub async fn limit_samples(&self, provider: &str) -> Result<Vec<LimitSample>, Error> {
        let rows = sqlx::query!(
            "SELECT provider, bucket, window_minutes, used_bp, reset_ms, observed_ms
             FROM limit_sample WHERE provider = ? ORDER BY bucket, window_minutes",
            provider,
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(LimitSample {
                    provider: row.provider,
                    bucket: row.bucket,
                    window_minutes: u32::try_from(row.window_minutes).map_err(|_| {
                        Error::Corrupt(format!("limit sample window length {}", row.window_minutes))
                    })?,
                    used_bp: u32::try_from(row.used_bp).map_err(|_| {
                        Error::Corrupt(format!("limit sample basis points {}", row.used_bp))
                    })?,
                    reset_ms: row.reset_ms,
                    observed_ms: row.observed_ms,
                })
            })
            .collect()
    }

    /// The spend of `provider`'s messages with `from_ms <= ts < to_ms`, split into run and
    /// interactive sessions by the kind of each message's root session (#10), each message
    /// priced by the row valid at its time, in one read transaction.
    ///
    /// # Errors
    ///
    /// A database error, or a stored value that does not read back.
    pub async fn spend(&self, provider: &str, from_ms: i64, to_ms: i64) -> Result<Spend, Error> {
        let mut conn = self.pool.acquire().await?;
        // One read transaction, so the prices and the messages are one snapshot.
        let mut tx = sqlx::Connection::begin(&mut *conn).await?;
        let table = load_price_table(&mut tx).await?;
        let rows = sqlx::query!(
            r#"SELECT md.name AS model, m.ts_ms,
                      coalesce(root.kind, s.kind) AS "kind!: String",
                      m.input_tokens, m.cache_write_5m_tokens, m.cache_write_1h_tokens,
                      m.cache_read_tokens, m.output_tokens
               FROM message m
               JOIN model md ON md.id = m.model_id
               JOIN session s ON s.id = m.session_id
               LEFT JOIN session root ON root.provider = s.provider
                    AND root.session_key = s.session_key AND root.agent_key IS NULL
               WHERE m.provider = ? AND m.ts_ms >= ? AND m.ts_ms < ?"#,
            provider,
            from_ms,
            to_ms,
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;

        let (mut run, mut interactive) = (Cost::ZERO, Cost::ZERO);
        for row in &rows {
            let tokens = Tokens {
                input: from_db(row.input_tokens, "input tokens")?,
                cache_write_5m: from_db(row.cache_write_5m_tokens, "cache write tokens")?,
                cache_write_1h: from_db(row.cache_write_1h_tokens, "cache write tokens")?,
                cache_read: from_db(row.cache_read_tokens, "cache read tokens")?,
                output: from_db(row.output_tokens, "output tokens")?,
            };
            let Ok(cost) = table.cost(&row.model, row.ts_ms, &tokens) else {
                continue;
            };
            // Mutant (`mutant_store_spend_kind_ignored`): every message counts as interactive.
            if row.kind == "run" && !bosun_mutant::mutant!("mutant_store_spend_kind_ignored") {
                run = run + cost;
            } else {
                interactive = interactive + cost;
            }
        }
        Ok(Spend {
            run: table.eqv(run),
            interactive: table.eqv(interactive),
            messages: rows.len() as u64,
        })
    }
}

#[cfg(test)]
mod tests;
