//! Bounded Telegram reports from an identity's board and recorded execution state.

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use bosun_core::{ParkReason, State};
use bosun_notify::telegram::TEXT_CAP;
use bosun_queue::{Column, ItemId};
use bosun_store::{
    BoardPagePosition, BoardPageQuery, BoardPageRow, CardColumn, Reader, StoredItem, WindowSource,
};
use tokio::sync::Semaphore;
use tokio::time::Instant;

use crate::executor::{blocking, item_id, of_repo, queue_column, store_column};
use crate::repo_set::{RepoSet, Snapshot};

const CARDS: u16 = 8;
const REPOS: usize = 20;
const COUNTS_TEXT: usize = 1_800;
const LEGACY_BUDGET: Duration = Duration::from_secs(3);
const LIMITS: usize = 6;
const DAY_MS: i64 = 86_400_000;

#[derive(Clone, Copy)]
pub(super) enum Pagination {
    Text,
    Menu(Option<BoardPagePosition>),
}

#[derive(Clone, Copy, Default)]
pub(super) struct Page {
    pub(super) after: Option<BoardPagePosition>,
    pub(super) next: Option<BoardPagePosition>,
}

#[derive(Clone)]
pub(super) struct Report {
    pub(super) text: String,
    pub(super) page: Page,
}

impl From<String> for Report {
    fn from(text: String) -> Self {
        Self {
            text,
            page: Page::default(),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Command<'a> {
    Card { id: u64, repo: Option<&'a str> },
    Attention(Option<&'a str>),
    Queue(Option<&'a str>),
    Usage(&'static str),
}

impl<'a> Command<'a> {
    pub(super) fn parse(
        name: &str,
        first: Option<&'a str>,
        second: Option<&'a str>,
        extra: bool,
    ) -> Option<Self> {
        Some(match name {
            "/card" => match first.and_then(parse_id).filter(|_| !extra) {
                Some(id) => Self::Card { id, repo: second },
                None => Self::Usage("Usage: /card C-ID [repo] (for example, /card C-12)."),
            },
            "/attention" if second.is_none() => Self::Attention(first),
            "/attention" => Self::Usage("Usage: /attention [repo]."),
            "/queue" if second.is_none() => Self::Queue(first),
            "/queue" => Self::Usage("Usage: /queue [repo]."),
            _ => return None,
        })
    }

    pub(super) fn unavailable(self) -> &'static str {
        match self {
            Self::Card { .. } => "Card unavailable.",
            Self::Attention(_) => "Attention unavailable.",
            Self::Queue(_) => "Queue unavailable.",
            Self::Usage(text) => text,
        }
    }
}

fn parse_id(text: &str) -> Option<u64> {
    let digits = text
        .strip_prefix("C-")
        .or_else(|| text.strip_prefix("c-"))?;
    if digits.len() > 19 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let id: i64 = digits.parse().ok()?;
    u64::try_from(id).ok().filter(|&id| id != 0)
}

pub(super) struct BoardReports {
    reader: Reader,
    repos: RepoSet,
    include_titles: bool,
    legacy_read: Arc<Semaphore>,
}

impl BoardReports {
    pub(super) fn new(reader: Reader, repos: RepoSet, include_titles: bool) -> Self {
        Self {
            reader,
            repos,
            include_titles,
            legacy_read: Arc::new(Semaphore::new(1)),
        }
    }

    pub(super) async fn answer(&self, command: Command<'_>, paging: Pagination) -> Report {
        let (Command::Card { repo, .. } | Command::Attention(repo) | Command::Queue(repo)) =
            command
        else {
            return command.unavailable().to_owned().into();
        };
        let snapshot = self.repos.snapshot();
        if let Some(repo) = repo
            && snapshot
                .list
                .binary_search_by(|(name, _)| name.as_str().cmp(repo))
                .is_err()
        {
            return "Unknown repository. Use its exact configured name or check /queue."
                .to_owned()
                .into();
        }
        let result = match command {
            Command::Card { id, .. } => self.card(id, repo, &snapshot).await.map(Report::from),
            Command::Attention(_) => {
                self.list(CardColumn::NeedsYou, repo, &snapshot, String::new(), paging)
                    .await
            }
            Command::Queue(Some(_)) => {
                self.list(CardColumn::Ready, repo, &snapshot, String::new(), paging)
                    .await
            }
            Command::Queue(None) => {
                let counts = self.queue_counts(&snapshot).await;
                self.list(CardColumn::Ready, None, &snapshot, counts, paging)
                    .await
            }
            Command::Usage(_) => unreachable!(),
        };
        result.unwrap_or_else(|_| command.unavailable().to_owned().into())
    }

    async fn card(
        &self,
        id: u64,
        repo: Option<&str>,
        snapshot: &Snapshot,
    ) -> Result<String, bosun_store::Error> {
        let search = format!("C-{id}");
        for archived in [false, true] {
            let page = self
                .reader
                .board_page(BoardPageQuery {
                    column: None,
                    repo,
                    archived,
                    search: Some(&search),
                    label: None,
                    limit: 1,
                    after: None,
                })
                .await?;
            if let Some(row) = page.rows.into_iter().next() {
                return Ok(self.card_line(row, snapshot).await);
            }
        }
        Ok(format!("Card C-{id} was not found."))
    }

    async fn list(
        &self,
        column: CardColumn,
        repo: Option<&str>,
        snapshot: &Snapshot,
        mut text: String,
        paging: Pagination,
    ) -> Result<Report, bosun_store::Error> {
        let heading = if column == CardColumn::Ready {
            "Ready"
        } else {
            "Attention"
        };
        let mut after = match paging {
            Pagination::Text => None,
            Pagination::Menu(after) => after,
        };
        let query = |after| BoardPageQuery {
            column: Some(column),
            repo,
            archived: false,
            search: None,
            label: None,
            limit: CARDS,
            after,
        };
        let mut page = self.reader.board_page(query(after)).await;
        if matches!(page, Err(bosun_store::Error::BoardPageChanged)) {
            after = None;
            page = self.reader.board_page(query(after)).await;
        }
        let page = match page {
            Ok(page) => page,
            Err(error) if text.is_empty() => return Err(error),
            Err(_) => return Ok(format!("{text}\n{heading} unavailable.").into()),
        };
        // Preserve the original counts-only reply for a legacy board without local Ready cards.
        if page.total == 0 && !text.is_empty() && !snapshot.list.iter().any(|(_, r)| native(r)) {
            return Ok(text.into());
        }
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        let noun = if page.total == 1 { "card" } else { "cards" };
        let _ = write!(text, "{heading}: {} {noun}", page.total);
        let mut shown = 0;
        let rows = page.rows.len();
        for row in page.rows {
            let mut line = self.card_line(row, snapshot).await;
            // Reserve space for the count of omitted cards.
            let room = TEXT_CAP - text.encode_utf16().count() - 48;
            if matches!(paging, Pagination::Menu(_)) {
                // Fit every row before advancing the cursor, even with long Unicode titles.
                let limit = room / (rows - shown) - 1;
                if line.encode_utf16().count() > limit {
                    let mut remaining = limit - 1;
                    let end = line
                        .char_indices()
                        .find_map(|(index, ch)| match remaining.checked_sub(ch.len_utf16()) {
                            Some(rest) => {
                                remaining = rest;
                                None
                            }
                            None => Some(index),
                        })
                        .expect("an oversized row crosses the limit");
                    line.truncate(end);
                    line.push('…');
                }
            } else if line.encode_utf16().count() + 1 > room {
                break;
            }
            let _ = write!(text, "\n{line}");
            shown += 1;
        }
        if u64::try_from(shown).unwrap_or(u64::MAX) < page.total {
            let _ = write!(text, "\nShowing {shown} of {} cards.", page.total);
        }
        Ok(Report {
            text,
            page: Page {
                after,
                next: page.next,
            },
        })
    }

    async fn card_line(&self, row: BoardPageRow, snapshot: &Snapshot) -> String {
        let mut text = format!("C-{} — {}", row.id, queue_column(row.column));
        if row.archived_ms.is_some() {
            text.push_str(" (archived)");
        } else {
            let repo = snapshot
                .list
                .binary_search_by(|(name, _)| name.cmp(&row.repo));
            match repo {
                Ok(at) => {
                    let (name, repo) = &snapshot.list[at];
                    match self.reader.item(&item_id(name, ItemId(row.id))).await {
                        Ok(Some(stored)) if of_repo(&stored, name, repo) => {
                            append_run(&mut text, &stored, row.column);
                        }
                        Ok(_) => append_next_action(&mut text, row.column),
                        Err(_) => text.push_str(" · run state unavailable"),
                    }
                }
                Err(_) => append_next_action(&mut text, row.column),
            }
        }
        // Mutant (`mutant_follow_tg_query_exposes_titles`): report titles without the separate opt-in.
        if self.include_titles || bosun_mutant::mutant!("mutant_follow_tg_query_exposes_titles") {
            let title = report_title(&row.title);
            if !title.is_empty() {
                let _ = write!(text, " — {title}");
            }
        }
        text
    }

    async fn queue_counts(&self, snapshot: &Snapshot) -> String {
        let mut text = format!("Queue: {} repositories", snapshot.list.len());
        let deadline = Instant::now() + LEGACY_BUDGET;
        let mut shown = 0;
        for (name, repo) in snapshot.list.iter().take(REPOS) {
            let counts = if native(repo) {
                self.reader
                    .card_column_counts(name)
                    .await
                    .ok()
                    .map(|counts| {
                        Column::ALL.map(|column| {
                            counts
                                .iter()
                                .find(|(stored, _)| *stored == store_column(column))
                                .map_or(0, |(_, count)| *count)
                        })
                    })
            } else {
                self.legacy_counts(snapshot, name, deadline).await
            };
            let name = cap(name, 48);
            let mut line = format!("\n{name}:");
            if let Some(counts) = counts {
                for (column, count) in Column::ALL.into_iter().zip(counts) {
                    let _ = write!(line, " {column} {count}");
                }
            } else {
                line.push_str(" unavailable");
            }
            if text.len() + line.len() > COUNTS_TEXT {
                break;
            }
            text.push_str(&line);
            shown += 1;
        }
        if shown < snapshot.list.len() {
            let _ = write!(text, "\n{} more repositories", snapshot.list.len() - shown);
        }
        text
    }

    async fn legacy_counts(
        &self,
        snapshot: &Snapshot,
        name: &str,
        deadline: Instant,
    ) -> Option<[u64; Column::ALL.len()]> {
        if Instant::now() >= deadline {
            return None;
        }
        let queue = snapshot.boards.get(name)?.as_ref().ok()?.queue.clone();
        // A timed-out blocking poll may still be finishing. Keep its permit until it returns.
        let permit = self.legacy_read.clone().try_acquire_owned().ok()?;
        tokio::time::timeout_at(
            deadline,
            blocking(move || {
                let _permit = permit;
                let cards = queue.poll(None).ok()?;
                Some(Column::ALL.map(|column| {
                    cards
                        .cards
                        .iter()
                        .filter(|card| card.column == column)
                        .count() as u64
                }))
            }),
        )
        .await
        .ok()
        .flatten()
    }
}

fn native(repo: &bosun_config::Repo) -> bool {
    matches!(repo.queue, Some(bosun_config::Queue::Board))
}

fn append_run(text: &mut String, stored: &StoredItem, column: CardColumn) {
    let item = &stored.item;
    let state = item.state;
    let current = match state.column() {
        Some(owned) => crate::executor::outbox::owned(owned).column() == queue_column(column),
        None => state == State::Ready && column == CardColumn::Ready,
    };
    if !current {
        append_next_action(text, column);
        return;
    }
    if state.is_active() {
        let _ = write!(text, " · {}", state.as_str());
    }
    if let Some(attempt) = &item.attempt {
        let phase = attempt.state.as_str().replace('_', " ");
        let _ = write!(text, " · attempt {} ({phase})", attempt.number);
    }
    match state {
        State::NeedsYou(reason) => {
            let reason = bosun_store::reason_name(reason).replace('_', " ");
            let _ = write!(text, " · {reason}");
        }
        State::Parked(park) => text.push_str(match park.reason {
            ParkReason::Limit => " · waiting for provider capacity",
            ParkReason::Paused => " · paused",
            ParkReason::Killed => " · waiting for kill switch",
            ParkReason::DailyCap => " · waiting for daily budget",
            ParkReason::Unready => " · waiting for a resource",
        }),
        State::Ready => append_next_action(text, column),
        _ => {}
    }
}

fn append_next_action(text: &mut String, column: CardColumn) {
    text.push_str(match column {
        CardColumn::Backlog => " · awaiting scheduling",
        CardColumn::Ready => " · waiting for the scheduler",
        CardColumn::InProgress | CardColumn::Verify => " · see run status on the board",
        CardColumn::NeedsYou => " · review on the board",
        CardColumn::Done => "",
    });
}

pub(super) fn cap(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

fn report_title(title: &str) -> String {
    // Redact before cutting so the cut cannot hide part of a token from the redactor.
    if title.len() > 8_192 {
        return "[title omitted]".to_owned();
    }
    let clean = bosun_core::publish::scrub(title);
    if clean.contains(['/', '\\']) {
        return "[title omitted]".to_owned();
    }
    let line = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    cap(&line, 80)
}

pub(super) async fn append_limits(text: &mut String, reader: &Reader, now: i64) {
    match reader.limit_samples("codex").await {
        Ok(samples) if !samples.is_empty() => {
            text.push_str("\nCodex observed limits:");
            let total = samples.len();
            for sample in samples.into_iter().take(LIMITS) {
                let reset = sample.reset_ms.unwrap_or_else(|| {
                    sample
                        .observed_ms
                        .saturating_add(i64::from(sample.window_minutes) * 60_000)
                });
                let used = sample.used_bp;
                let _ = write!(
                    text,
                    "\n  {}m window: {}.{:02}% used",
                    sample.window_minutes,
                    used / 100,
                    used % 100,
                );
                append_freshness(text, sample.observed_ms, reset, now);
            }
            append_omitted(text, total - total.min(LIMITS));
        }
        Ok(_) => text.push_str("\nCodex observed limits unavailable (no observations)."),
        Err(_) => text.push_str("\nCodex observed limits unavailable."),
    }
    match reader.limit_windows(now.saturating_sub(DAY_MS)).await {
        Ok(windows) => {
            let mut reported = windows.into_iter().rev().filter(|window| {
                window.provider == "claude" && window.source == WindowSource::Reported
            });
            if let Some(first) = reported.next() {
                text.push_str("\nClaude observed limits:");
                for window in std::iter::once(first).chain(reported.by_ref()).take(LIMITS) {
                    text.push_str("\n  Limit reached");
                    append_freshness(text, window.start_ms, window.reset_ms, now);
                }
                append_omitted(text, reported.count());
            } else {
                text.push_str("\nClaude observed limits unavailable (no recent observations).");
            }
        }
        Err(_) => text.push_str("\nClaude observed limits unavailable."),
    }
}

fn append_omitted(text: &mut String, omitted: usize) {
    if omitted > 0 {
        let _ = write!(text, "\n  {omitted} more windows");
    }
}

fn append_freshness(text: &mut String, observed: i64, reset: i64, now: i64) {
    if observed > now.saturating_add(30_000) {
        text.push_str(" · observation time unavailable");
        return;
    }
    let age = now.saturating_sub(observed).max(0) / 60_000;
    let freshness = if reset > now {
        "current window"
    } else {
        "stale"
    };
    let _ = write!(text, " · {freshness}, observed {age}m ago");
}
