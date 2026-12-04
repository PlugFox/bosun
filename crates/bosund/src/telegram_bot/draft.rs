//! An opt-in, two-message pilot for creating an unassigned Backlog card.

use std::collections::BTreeMap;
use std::time::Duration;

use bosun_store::{
    BoardPageQuery, CardActor, CardColumn, CardOrigin, NewCard, Reader, Write, Writer,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::time::{Instant, timeout_at};

use super::menu::Owner;
use super::random_hex;
use crate::repo_set::RepoSet;

mod planner;
pub(super) use planner::Unavailable;
use planner::{BoardContext, CardContext};
#[cfg(test)]
pub(super) use planner::{Input, Plan};
pub(super) use planner::{Planner, fake};

const SUGGESTION_CAP: usize = 1_000;
const REPO_CAP: usize = 80;
const CARD_LIMIT: u16 = 24;
const CARD_TITLE_CAP: usize = 80;
const JSON_CAP: usize = 8 * 1024;
const TITLE_CAP: usize = 120;
const BODY_CAP: usize = 1_200;
const PLAN_TIMEOUT: Duration = Duration::from_secs(3);
const CONFIRM_TTL: Duration = Duration::from_mins(5);
const PREVIEW_WINDOW: Duration = Duration::from_mins(1);
const PREVIEW_LIMIT: usize = 5;

pub(super) const UNAVAILABLE: &str = "Draft planner unavailable.";
const REJECTED: &str = "No current draft matches that confirmation.";
const USAGE: &str = "Usage: /draft <idea of up to 1000 characters>.";
const REPO_USAGE: &str = "Usage: /draft --repo <configured repository> <idea>.";
const UNKNOWN_REPO: &str = "Unknown repository. Use its exact configured name.";
const THROTTLED: &str = "Draft limit reached. Try again in a minute.";
pub(super) const HELP: &str = "\n/draft <idea> (up to 1000 characters) previews a Backlog card.\n\
    /draft_confirm <code> saves the current preview within 5 minutes.\n\
    /draft_cancel discards it. A new /draft replaces it. Limit: 5 previews per minute.";

pub(super) enum Request<'a> {
    Suggest(&'a str),
    Confirm(&'a str),
    Cancel,
}

impl<'a> Request<'a> {
    pub(super) fn parse(text: &'a str) -> Option<Self> {
        let text = text.trim();
        let (verb, arg) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        match verb {
            "/draft" => Some(Self::Suggest(arg.trim())),
            "/draft_confirm" => Some(Self::Confirm(arg.trim())),
            "/draft_cancel" if arg.trim().is_empty() => Some(Self::Cancel),
            _ => None,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    title: String,
    body: String,
}

impl Proposal {
    fn from_text(text: &str) -> Option<Self> {
        let body = text
            .replace("\r\n", "\n")
            .split(['\n', '\r', '\u{2028}', '\u{2029}'])
            .map(|line| {
                let visible: String = line
                    .chars()
                    .filter(|&c| c == '\t' || visible_char(c))
                    .collect();
                visible.split_whitespace().collect::<Vec<_>>().join(" ")
            })
            .collect::<Vec<_>>()
            .join("\n");
        let body = body.trim();
        let title: String = body.lines().next()?.chars().take(TITLE_CAP).collect();
        Some(Self {
            title: title.trim_end().to_owned(),
            body: body.to_owned(),
        })
    }

    fn parse(json: &str) -> Option<Self> {
        if json.len() > JSON_CAP || !json.trim_start().starts_with('{') {
            return None;
        }
        let proposal: Self = serde_json::from_str(json).ok()?;
        (valid_text(&proposal.title, TITLE_CAP, false)
            && valid_text(&proposal.body, BODY_CAP, true))
        .then_some(proposal)
    }

    fn digest(&self) -> [u8; 32] {
        Sha256::new()
            .chain_update(self.title.len().to_le_bytes())
            .chain_update(self.title.as_bytes())
            .chain_update(self.body.as_bytes())
            .finalize()
            .into()
    }
}

fn visible_char(c: char) -> bool {
    !c.is_control()
        && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn valid_text(text: &str, cap: usize, multiline: bool) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= cap
        && text
            .chars()
            .all(|c| (multiline && c == '\n') || visible_char(c))
}

struct Pending {
    owner: Owner,
    code: String,
    expires: Instant,
    proposal: Proposal,
    preview_digest: [u8; 32],
}

pub(super) struct Drafts {
    planner: Option<Box<dyn Planner>>,
    reader: Reader,
    writer: Writer,
    repos: RepoSet,
    include_titles: bool,
    pending: BTreeMap<i64, Pending>,
    recent: BTreeMap<i64, Vec<Instant>>,
}

impl Drafts {
    pub(super) fn new(
        planner: Option<Box<dyn Planner>>,
        reader: Reader,
        writer: Writer,
        repos: RepoSet,
        include_titles: bool,
    ) -> Self {
        Self {
            planner,
            reader,
            writer,
            repos,
            include_titles,
            pending: BTreeMap::new(),
            recent: BTreeMap::new(),
        }
    }

    pub(super) async fn answer(&mut self, request: Request<'_>, owner: Owner) -> String {
        let now = Instant::now();
        self.pending.retain(|_, pending| now < pending.expires);
        match request {
            Request::Suggest(text) => self.suggest(text, owner, now).await,
            Request::Confirm(code) => self.confirm(owner, code, now).await,
            Request::Cancel => {
                if self
                    .pending
                    .get(&owner.sender_id)
                    .is_some_and(|p| p.owner == owner)
                {
                    self.pending.remove(&owner.sender_id);
                    "Draft canceled.".to_owned()
                } else {
                    "No current draft to cancel.".to_owned()
                }
            }
        }
    }

    async fn suggest(&mut self, text: &str, owner: Owner, now: Instant) -> String {
        // A new request supersedes this sender's previous preview, including on failure.
        self.pending.remove(&owner.sender_id);
        let (flag, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        let (repo, suggestion) = if self.planner.is_some() && flag == "--repo" {
            let Some((repo, suggestion)) = rest.trim_start().split_once(char::is_whitespace) else {
                return REPO_USAGE.to_owned();
            };
            if repo.len() > REPO_CAP
                || self
                    .repos
                    .snapshot()
                    .list
                    .binary_search_by(|(name, _)| name.as_str().cmp(repo))
                    .is_err()
            {
                return UNKNOWN_REPO.to_owned();
            }
            (Some(repo), suggestion.trim())
        } else {
            (None, text)
        };
        if suggestion.is_empty() || suggestion.chars().count() > SUGGESTION_CAP {
            return USAGE.to_owned();
        }
        let recent = self.recent.entry(owner.sender_id).or_default();
        recent.retain(|&at| now.duration_since(at) < PREVIEW_WINDOW);
        if recent.len() >= PREVIEW_LIMIT {
            return THROTTLED.to_owned();
        }
        recent.push(now);

        let uses_adapter = self.planner.is_some();
        let proposal = if let Some(planner) = self.planner.as_mut() {
            let deadline = Instant::now() + PLAN_TIMEOUT;
            let planned = timeout_at(deadline, async {
                let board = match repo {
                    Some(repo) => {
                        Some(board_context(&self.reader, repo, self.include_titles).await?)
                    }
                    None => None,
                };
                if Instant::now() >= deadline {
                    return None;
                }
                let raw = planner
                    .suggest(planner::Input {
                        suggestion: suggestion.to_owned(),
                        board,
                    })
                    .await
                    .ok()?;
                let proposal = Proposal::parse(&raw)?;
                (Instant::now() < deadline).then_some(proposal)
            })
            .await;
            let Ok(Some(proposal)) = planned else {
                return UNAVAILABLE.to_owned();
            };
            proposal
        } else {
            let Some(proposal) = Proposal::from_text(text) else {
                return USAGE.to_owned();
            };
            proposal
        };
        let Ok(code) = random_hex() else {
            return UNAVAILABLE.to_owned();
        };

        // Mutant (`mutant_night_tg_draft_skips_approval`): a preview persists an unconfirmed card.
        // Mutant (`mutant_more_draft_adapter_skips_confirmation`): the adapter preview writes a card.
        if bosun_mutant::mutant!("mutant_night_tg_draft_skips_approval")
            || (uses_adapter
                && bosun_mutant::mutant!("mutant_more_draft_adapter_skips_confirmation"))
        {
            let _ = create_backlog_draft(&self.writer, proposal.clone()).await;
        }
        let preview = format!(
            "Draft preview for Backlog. To create it within 5 minutes, send:\n/draft_confirm {code}\n\n> {}\n> {}",
            proposal.title,
            proposal.body.replace('\n', "\n> "),
        );
        self.pending.insert(
            owner.sender_id,
            Pending {
                owner,
                code,
                expires: Instant::now() + CONFIRM_TTL,
                preview_digest: proposal.digest(),
                proposal,
            },
        );
        preview
    }

    async fn confirm(&mut self, owner: Owner, code: &str, now: Instant) -> String {
        let pending = self.pending.get(&owner.sender_id);
        // Mutant (`mutant_follow_draft_confirms_without_preview`): treat a bare code as a draft.
        if bosun_mutant::mutant!("mutant_follow_draft_confirms_without_preview")
            && pending.is_none()
            && code.len() == 32
            && code.bytes().all(|b| b.is_ascii_hexdigit())
            && let Some(proposal) = Proposal::from_text(code)
        {
            let _ = create_backlog_draft(&self.writer, proposal).await;
        }
        let Some(pending) =
            pending.filter(|p| p.owner == owner && p.code == code && now < p.expires)
        else {
            return REJECTED.to_owned();
        };
        // Mutant (`mutant_follow_draft_accepts_changed_content`): skip verifying the previewed text.
        if !bosun_mutant::mutant!("mutant_follow_draft_accepts_changed_content")
            && pending.proposal.digest() != pending.preview_digest
        {
            self.pending.remove(&owner.sender_id);
            return REJECTED.to_owned();
        }
        let proposal = pending.proposal.clone();
        // Mutant (`mutant_night_tg_draft_accepts_replay`): the matching code stays usable.
        if !bosun_mutant::mutant!("mutant_night_tg_draft_accepts_replay") {
            self.pending.remove(&owner.sender_id);
        }
        if create_backlog_draft(&self.writer, proposal).await.is_ok() {
            "Backlog draft created.".to_owned()
        } else {
            "Draft creation failed. Check the board before requesting another draft.".to_owned()
        }
    }
}

async fn board_context(reader: &Reader, repo: &str, include_titles: bool) -> Option<BoardContext> {
    let page = reader
        .board_page(BoardPageQuery {
            column: None,
            repo: Some(repo),
            archived: false,
            search: None,
            label: None,
            limit: CARD_LIMIT,
            after: None,
        })
        .await
        .ok()?;
    let mut cards = Vec::with_capacity(page.rows.len());
    for row in page.rows {
        let mut title = include_titles.then(|| row.title.chars().take(CARD_TITLE_CAP).collect());
        // Mutant (`mutant_more_draft_adapter_passes_existing_body`): pass existing card text.
        if bosun_mutant::mutant!("mutant_more_draft_adapter_passes_existing_body") {
            title = reader.card(row.id).await.ok()?.map(|card| card.body);
        }
        cards.push(CardContext {
            id: row.id,
            state: row.column.as_str(),
            title,
        });
    }
    Some(BoardContext {
        repository: repo.to_owned(),
        cards,
    })
}

async fn create_backlog_draft(writer: &Writer, proposal: Proposal) -> Result<(), Unavailable> {
    let key = random_hex().map_err(|_| Unavailable)?;
    // Mutant (`mutant_follow_draft_inserts_ready`): save a Ready card on the fixture's repository.
    let (column, repo) = if bosun_mutant::mutant!("mutant_follow_draft_inserts_ready") {
        (CardColumn::Ready, "alpha".to_owned())
    } else {
        (CardColumn::Backlog, String::new())
    };
    writer
        .write(vec![Write::CardCreated(NewCard {
            origin_key: Some(format!("telegram-draft:{key}")),
            key,
            id: None,
            repo,
            title: proposal.title,
            body: proposal.body,
            column,
            labels: Vec::new(),
            origin: CardOrigin::User,
            actor: CardActor::User,
            at_ms: crate::overview::now_ms(),
        })])
        .await
        .map_err(|_| Unavailable)
}

#[cfg(test)]
mod tests;
