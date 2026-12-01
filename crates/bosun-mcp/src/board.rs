//! Board MCP tools for an operator's interactive host (#347, #348). The command line fixes
//! the identity across daemon connections and can opt in to Backlog creation.

use std::time::Duration;

use bosun_api::rpc::code;
use bosun_api::{CardLinkRole, CardListParams, CardNewParams, CardShowParams, Method, method};
use bosun_client::Error;
use serde_json::{Map, Value, json};

use crate::server::{ToolError, Tools, structured_result};
use crate::{Connect, Connection, transport_error};

const LIST: &str = "board_list_cards";
const SHOW: &str = "board_show_card";
const CREATE: &str = "board_create_backlog_card";
const CREATE_TIMEOUT: Duration = Duration::from_secs(30);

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
}

impl<C: Connect, F: Fn() -> Result<String, String>> Board<C, F> {
    pub(crate) const fn new(connect: C, identity: String, read_operator: Option<F>) -> Self {
        Self {
            identity,
            connection: Connection::new(connect),
            read_operator,
        }
    }

    async fn read<M: Method>(&mut self, params: &M::Params) -> Result<M::Result, ToolError> {
        let result = match self.connection.call::<M>(params).await {
            // It is safe to repeat a read on a fresh connection after losing its answer.
            Err(e) if transport_error(&e) => self.connection.call::<M>(params).await,
            result => result,
        };
        result.map_err(|e| ToolError::Failed(e.to_string()))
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
        List cards with optional repo and column filters, then show a card for its details \
        and dependencies.";

    fn list(&self) -> Vec<Value> {
        let mut tools = vec![
            json!({
                "name": LIST,
                "description": "List visible cards on this identity's board in board order.",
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

        let data = if name == LIST {
            let filter = |key| match args.get(key) {
                None => Ok(None),
                Some(Value::String(value)) => Ok(Some(value.clone())),
                Some(_) => Err(InvalidArguments(format!("`{key}` must be a string"))),
            };
            let params = CardListParams {
                identity,
                repo: filter("repo")?,
                column: filter("column")?,
                archived: false,
                issue: None,
            };
            let cards = self.read::<method::CardList>(&params).await?;
            json!({"identity": params.identity, "cards": cards.rows()})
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
