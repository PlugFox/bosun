//! Board MCP tools for an operator's interactive host (#347, #348). The command line fixes
//! the identity across daemon connections and can opt in to Backlog creation.

use std::time::Duration;

use bosun_api::rpc::code;
use bosun_api::{
    CardLinkRole, CardListParams, CardListRow, CardNewParams, CardShowParams, Method, method,
};
use bosun_client::Error;
use serde_json::{Map, Value, json};

use crate::server::{ToolError, Tools, structured_result};
use crate::{Connect, Connection, transport_error};

const SEARCH: &str = "board_search_cards";
const LIST: &str = "board_list_cards";
const SHOW: &str = "board_show_card";
const CREATE: &str = "board_create_backlog_card";
const CREATE_TIMEOUT: Duration = Duration::from_secs(30);
/// One deadline for a read, covering the reconnect after a lost connection.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const SEARCH_LIMIT: u64 = 20;
const SEARCH_MAX: u64 = 50;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Args {
    pub(crate) identity: String,
    pub(crate) endpoint: Option<String>,
    pub(crate) allow_backlog_create: bool,
}

impl Args {
    pub(crate) fn parse(args: &[String]) -> Result<Self, String> {
        let mut identity = None;
        let mut endpoint = None;
        let mut allow_backlog_create = false;
        let mut args = args.iter();
        while let Some(flag) = args.next() {
            let slot = match flag.as_str() {
                "--identity" => &mut identity,
                "--endpoint" => &mut endpoint,
                "--allow-backlog-create" if !allow_backlog_create => {
                    allow_backlog_create = true;
                    continue;
                }
                "--allow-backlog-create" => return Err(format!("{flag} may be given only once")),
                other => return Err(format!("unknown board argument {other:?}")),
            };
            let value = args
                .next()
                .filter(|value| !value.is_empty() && !value.starts_with("--"))
                .ok_or_else(|| format!("{flag} needs a value"))?;
            if slot.replace(value.clone()).is_some() {
                return Err(format!("{flag} may be given only once"));
            }
        }
        Ok(Self {
            identity: identity.ok_or("--identity is required")?,
            endpoint,
            allow_backlog_create,
        })
    }
}

pub(crate) struct Board<C, F> {
    identity: String,
    connection: Connection<C>,
    read_operator: Option<F>,
    read_timeout: Duration,
}

impl<C: Connect, F: Fn() -> Result<String, String>> Board<C, F> {
    pub(crate) const fn new(connect: C, identity: String, read_operator: Option<F>) -> Self {
        Self {
            identity,
            connection: Connection::new(connect),
            read_operator,
            read_timeout: READ_TIMEOUT,
        }
    }

    #[cfg(test)]
    const fn with_read_timeout(mut self, read_timeout: Duration) -> Self {
        self.read_timeout = read_timeout;
        self
    }

    async fn read<M: Method>(&mut self, params: &M::Params) -> Result<M::Result, ToolError> {
        let result = tokio::time::timeout(self.read_timeout, async {
            match self.connection.call::<M>(params).await {
                // It is safe to repeat a read on a fresh connection after losing its answer.
                Err(e) if transport_error(&e) => self.connection.call::<M>(params).await,
                result => result,
            }
        })
        .await
        .unwrap_or_else(|_| {
            // A late reply could still arrive on this stream and answer the next request.
            // Mutant (`mutant_night_mcp_read_keeps_timed_out_client`): keep the stale stream.
            if !bosun_mutant::mutant!("mutant_night_mcp_read_keeps_timed_out_client") {
                self.connection.client = None;
            }
            Err(Error::Timeout)
        });
        result.map_err(read_error)
    }

    async fn list_rows(
        &mut self,
        identity: String,
        args: &Map<String, Value>,
    ) -> Result<(String, Vec<CardListRow>), ToolError> {
        let filter = |key| match args.get(key) {
            None => Ok(None),
            Some(Value::String(value)) => Ok(Some(value.clone())),
            Some(_) => Err(ToolError::InvalidArguments(format!(
                "`{key}` must be a string"
            ))),
        };
        let params = CardListParams {
            identity,
            repo: filter("repo")?,
            column: filter("column")?,
            archived: false,
            issue: None,
        };
        let cards = self.read::<method::CardList>(&params).await?;
        Ok((params.identity, cards.rows().to_vec()))
    }

    async fn search(
        &mut self,
        identity: String,
        args: &Map<String, Value>,
    ) -> Result<Value, ToolError> {
        use ToolError::InvalidArguments;

        let query = match args.get("query") {
            None => None,
            Some(Value::String(query)) => Some(query.trim().to_owned()),
            Some(_) => return Err(InvalidArguments("`query` must be a string".to_owned())),
        };
        let limit = match args.get("limit") {
            None => SEARCH_LIMIT,
            Some(value) => value
                .as_u64()
                .filter(|limit| (1..=SEARCH_MAX).contains(limit))
                .ok_or_else(|| {
                    InvalidArguments(format!("`limit` must be an integer from 1 to {SEARCH_MAX}"))
                })?,
        };
        // Mutant (`mutant_night_mcp_search_uncapped`): return every match.
        let limit = if bosun_mutant::mutant!("mutant_night_mcp_search_uncapped") {
            usize::MAX
        } else {
            usize::try_from(limit).unwrap_or(usize::MAX)
        };
        let (identity, rows) = self.list_rows(identity, args).await?;
        let id = query
            .as_ref()
            .and_then(|query| card_id(Some(&json!(query))));
        let needle = query.map(|query| query.to_lowercase());
        let mut matches = rows.into_iter().filter(|row| {
            needle.as_ref().is_none_or(|needle| {
                Some(row.card) == id || row.title.to_lowercase().contains(needle.as_str())
            })
        });
        let cards: Vec<Value> = matches
            .by_ref()
            .take(limit)
            .map(|row| {
                json!({
                    "card": row.card,
                    "repo": row.repo,
                    "title": row.title,
                    "column": row.column,
                    "rank": row.rank,
                })
            })
            .collect();
        let has_more = matches.next().is_some();
        Ok(json!({"identity": identity, "cards": cards, "has_more": has_more}))
    }

    async fn create(&mut self, args: &Map<String, Value>) -> Result<Value, ToolError> {
        use ToolError::{Failed, InvalidArguments};

        let read_operator = self
            .read_operator
            .as_ref()
            .ok_or_else(|| InvalidArguments(format!("no tool named {CREATE:?}")))?;
        if args
            .keys()
            .any(|key| !["title", "body", "repo", "labels"].contains(&key.as_str()))
        {
            return Err(InvalidArguments(
                "card creation accepts only title, body, repo and labels".to_owned(),
            ));
        }
        let required = |key| {
            args.get(key)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| InvalidArguments(format!("`{key}` must be a string")))
        };
        let title = required("title")?;
        let body = required("body")?;
        let repo = args.get("repo").map(|_| required("repo")).transpose()?;
        let labels = match args.get("labels") {
            Some(value) => serde_json::from_value(value.clone())
                .map_err(|_| InvalidArguments("`labels` must be an array of strings".to_owned()))?,
            None => Vec::new(),
        };
        let operator = read_operator().map_err(|_| {
            Failed(
                "Cannot read the daemon's operator token. Check the daemon and BOSUN_OPERATOR_FILE."
                    .to_owned(),
            )
        })?;
        let params = CardNewParams {
            identity: self.identity.clone(),
            operator,
            repo,
            title,
            body,
            labels,
            // Mutant (`mutant_board_mcp_create_ready`): send the card straight to Ready.
            column: if bosun_mutant::mutant!("mutant_board_mcp_create_ready") {
                "Ready"
            } else {
                "Backlog"
            }
            .to_owned(),
            issue: None,
            role: CardLinkRole::Refs,
        };
        let result = tokio::time::timeout(CREATE_TIMEOUT, async {
            let result = self.connection.call::<method::CardNew>(&params).await;
            // Mutant (`mutant_board_mcp_retries_write`): replay the write after a transport error.
            if bosun_mutant::mutant!("mutant_board_mcp_retries_write")
                && matches!(&result, Err(e) if transport_error(e))
            {
                return self.connection.call::<method::CardNew>(&params).await;
            }
            result
        })
        .await
        .unwrap_or_else(|_| {
            // A reply could still arrive on this stream after the deadline.
            self.connection.client = None;
            Err(Error::Timeout)
        });
        let placement = result.map_err(create_error)?;
        Ok(structured_result(&json!({
            "identity": self.identity,
            "card": placement.card
        })))
    }
}

fn create_error(error: Error) -> ToolError {
    // Free-form replies may include credential material. Report only fixed messages.
    let message = match error {
        Error::NotRunning { .. } => "Cannot reach the daemon. Check the configured endpoint.",
        Error::UnsupportedVersion { .. } => "The daemon's API version is incompatible.",
        Error::Rpc(error) if error.code == code::UNAUTHORIZED => {
            "The daemon rejected the operator token. Check BOSUN_OPERATOR_FILE."
        }
        Error::Rpc(error) if error.code == code::UNKNOWN_IDENTITY => {
            "The daemon does not serve the configured identity. Check --identity."
        }
        Error::Rpc(error) if error.code == code::INVALID_PARAMS => {
            "The daemon rejected the card fields. Check that repo belongs to the configured identity."
        }
        _ => {
            "The daemon did not confirm whether the card was created. \
             Use board_list_cards to reconcile before trying again."
        }
    };
    ToolError::Failed(message.to_owned())
}

fn read_error(error: Error) -> ToolError {
    // Transport and daemon diagnostics may carry endpoints or credential material.
    let message = match error {
        Error::NotRunning { .. } => "Cannot reach the daemon. Check the configured endpoint.",
        Error::UnsupportedVersion { .. } => "The daemon's API version is incompatible.",
        Error::Timeout => {
            "The daemon did not answer the read in time. The next read opens a new connection."
        }
        Error::Rpc(error) if error.code == code::NOT_FOUND => {
            "There is no card with that id in this identity."
        }
        Error::Rpc(error) if error.code == code::UNKNOWN_IDENTITY => {
            "The daemon does not serve the configured identity. Check --identity."
        }
        Error::Rpc(error) if error.code == code::INVALID_PARAMS => {
            "The daemon rejected the read. Check that repo and column exist for this identity."
        }
        _ => "The board read failed. Check that the daemon is running and try again.",
    };
    ToolError::Failed(message.to_owned())
}

fn card_id(value: Option<&Value>) -> Option<u64> {
    let value = value?;
    if let Some(text) = value.as_str() {
        let number = text
            .strip_prefix("C-")
            .or_else(|| text.strip_prefix("c-"))
            .unwrap_or(text);
        return number
            .bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| number.parse().ok())
            .flatten();
    }
    value.as_u64()
}

impl<C: Connect, F: Fn() -> Result<String, String>> Tools for Board<C, F> {
    const INSTRUCTIONS: &str = "Read cards from the local board of the configured identity. \
        Start with board_search_cards: it returns at most 50 compact rows in board order and \
        says whether more matched. Then show a card for its details and dependencies. \
        board_list_cards returns every visible card and can be large.";

    fn list(&self) -> Vec<Value> {
        let mut tools = vec![
            json!({
                "name": SEARCH,
                "description": "Search this identity's board by card id or title text. Returns compact rows \
                    (card, repo, title, column, rank) in board order and has_more when more cards matched. \
                    Use this first; it never returns bodies or history.",
                "annotations": {"readOnlyHint": true},
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": {"type": "string", "description": "A card id such as 12 or C-12, or text in the title (any case). Omit to match every card."},
                        "repo": {"type": "string", "description": "Repository name. Omit for all repositories and the inbox."},
                        "column": {"type": "string", "description": "Board column name. Omit for every column."},
                        "limit": {"type": "integer", "minimum": 1, "maximum": SEARCH_MAX, "default": SEARCH_LIMIT, "description": "Most rows to return."}
                    },
                    "additionalProperties": false
                }
            }),
            json!({
                "name": LIST,
                "description": "List every visible card on this identity's board in board order. \
                    Prefer board_search_cards, which is bounded.",
                "annotations": {"readOnlyHint": true},
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "repo": {"type": "string", "description": "Repository name. Omit for all repositories and the inbox."},
                        "column": {"type": "string", "description": "Board column name. Omit for every column."}
                    },
                    "additionalProperties": false
                }
            }),
            json!({
                "name": SHOW,
                "description": "Show a card's details, including its body, status and dependencies.",
                "annotations": {"readOnlyHint": true},
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "card": {
                            "description": "Card id, for example 12 or C-12.",
                            "anyOf": [
                                {"type": "integer", "minimum": 0},
                                {"type": "string", "pattern": "^(?:[Cc]-)?[0-9]+$"}
                            ]
                        }
                    },
                    "required": ["card"],
                    "additionalProperties": false
                }
            }),
        ];
        // Mutant (`mutant_board_mcp_lists_session_tool`): advertise a session tool in board mode.
        if bosun_mutant::mutant!("mutant_board_mcp_lists_session_tool") {
            tools.extend(crate::server::tools(false).into_iter().take(1));
        }
        // Mutant (`mutant_board_mcp_create_default`): advertise creation without the opt-in.
        if self.read_operator.is_some() || bosun_mutant::mutant!("mutant_board_mcp_create_default")
        {
            tools.push(json!({
                "name": CREATE,
                "description": "Create a Backlog card on the configured identity's board and return its id.",
                "annotations": {"readOnlyHint": false, "idempotentHint": false},
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "title": {"type": "string"},
                        "body": {"type": "string"},
                        "repo": {"type": "string", "description": "Configured repository. Omit for the inbox."},
                        "labels": {"type": "array", "items": {"type": "string"}}
                    },
                    "required": ["title", "body"],
                    "additionalProperties": false
                }
            }));
        }
        tools
    }

    async fn call(&mut self, name: &str, args: &Map<String, Value>) -> Result<Value, ToolError> {
        use ToolError::InvalidArguments;

        let known: &[&str] = match name {
            SEARCH => &["query", "repo", "column", "limit"],
            LIST => &["repo", "column"],
            SHOW => &["card"],
            CREATE => return self.create(args).await,
            other => return Err(InvalidArguments(format!("no tool named {other:?}"))),
        };
        // Mutant (`mutant_board_mcp_identity_override`): take the identity from tool arguments.
        let identity_override = if bosun_mutant::mutant!("mutant_board_mcp_identity_override") {
            args.get("identity").and_then(Value::as_str)
        } else {
            None
        };
        if let Some(extra) = args.keys().find(|key| {
            !(known.contains(&key.as_str())
                || (key.as_str() == "identity" && identity_override.is_some()))
        }) {
            return Err(InvalidArguments(format!(
                "`{name}` takes no argument `{extra}`"
            )));
        }
        let identity = identity_override.unwrap_or(&self.identity).to_owned();

        let data = if name == SEARCH {
            self.search(identity, args).await?
        } else if name == LIST {
            let (identity, cards) = self.list_rows(identity, args).await?;
            json!({"identity": identity, "cards": cards})
        } else {
            let card = card_id(args.get("card")).ok_or_else(|| {
                InvalidArguments("`card` must be a card id such as 12 or C-12".to_owned())
            })?;
            let params = CardShowParams { identity, card };
            let detail = self.read::<method::CardShow>(&params).await?;
            json!({"identity": params.identity, "card": detail})
        };
        Ok(structured_result(&data))
    }
}

#[cfg(test)]
mod tests;
