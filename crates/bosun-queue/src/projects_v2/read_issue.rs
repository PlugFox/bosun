//! Read an issue and its comments without a Projects binding.

use serde_json::{Value, json};

use super::{DISCUSSION, GraphQl, SIZES, comment_pages, login, response, text};
use crate::QueueError;

const READ_ISSUE: &str = "query ReadIssue($owner: String!, $name: String!, $number: Int!,
$first: Int!) {
  repository(owner: $owner, name: $name) {
    issueOrPullRequest(number: $number) {
      __typename
      ... on Issue {
        id title body state updatedAt
        author { login }
        editor { login }
        comments(first: $first) {
          pageInfo { hasNextPage endCursor }
          nodes { author { login } editor { login } body createdAt }
        }
      }
    }
  }
}";

/// A GitHub issue's text and provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueText {
    pub node_id: String,
    pub title: String,
    pub body: String,
    pub closed: bool,
    pub author: Option<String>,
    pub editor: Option<String>,
    pub updated_at: String,
    /// All comments, in GitHub's order (oldest first).
    pub comments: Vec<IssueComment>,
}

/// A GitHub issue comment with its original text, logins and creation time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueComment {
    pub author: Option<String>,
    pub editor: Option<String>,
    pub body: String,
    pub created_at: String,
}

/// Reads an issue and all its comments under the caller's GitHub identity.
///
/// # Errors
///
/// The reference has no issue, the credentials lack scope, the request is rate limited, or
/// GitHub cannot be read.
pub fn read_issue(
    transport: &dyn GraphQl,
    owner: &str,
    name: &str,
    number: u64,
) -> Result<IssueText, QueueError> {
    let request = |query, vars: &Value| response(transport.execute(query, vars), &["NOT_FOUND"]);
    let vars = json!({ "owner": owner, "name": name, "number": number, "first": SIZES.comments });
    let mut data = request(READ_ISSUE, &vars)?;
    let mut issue = data
        .pointer_mut("/repository/issueOrPullRequest")
        .map_or(Value::Null, Value::take);
    let missing =
        |reason: &str| QueueError::IssueNotFound(format!("{owner}/{name}#{number} {reason}"));
    match issue["__typename"].as_str() {
        Some("Issue") => {}
        Some("PullRequest") => return Err(missing("is a pull request")),
        _ => {
            if data["repository"].is_object() {
                let discussion = request(
                    DISCUSSION,
                    &json!({ "owner": owner, "name": name, "number": number }),
                )?;
                if discussion["repository"]["discussion"]["id"].is_string() {
                    return Err(missing("is a discussion"));
                }
            }
            return Err(missing("does not exist"));
        }
    }
    let node_id = text(&issue, "/id")?.to_owned();
    let closed = match text(&issue, "/state")? {
        "OPEN" => false,
        "CLOSED" => true,
        state => return Err(QueueError::Remote(format!("unknown issue state {state:?}"))),
    };
    let comments = comment_pages(
        &node_id,
        issue["comments"].take(),
        SIZES.comments,
        |query, vars| response(transport.execute(query, vars), &[]),
        |node| {
            Ok(IssueComment {
                author: login(&node["author"]),
                editor: login(&node["editor"]),
                body: text(node, "/body")?.to_owned(),
                created_at: text(node, "/createdAt")?.to_owned(),
            })
        },
    )?;
    Ok(IssueText {
        node_id,
        title: text(&issue, "/title")?.to_owned(),
        body: text(&issue, "/body")?.to_owned(),
        closed,
        author: login(&issue["author"]),
        editor: login(&issue["editor"]),
        updated_at: text(&issue, "/updatedAt")?.to_owned(),
        comments,
    })
}
