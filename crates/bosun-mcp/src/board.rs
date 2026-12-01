//! Read-only MCP tools for an operator's interactive host (#347). The command line fixes
//! the identity for the lifetime of the server, including across daemon connections.

use bosun_api::{CardListParams, CardShowParams, Method, method};
use serde_json::{Map, Value, json};

use crate::server::{ToolError, Tools, structured_result};
use crate::{Connect, Connection, transport_error};

const LIST: &str = "board_list_cards";
const SHOW: &str = "board_show_card";

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Args {
    pub(crate) identity: String,
    pub(crate) endpoint: Option<String>,
}

impl Args {
    pub(crate) fn parse(args: &[String]) -> Result<Self, String> {
        let mut identity = None;
        let mut endpoint = None;
        let mut args = args.iter();
        while let Some(flag) = args.next() {
            let slot = match flag.as_str() {
                "--identity" => &mut identity,
                "--endpoint" => &mut endpoint,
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
        })
    }
}

pub(crate) struct Board<C> {
    identity: String,
    connection: Connection<C>,
}

impl<C: Connect> Board<C> {
    pub(crate) const fn new(connect: C, identity: String) -> Self {
        Self {
            identity,
            connection: Connection::new(connect),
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

impl<C: Connect> Tools for Board<C> {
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
        tools
    }

    async fn call(&mut self, name: &str, args: &Map<String, Value>) -> Result<Value, ToolError> {
        use ToolError::InvalidArguments;

        let known: &[&str] = match name {
            LIST => &["repo", "column"],
            SHOW => &["card"],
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
