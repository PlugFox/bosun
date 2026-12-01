//! Markdown backups of an identity's board. TOML front matter holds the card metadata,
//! journal and history, followed by the untouched Markdown body.

use std::collections::{BTreeMap, BTreeSet};
use std::num::TryFromIntError;

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{CardBackupFile, CardExport, CardExportParams, CardRestore, CardRestoreParams};
use bosun_queue::Column;
use bosun_store::{CardActor, CardColumn, CardCommentRow, CardEventKind, CardEventRow, CardImage};
use bosun_store::{CardOrigin, CardRow, Write};
use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, Value, value};

use super::in_flight;
use crate::api::failed;
use crate::executor::{now_ms, queue_column, store_column};
use crate::state::{Served, State};

const FORMAT: i64 = 1;

pub(super) async fn export(
    state: &State,
    served: &Served,
    params: &CardExportParams,
) -> Result<CardExport, ErrorObject> {
    let mut cards = served
        .store
        .reader()
        .card_images(params.repo.as_deref(), params.archived)
        .await
        .map_err(failed)?;
    // Mutant (`mutant_card_export_other_identity`): combine the backups of every store.
    if bosun_mutant::mutant!("mutant_card_export_other_identity") {
        for other in state.identities.values().filter(|s| s.name != served.name) {
            cards.extend(
                other
                    .store
                    .reader()
                    .card_images(params.repo.as_deref(), params.archived)
                    .await
                    .map_err(failed)?,
            );
        }
    }
    let files = cards
        .iter()
        .map(render)
        .collect::<Result<_, _>>()
        .map_err(failed)?;
    Ok(CardExport { files })
}

pub(super) async fn restore(
    served: &Served,
    params: CardRestoreParams,
) -> Result<CardRestore, ErrorObject> {
    let existing = served
        .store
        .reader()
        .card_ids_and_origins()
        .await
        .map_err(failed)?;
    let mut cards = prepare(&params.files, &existing)?;
    let repos = served.repos.snapshot();
    let unconfigured_repos = cards
        .iter()
        .map(|image| &image.card.repo)
        .filter(|repo| !repo.is_empty() && !repos.list.iter().any(|(name, _)| name == *repo))
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let report = CardRestore {
        cards: cards.len(),
        dry_run: params.dry_run,
        unconfigured_repos,
    };
    if !params.dry_run && !cards.is_empty() {
        let at_ms = now_ms();
        for image in &mut cards {
            return_to_backlog(&mut image.card, at_ms);
        }
        served
            .store
            .writer()
            .write(cards.into_iter().map(Write::CardRestored).collect())
            .await
            .map_err(failed)?;
    }
    Ok(report)
}

fn prepare(
    files: &[CardBackupFile],
    existing: &BTreeMap<u64, Option<String>>,
) -> Result<Vec<CardImage>, ErrorObject> {
    let mut cards = Vec::new();
    let mut errors = Vec::new();
    let mut ids = BTreeMap::new();
    let mut origins = BTreeMap::new();
    for file in files {
        match parse(file) {
            Ok(image) => {
                *ids.entry(image.card.id).or_insert(0) += 1;
                if let Some(key) = &image.card.origin_key {
                    *origins.entry(key.clone()).or_insert(0) += 1;
                }
                cards.push(image);
            }
            Err(error) => errors.push(format!("{}: {error}", file.name)),
        }
    }
    let existing_origins: BTreeSet<_> = existing.values().flatten().collect();
    for image in &cards {
        let card = &image.card;
        // Mutant (`mutant_card_restore_overwrites`): let the store replace an occupied id.
        let occupied = !bosun_mutant::mutant!("mutant_card_restore_overwrites")
            && existing.contains_key(&card.id);
        let error = if ids[&card.id] > 1 {
            Some("duplicate card id in the backup")
        } else if occupied {
            Some("card id already exists")
        } else if card
            .origin_key
            .as_ref()
            .is_some_and(|key| origins[key] > 1 || existing_origins.contains(key))
        {
            Some("origin key already exists")
        } else {
            None
        };
        if let Some(error) = error {
            errors.push(format!("{}: {error}", filename(card.id)));
        }
    }
    if !errors.is_empty() {
        return Err(ErrorObject::new(code::INVALID_PARAMS, errors.join("\n")));
    }
    cards.sort_by_key(|image| (image.card.rank, image.card.id));
    for (rank, image) in (1..).zip(&mut cards) {
        image.card.rank = rank;
    }
    Ok(cards)
}

fn return_to_backlog(card: &mut CardRow, at_ms: i64) {
    // Mutant (`mutant_card_restore_keeps_in_flight`): keep a column that requires an item.
    if in_flight(card.column) && !bosun_mutant::mutant!("mutant_card_restore_keeps_in_flight") {
        let body = format!(
            "Restored to Backlog from {}.",
            queue_column(card.column).name()
        );
        let at_ms = card
            .comments
            .last()
            .map_or(at_ms, |entry| at_ms.max(entry.created_ms));
        card.comments.push(CardCommentRow {
            id: 0,
            card_id: card.id,
            author: "import".into(),
            key: None,
            body,
            created_ms: at_ms,
            updated_ms: at_ms,
            removed_ms: None,
            recreated: 0,
        });
        card.column = CardColumn::Backlog;
    }
}

fn filename(id: u64) -> String {
    format!("C-{id}.md")
}

fn basic_string(text: &str) -> Value {
    // JSON's string escapes also work in TOML. Escape DEL too, and use a one-line basic
    // string so no text can produce a front matter delimiter on its own line.
    serde_json::Value::from(text)
        .to_string()
        .replace('\u{7f}', "\\u007f")
        .parse()
        .expect("an escaped JSON string is a TOML basic string")
}

fn render(image: &CardImage) -> Result<CardBackupFile, TryFromIntError> {
    let card = &image.card;
    let mut front = DocumentMut::new();
    front["format"] = value(FORMAT);
    front["id"] = value(i64::try_from(card.id)?);
    front["repo"] = value(basic_string(&card.repo));
    front["title"] = value(basic_string(&card.title));
    front["column"] = value(queue_column(card.column).name());
    front["rank"] = value(card.rank);
    front["labels"] = value(
        card.labels
            .iter()
            .map(|label| basic_string(label))
            .collect::<Array>(),
    );
    front["origin"] = value(card.origin.as_str());
    if let Some(key) = &card.origin_key {
        front["origin_key"] = value(basic_string(key));
    }
    front["revision"] = value(i64::try_from(card.revision)?);
    if let Some(ms) = card.closed_ms {
        front["closed_ms"] = value(ms);
    }
    if let Some(ms) = card.archived_ms {
        front["archived_ms"] = value(ms);
    }
    front["created_ms"] = value(card.created_ms);
    front["updated_ms"] = value(card.updated_ms);
    if let Some(note) = &card.note {
        front["note"] = value(basic_string(note));
    }

    // Mutant (`mutant_card_export_drops_journal`): leave the journal out of the file.
    if !card.comments.is_empty() && !bosun_mutant::mutant!("mutant_card_export_drops_journal") {
        front["comment"] = Item::ArrayOfTables(
            card.comments
                .iter()
                .map(render_comment)
                .collect::<Result<_, _>>()?,
        );
    }
    if !image.events.is_empty() {
        front["event"] = Item::ArrayOfTables(image.events.iter().map(render_event).collect());
    }
    Ok(CardBackupFile {
        name: filename(card.id),
        text: format!("+++\n{front}+++\n{}", card.body),
    })
}

fn render_comment(entry: &CardCommentRow) -> Result<Table, TryFromIntError> {
    let mut table = Table::new();
    table["author"] = value(basic_string(&entry.author));
    if let Some(key) = &entry.key {
        table["key"] = value(basic_string(key));
    }
    table["body"] = value(basic_string(&entry.body));
    table["created_ms"] = value(entry.created_ms);
    table["updated_ms"] = value(entry.updated_ms);
    if let Some(ms) = entry.removed_ms {
        table["removed_ms"] = value(ms);
    }
    table["recreated"] = value(i64::try_from(entry.recreated)?);
    Ok(table)
}

fn render_event(entry: &CardEventRow) -> Table {
    let mut table = Table::new();
    table["kind"] = value(entry.kind.as_str());
    table["actor"] = value(entry.actor.as_str());
    table["detail"] = value(basic_string(&entry.detail_json));
    table["at_ms"] = value(entry.at_ms);
    table
}

fn parse(file: &CardBackupFile) -> Result<CardImage, String> {
    let (front, body) = front_matter(&file.text)?;
    let doc: DocumentMut = front.parse::<DocumentMut>().map_err(|e| e.to_string())?;
    let table = doc.as_table();
    let format = required(table, "format", Item::as_integer)?;
    if format != FORMAT {
        return Err(format!("unknown format {format}"));
    }
    let id = count(table, "id")?;
    if id == 0 || filename(id) != file.name {
        return Err(format!("id {id} must be positive and match the file name"));
    }
    let column = named(table, "column", |name| {
        Column::from_name(name).map(store_column)
    })?;
    let repo = required(table, "repo", Item::as_str)?.to_owned();
    if repo.is_empty() && column != CardColumn::Backlog {
        return Err("an inbox card must be in Backlog".into());
    }
    let title = required(table, "title", Item::as_str)?.to_owned();
    if title.is_empty() {
        return Err("title is empty".into());
    }
    let labels = required(table, "labels", Item::as_array)?
        .iter()
        .map(|label| {
            label
                .as_str()
                .map(str::to_owned)
                .ok_or("labels must be strings")
        })
        .collect::<Result<_, _>>()?;
    let comments = tables(table, "comment")?
        .map(|entry| parse_comment(entry, id))
        .collect::<Result<Vec<_>, _>>()?;
    let mut keys = BTreeSet::new();
    for key in comments.iter().filter_map(|entry| entry.key.as_deref()) {
        if !keys.insert(key) {
            return Err(format!("duplicate comment key {key:?}"));
        }
    }
    let events = tables(table, "event")?
        .map(|entry| parse_event(entry, id))
        .collect::<Result<_, _>>()?;
    Ok(CardImage {
        card: CardRow {
            id,
            key: String::new(),
            repo,
            title,
            body: body.to_owned(),
            column,
            rank: required(table, "rank", Item::as_integer)?,
            labels,
            origin: named(table, "origin", CardOrigin::parse)?,
            origin_key: optional(table, "origin_key", Item::as_str)?.map(str::to_owned),
            revision: count(table, "revision")?,
            closed_ms: optional(table, "closed_ms", Item::as_integer)?,
            archived_ms: optional(table, "archived_ms", Item::as_integer)?,
            created_ms: required(table, "created_ms", Item::as_integer)?,
            updated_ms: required(table, "updated_ms", Item::as_integer)?,
            note: optional(table, "note", Item::as_str)?.map(str::to_owned),
            comments,
        },
        events,
    })
}

fn front_matter(text: &str) -> Result<(&str, &str), String> {
    let delimiter = |line: &str| matches!(line, "+++\n" | "+++\r\n");
    let mut lines = text.split_inclusive('\n');
    let opening = lines
        .next()
        .filter(|line| delimiter(line))
        .ok_or("missing opening +++ line")?;
    let rest = &text[opening.len()..];
    let mut offset = 0;
    for line in lines {
        if delimiter(line) {
            return Ok((&rest[..offset], &rest[offset + line.len()..]));
        }
        offset += line.len();
    }
    Err("missing closing +++ line".into())
}

fn parse_comment(table: &Table, card_id: u64) -> Result<CardCommentRow, String> {
    Ok(CardCommentRow {
        id: 0,
        card_id,
        author: required(table, "author", Item::as_str)?.to_owned(),
        key: optional(table, "key", Item::as_str)?.map(str::to_owned),
        body: required(table, "body", Item::as_str)?.to_owned(),
        created_ms: required(table, "created_ms", Item::as_integer)?,
        updated_ms: required(table, "updated_ms", Item::as_integer)?,
        removed_ms: optional(table, "removed_ms", Item::as_integer)?,
        recreated: count(table, "recreated")?,
    })
}

fn parse_event(table: &Table, card_id: u64) -> Result<CardEventRow, String> {
    let detail_json = required(table, "detail", Item::as_str)?.to_owned();
    serde_json::from_str::<serde::de::IgnoredAny>(&detail_json)
        .map_err(|e| format!("event detail is not JSON: {e}"))?;
    Ok(CardEventRow {
        id: 0,
        card_id,
        kind: named(table, "kind", CardEventKind::parse)?,
        actor: named(table, "actor", CardActor::parse)?,
        detail_json,
        at_ms: required(table, "at_ms", Item::as_integer)?,
    })
}

fn optional<'a, T>(
    table: &'a Table,
    key: &str,
    read: impl FnOnce(&'a Item) -> Option<T>,
) -> Result<Option<T>, String> {
    table
        .get(key)
        .map(|item| read(item).ok_or_else(|| format!("wrong type for {key}")))
        .transpose()
}

fn required<'a, T>(
    table: &'a Table,
    key: &str,
    read: impl FnOnce(&'a Item) -> Option<T>,
) -> Result<T, String> {
    optional(table, key, read)?.ok_or_else(|| format!("missing {key}"))
}

fn count(table: &Table, key: &str) -> Result<u64, String> {
    u64::try_from(required(table, key, Item::as_integer)?)
        .map_err(|_| format!("{key} must be nonnegative"))
}

fn named<T>(table: &Table, key: &str, parse: impl FnOnce(&str) -> Option<T>) -> Result<T, String> {
    let name = required(table, key, Item::as_str)?;
    parse(name).ok_or_else(|| format!("unknown {key} {name:?}"))
}

fn tables<'a>(table: &'a Table, key: &str) -> Result<impl Iterator<Item = &'a Table>, String> {
    Ok(optional(table, key, Item::as_array_of_tables)?
        .into_iter()
        .flat_map(ArrayOfTables::iter))
}
