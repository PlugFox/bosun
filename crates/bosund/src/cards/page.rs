//! Bind a board continuation to the identity, filters, limit and daemon lifetime.

use std::fmt::Write as _;
use std::sync::OnceLock;

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{CardListRow, CardPage, CardPageParams, CardPageRow};
use bosun_queue::Column;
use bosun_store::{BoardPagePosition, BoardPageQuery, Error, IssueRef, MAX_BOARD_PAGE};
use hmac::{Hmac, KeyInit as _, Mac as _};
use sha2::Sha256;

use crate::api::failed;
use crate::executor::{queue_column, store_column};
use crate::state::Served;

static CURSOR_KEY: OnceLock<Result<[u8; 32], getrandom::Error>> = OnceLock::new();

pub(super) async fn read(served: &Served, p: &CardPageParams) -> Result<CardPage, ErrorObject> {
    if !(1..=MAX_BOARD_PAGE).contains(&p.limit) {
        return Err(ErrorObject::new(
            code::INVALID_PARAMS,
            format!("the page limit must be between 1 and {MAX_BOARD_PAGE}"),
        ));
    }
    let column = p
        .column
        .as_deref()
        .map(|name| {
            Column::from_name(name).map(store_column).ok_or_else(|| {
                ErrorObject::new(code::INVALID_PARAMS, format!("unknown column {name:?}"))
            })
        })
        .transpose()?;
    let search = p.search.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let label = p.label.as_deref();
    // Mutant (`mutant_expand_board_label_reuses_wrong_cursor`): sign every label with the same scope.
    let cursor_label = if bosun_mutant::mutant!("mutant_expand_board_label_reuses_wrong_cursor") {
        None
    } else {
        label
    };
    let scope = serde_json::to_vec(&(
        &served.name,
        column.map(bosun_store::CardColumn::as_str),
        &p.repo,
        p.archived,
        search,
        cursor_label,
        p.limit,
    ))
    .map_err(failed)?;
    let key = CURSOR_KEY
        .get_or_init(|| {
            let mut key = [0; 32];
            getrandom::fill(&mut key)?;
            Ok(key)
        })
        .as_ref()
        .map_err(failed)?;
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts a 32-byte key");
    mac.update(&scope);
    let after = p
        .cursor
        .as_deref()
        .map(|cursor| {
            decode_cursor(mac.clone(), cursor).ok_or_else(|| {
                ErrorObject::new(code::INVALID_PARAMS, "invalid cursor for this page query")
            })
        })
        .transpose()?;

    let reader = served.store.reader();
    let page = reader
        .board_page(BoardPageQuery {
            column,
            repo: p.repo.as_deref(),
            archived: p.archived,
            search,
            label,
            limit: p.limit,
            after,
        })
        .await
        .map_err(|error| match error {
            Error::BoardPageChanged => {
                ErrorObject::new(code::BOARD_PAGE_CHANGED, error.to_string())
            }
            _ => failed(error),
        })?;
    let repositories = if p.include_repositories && after.is_none() {
        Some(reader.card_repositories().await.map_err(failed)?)
    } else {
        None
    };
    Ok(CardPage {
        rows: page
            .rows
            .into_iter()
            .map(|row| CardPageRow {
                row: CardListRow {
                    card: row.id,
                    repo: (!row.repo.is_empty()).then_some(row.repo),
                    title: row.title,
                    column: queue_column(row.column).name().to_owned(),
                    labels: row.labels,
                    rank: row.rank,
                    issue: row.issue.as_ref().map(IssueRef::url),
                },
                archived_ms: row.archived_ms,
                completed_ms: row.completed_ms,
            })
            .collect(),
        total: page.total,
        repositories,
        next_cursor: page.next.map(|next| encode_cursor(mac, next)),
    })
}

fn encode_cursor(mut mac: Hmac<Sha256>, next: BoardPagePosition) -> String {
    let mut cursor = format!(
        "{}.{}.{}.{}",
        next.revision, next.group, next.order, next.tie
    );
    mac.update(cursor.as_bytes());
    cursor.push('.');
    for byte in mac.finalize().into_bytes() {
        let _ = write!(cursor, "{byte:02x}");
    }
    cursor
}

fn decode_cursor(mut mac: Hmac<Sha256>, cursor: &str) -> Option<BoardPagePosition> {
    if cursor.len() > 160 {
        return None;
    }
    let (position, hex) = cursor.rsplit_once('.')?;
    if hex.len() != 64 || !hex.is_ascii() {
        return None;
    }
    let mut tag = [0; 32];
    for (index, byte) in tag.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..][..2], 16).ok()?;
    }
    mac.update(position.as_bytes());
    mac.verify_slice(&tag).ok()?;
    let mut fields = position.split('.');
    let [revision, group, order, tie] =
        std::array::from_fn(|_| fields.next().and_then(|field| field.parse().ok()));
    Some(BoardPagePosition {
        revision: revision?,
        group: group?,
        order: order?,
        tie: tie?,
    })
}
