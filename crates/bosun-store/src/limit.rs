//! The account's limit windows (#10, stage 4), since migration 0029: one row per window of a
//! provider seen at its limit, keyed by provider, kind and reset. In a database the account is
//! its provider (#2: one database per identity, at most one account per provider).
//! [`crate::Write::LimitWindow`] stores a window, keeping its first sighting when the same one
//! is seen again; [`Reader::limit_windows`] reads the windows that reset after a time. Nothing
//! acts on them yet (#269 holds the account's other repositories until a reset).

use sqlx::sqlite::SqliteConnection;

use crate::error::Error;
use crate::read::Reader;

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
    if cfg!(mutant = "mutant_store_window_keeps_last_sighting") {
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

impl Reader {
    /// The limit windows whose reset is after `after_ms`, by provider, reset and kind
    /// (`after_ms = 0`: every window with a reset after the epoch).
    ///
    /// # Errors
    ///
    /// A database error, or a stored source this binary does not know.
    pub async fn limit_windows(&self, after_ms: i64) -> Result<Vec<LimitWindow>, Error> {
        // Mutant (`mutant_store_windows_unfiltered`): every window is read, reset or not.
        let after_ms = if cfg!(mutant = "mutant_store_windows_unfiltered") {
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
}

#[cfg(test)]
mod tests;
