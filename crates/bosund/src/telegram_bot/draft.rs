//! An opt-in, two-message pilot for creating an unassigned Backlog card.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use bosun_store::{
    CardActor, CardColumn, CardOrigin, NewCard, Reader, TelegramDraftCard, Write, Writer,
};
use serde::Deserialize;
use tokio::time::{Instant, timeout};

const SUGGESTION_CAP: usize = 1_000;
const JSON_CAP: usize = 8 * 1024;
const TITLE_CAP: usize = 120;
const BODY_CAP: usize = 1_200;
const PLAN_TIMEOUT: Duration = Duration::from_secs(3);
const CONFIRM_TTL: Duration = Duration::from_mins(5);

pub(super) const UNAVAILABLE: &str = "Draft planner unavailable.";
const REJECTED: &str = "No current draft matches that confirmation.";

pub(super) enum Request<'a> {
    Suggest(&'a str),
    Confirm(&'a str),
}

impl<'a> Request<'a> {
    pub(super) fn parse(text: &'a str) -> Option<Self> {
        let text = text.trim();
        let (verb, arg) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        match verb {
            "/draft" => Some(Self::Suggest(arg.trim())),
            "/draft_confirm" => Some(Self::Confirm(arg.trim())),
            _ => None,
        }
    }
}

/// Data only. Neither free-form suggestion text nor board titles carry authority.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "only the synthetic planner is wired")
)]
pub(super) struct Input {
    pub(super) suggestion: String,
    pub(super) cards: Vec<TelegramDraftCard>,
}

pub(super) struct Unavailable;
pub(super) type Plan<'a> = Pin<Box<dyn Future<Output = Result<String, Unavailable>> + Send + 'a>>;

/// Implementations must bound response reads and issue a cancellable, tool-free request.
pub(super) trait Planner: Send + Sync {
    fn suggest(&mut self, input: Input) -> Plan<'_>;
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    title: String,
    body: String,
}

impl Proposal {
    fn parse(json: &str) -> Option<Self> {
        if json.len() > JSON_CAP || !json.trim_start().starts_with('{') {
            return None;
        }
        let proposal: Self = serde_json::from_str(json).ok()?;
        (valid_text(&proposal.title, TITLE_CAP, false)
            && valid_text(&proposal.body, BODY_CAP, true))
        .then_some(proposal)
    }
}

fn valid_text(text: &str, cap: usize, multiline: bool) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= cap
        && text.chars().all(|c| {
            (multiline && c == '\n')
                || (!c.is_control()
                    && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        })
}

struct Pending {
    code: String,
    expires: Instant,
    proposal: Proposal,
}

pub(super) struct Drafts {
    planner: Box<dyn Planner>,
    reader: Reader,
    writer: Writer,
    include_titles: bool,
    pending: BTreeMap<i64, Pending>,
}

impl Drafts {
    pub(super) fn new(
        planner: Box<dyn Planner>,
        reader: Reader,
        writer: Writer,
        include_titles: bool,
    ) -> Self {
        Self {
            planner,
            reader,
            writer,
            include_titles,
            pending: BTreeMap::new(),
        }
    }

    pub(super) async fn answer(&mut self, request: Request<'_>, sender: i64) -> String {
        match request {
            Request::Suggest(text) => self.suggest(text, sender).await,
            Request::Confirm(code) => self.confirm(sender, code, Instant::now()).await,
        }
    }

    async fn suggest(&mut self, text: &str, sender: i64) -> String {
        // A new request supersedes this sender's previous preview, including on failure.
        let now = Instant::now();
        self.pending
            .retain(|&id, pending| id != sender && now < pending.expires);
        if text.is_empty() || text.chars().count() > SUGGESTION_CAP {
            return "Usage: /draft <idea of up to 1000 characters>.".to_owned();
        }
        let planned = timeout(PLAN_TIMEOUT, async {
            let cards = self
                .reader
                .telegram_draft_cards(self.include_titles)
                .await
                .ok()?;
            let raw = self
                .planner
                .suggest(Input {
                    suggestion: text.to_owned(),
                    cards,
                })
                .await
                .ok()?;
            Proposal::parse(&raw)
        })
        .await;
        let (Ok(Some(proposal)), Ok(code)) = (planned, random_hex()) else {
            return UNAVAILABLE.to_owned();
        };

        // Mutant (`mutant_night_tg_draft_skips_approval`): a preview persists an unconfirmed card.
        if bosun_mutant::mutant!("mutant_night_tg_draft_skips_approval") {
            let _ = create_backlog_draft(&self.writer, proposal.clone()).await;
        }
        let preview = format!(
            "Draft preview for Backlog. To create it within 5 minutes, send:\n/draft_confirm {code}\n\n> {}\n> {}",
            proposal.title,
            proposal.body.replace('\n', "\n> "),
        );
        self.pending.insert(
            sender,
            Pending {
                code,
                expires: Instant::now() + CONFIRM_TTL,
                proposal,
            },
        );
        preview
    }

    pub(super) async fn confirm(&mut self, sender: i64, code: &str, now: Instant) -> String {
        if self
            .pending
            .get(&sender)
            .is_some_and(|pending| now >= pending.expires)
        {
            self.pending.remove(&sender);
        }
        let Some(pending) = self.pending.get(&sender).filter(|p| p.code == code) else {
            return REJECTED.to_owned();
        };
        let proposal = pending.proposal.clone();
        // Mutant (`mutant_night_tg_draft_accepts_replay`): the matching code stays usable.
        if !bosun_mutant::mutant!("mutant_night_tg_draft_accepts_replay") {
            self.pending.remove(&sender);
        }
        if create_backlog_draft(&self.writer, proposal).await.is_ok() {
            "Backlog draft created.".to_owned()
        } else {
            "Draft creation failed. Check the board before requesting another draft.".to_owned()
        }
    }
}

async fn create_backlog_draft(writer: &Writer, proposal: Proposal) -> Result<(), Unavailable> {
    writer
        .write(vec![Write::CardCreated(NewCard {
            key: random_hex().map_err(|_| Unavailable)?,
            id: None,
            repo: String::new(),
            title: proposal.title,
            body: proposal.body,
            column: CardColumn::Backlog,
            labels: Vec::new(),
            origin: CardOrigin::User,
            origin_key: None,
            actor: CardActor::User,
            at_ms: crate::overview::now_ms(),
        })])
        .await
        .map_err(|_| Unavailable)
}

fn random_hex() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)?;
    let mut code = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(code, "{byte:02x}");
    }
    Ok(code)
}
