//! The identity's own board as a queue for one repository (#300, #323).
//!
//! Queue calls spawn their store futures on the identity's runtime and wait for a reply.
//! Call them from the blocking pool or an ordinary thread while that runtime is running.
//! They must not be called from the only worker of a current-thread runtime.
//!
//! The claim marker and sticky report live as keyed comments while the loop uses the queue
//! trait. #300 drops both when the trait collapses.

use std::{future::Future, io, sync::mpsc};

use bosun_queue::marker;
use bosun_queue::{
    Card, Changes, Column, Comment, Cursor, Draft, ItemId, OPERATOR_AUTHOR, Owned, Queue,
    QueueError,
};
use bosun_store::{CardActor, CardColumn, CardOrigin, CardRow, NewCard, Reader, Write, Writer};
use tokio::runtime::Handle;

use super::now_ms;

const AUTHOR: &str = "bosun";

pub(super) struct OwnBoard {
    reader: Reader,
    writer: Writer,
    repo: String,
    runtime: Handle,
}

impl OwnBoard {
    pub(super) fn new(reader: Reader, writer: Writer, repo: String, runtime: Handle) -> Self {
        assert!(!repo.is_empty(), "an own board needs a repository name");
        Self {
            reader,
            writer,
            repo,
            runtime,
        }
    }

    fn wait<T: Send + 'static>(
        &self,
        future: impl Future<Output = Result<T, QueueError>> + Send + 'static,
    ) -> Result<T, QueueError> {
        let (reply, answer) = mpsc::channel();
        self.runtime.spawn(async move {
            let _ = reply.send(future.await);
        });
        answer
            .recv()
            .map_err(|error| QueueError::Io(io::Error::other(error)))?
    }

    fn write(&self, item: ItemId, change: Write) -> Result<(), QueueError> {
        let writer = self.writer.clone();
        let guard = Write::CardOnBoard {
            card: item.0,
            repo: self.repo.clone(),
        };
        self.wait(async move { writer.write(vec![guard, change]).await.map_err(store_error) })
    }

    fn write_comment(
        &self,
        item: ItemId,
        key: &str,
        body: &str,
        upsert: bool,
    ) -> Result<(), QueueError> {
        self.write(
            item,
            Write::CardCommented {
                card: item.0,
                author: AUTHOR.into(),
                key: Some(key.into()),
                body: marked_body(key, body)?,
                upsert,
                actor: CardActor::Bosun,
                at_ms: now_ms(),
            },
        )
    }

    fn set_label(&self, item: ItemId, label: &str, present: bool) -> Result<(), QueueError> {
        self.write(
            item,
            Write::CardLabelChanged {
                card: item.0,
                label: label.into(),
                present,
                actor: CardActor::Bosun,
                at_ms: now_ms(),
            },
        )
    }
}

impl Queue for OwnBoard {
    fn poll(&self, cursor: Option<&Cursor>) -> Result<Changes, QueueError> {
        let reader = self.reader.clone();
        let repo = self.repo.clone();
        let cards = self.wait(async move {
            // Mutant (`mutant_ownboard_serves_every_repo`): poll the whole identity's board.
            let repo = if bosun_mutant::mutant!("mutant_ownboard_serves_every_repo") {
                None
            } else {
                Some(repo.as_str())
            };
            let mut rows = reader.cards(repo, false).await.map_err(store_error)?;
            // Mutant (`mutant_ownboard_archived_served`): archived cards still appear.
            if bosun_mutant::mutant!("mutant_ownboard_archived_served") {
                rows.extend(reader.cards(repo, true).await.map_err(store_error)?);
            }
            // Mutant (`mutant_ownboard_poll_unordered`): order by id instead of board rank.
            if bosun_mutant::mutant!("mutant_ownboard_poll_unordered") {
                rows.sort_by_key(|row| row.id);
            }
            Ok(rows.into_iter().map(queue_card).collect())
        })?;
        Ok(Changes::since(cursor, cards))
    }

    fn project(&self, item: ItemId, state: Owned, note: Option<&str>) -> Result<(), QueueError> {
        // Mutant (`mutant_ownboard_project_dropped`): column changes are never written.
        if bosun_mutant::mutant!("mutant_ownboard_project_dropped") {
            return Ok(());
        }
        self.write(
            item,
            Write::CardMoved {
                card: item.0,
                column: store_column(state.column()),
                note: note.map(str::to_owned),
                actor: CardActor::Bosun,
                at_ms: now_ms(),
            },
        )
    }

    fn comment(&self, item: ItemId, body: &str, key: &str) -> Result<(), QueueError> {
        self.write_comment(item, key, body, false)
    }

    fn upsert_comment(&self, item: ItemId, key: &str, body: &str) -> Result<(), QueueError> {
        self.write_comment(item, key, body, true)
    }

    fn add_label(&self, item: ItemId, label: &str) -> Result<(), QueueError> {
        self.set_label(item, label, true)
    }

    fn remove_label(&self, item: ItemId, label: &str) -> Result<(), QueueError> {
        self.set_label(item, label, false)
    }

    fn lint_target(&self, item: ItemId) -> Result<Card, QueueError> {
        let reader = self.reader.clone();
        let repo = self.repo.clone();
        self.wait(async move {
            let row = reader.card(item.0).await.map_err(|error| match error {
                bosun_store::Error::OutOfRange(_) => QueueError::NotFound(item),
                error => store_error(error),
            })?;
            row.filter(|row| row.repo == repo && row.archived_ms.is_none())
                .map(queue_card)
                .ok_or(QueueError::NotFound(item))
        })
    }

    fn create_draft(&self, key: &str, title: &str, body: &str) -> Result<Draft, QueueError> {
        let new = NewCard {
            key: format!("heat:{key}"),
            id: None,
            repo: self.repo.clone(),
            title: title.into(),
            body: marked_body(key, body)?,
            column: CardColumn::Backlog,
            labels: Vec::new(),
            origin: CardOrigin::Heat,
            origin_key: Some(key.into()),
            actor: CardActor::Bosun,
            at_ms: now_ms(),
        };
        let reader = self.reader.clone();
        let writer = self.writer.clone();
        let repo = new.repo.clone();
        let origin_key = key.to_owned();
        self.wait(async move {
            writer
                .write(vec![Write::CardCreated(new)])
                .await
                .map_err(store_error)?;
            let row = reader
                .card_by_origin_key(&origin_key)
                .await
                .map_err(store_error)?
                .ok_or_else(|| QueueError::Io(io::Error::other("created card is missing")))?;
            let item = ItemId(row.id);
            if row.repo != repo {
                return Err(QueueError::NotFound(item));
            }
            Ok(Draft {
                card_key: format!("C-{}", row.id),
                item: Some(item),
            })
        })
    }
}

fn store_error(error: bosun_store::Error) -> QueueError {
    match error {
        bosun_store::Error::CardNotOnBoard(id) => QueueError::NotFound(ItemId(id)),
        error => QueueError::Io(io::Error::other(error)),
    }
}

fn marked_body(key: &str, body: &str) -> Result<String, QueueError> {
    if !marker::valid_key(key) {
        return Err(QueueError::InvalidKey(key.into()));
    }
    Ok(marker::embed(key, body))
}

pub(crate) fn store_column(column: Column) -> CardColumn {
    match column {
        Column::Backlog => CardColumn::Backlog,
        Column::Ready => CardColumn::Ready,
        Column::InProgress => CardColumn::InProgress,
        Column::Verify => CardColumn::Verify,
        Column::Done => CardColumn::Done,
        Column::NeedsYou => CardColumn::NeedsYou,
    }
}

pub(crate) fn queue_column(column: CardColumn) -> Column {
    match column {
        CardColumn::Backlog => Column::Backlog,
        CardColumn::Ready => Column::Ready,
        CardColumn::InProgress => Column::InProgress,
        CardColumn::Verify => Column::Verify,
        CardColumn::Done => Column::Done,
        CardColumn::NeedsYou => Column::NeedsYou,
    }
}

pub(crate) fn queue_card(row: CardRow) -> Card {
    Card {
        id: ItemId(row.id),
        title: row.title,
        column: queue_column(row.column),
        body: row.body,
        labels: row.labels,
        draft: false,
        closed: row.closed_ms.is_some(),
        comments: row
            .comments
            .into_iter()
            .map(|row| {
                // Mutant (`mutant_ownboard_journal_inlines_anyone`): every unkeyed comment
                // appears to come from the operator.
                let author = if row.author == "user"
                    || (row.key.is_none()
                        && bosun_mutant::mutant!("mutant_ownboard_journal_inlines_anyone"))
                {
                    OPERATOR_AUTHOR.to_owned()
                } else {
                    row.author
                };
                let body = match &row.key {
                    Some(key) => marker::without(key, &row.body).to_owned(),
                    None => row.body,
                };
                Comment {
                    author,
                    key: row.key,
                    body,
                }
            })
            .collect(),
        blocked_by: Vec::new(),
    }
}

#[cfg(test)]
mod tests;
