//! Read-only GitHub issue links. Only a successful read reaches the identity's writer.

use bosun_api::rpc::{ErrorObject, code};
use bosun_api::{
    CardChanged, CardIssueSync, CardLinkDetail, CardLinkParams, CardLinkRole, CardSync,
    CardSyncStatus, IssueLocator,
};
use bosun_config::Identity;
use bosun_queue::QueueError;
use bosun_queue::projects_v2::{IssueComment, IssueText, allowed, read_issue};
use bosun_store::{CachedIssue, CardLinkRow, CardLinkTarget, IssueRef, IssueState, Write};
use serde::Deserialize;
use serde_json::json;

use super::{change, get};
use crate::api::failed;
use crate::board::blocking;
use crate::executor::{board::gh, now_ms};
use crate::state::{Served, State};

const COMMENT_COUNT: usize = 100;
const COMMENT_BYTES: usize = 256 * 1024;

fn parse(value: &str) -> Result<IssueLocator<'_>, ErrorObject> {
    IssueLocator::parse(value).ok_or_else(|| {
        ErrorObject::new(
            code::INVALID_PARAMS,
            "use an HTTPS issue URL or owner/repo#number",
        )
    })
}

fn reference(host: &str, locator: IssueLocator<'_>) -> IssueRef {
    IssueRef {
        host: host.to_owned(),
        owner: locator.owner.to_owned(),
        repo: locator.repo.to_owned(),
        number: locator.number,
    }
}

pub(super) fn list_reference(served: &Served, value: &str) -> Result<IssueRef, ErrorObject> {
    let locator = parse(value)?;
    let identity = served.identity_config();
    Ok(reference(
        locator.host.unwrap_or(&identity.github_host),
        locator,
    ))
}

pub(super) async fn read_for_link(
    served: &Served,
    repo: &str,
    value: &str,
) -> Result<CachedIssue, ErrorObject> {
    let locator = parse(value)?;
    let identity = served.identity_config();
    // Mutant (`mutant_link_other_host`): a URL on another host is accepted.
    if !bosun_mutant::mutant!("mutant_link_other_host")
        && locator
            .host
            .is_some_and(|host| !host.eq_ignore_ascii_case(&identity.github_host))
    {
        return Err(ErrorObject::new(
            code::INVALID_PARAMS,
            format!(
                "the issue must be on the identity's GitHub host {}",
                identity.github_host
            ),
        ));
    }
    let reference = reference(&identity.github_host, locator);
    match fetch(served, identity, repo, reference.clone()).await {
        Ok(issue) => Ok(issue),
        // Mutant (`mutant_link_unread_issue_linked`): save a placeholder for an unread issue.
        Err(_) if bosun_mutant::mutant!("mutant_link_unread_issue_linked") => Ok(CachedIssue {
            reference,
            node_id: String::new(),
            title: String::new(),
            body: String::new(),
            state: IssueState::Open,
            author: None,
            editor: None,
            comments_json: "[]".to_owned(),
            comments_cut: 0,
            updated_at: String::new(),
            fetched_ms: now_ms(),
        }),
        Err(e) if e.is_cancel() => Err(ErrorObject::new(code::NOT_FOUND, e.to_string())),
        Err(e) => Err(failed(e)),
    }
}

async fn fetch(
    served: &Served,
    identity: Identity,
    repo: &str,
    reference: IssueRef,
) -> Result<CachedIssue, QueueError> {
    if !reference.host.eq_ignore_ascii_case(&identity.github_host) {
        return Err(QueueError::Setup(format!(
            "the identity's GitHub host is now {}",
            identity.github_host
        )));
    }
    let repos = served.repos.snapshot();
    let (_, repo) = if repo.is_empty() {
        repos.list.first()
    } else {
        repos.list.iter().find(|(name, _)| name == repo)
    }
    .ok_or_else(|| {
        QueueError::Setup("no repository of the identity for reading the issue".into())
    })?;
    let directory = repo.path.clone();
    let name = served.name.clone();
    #[cfg(test)]
    let fake = served.issue_github.clone();
    blocking(move || {
        #[cfg(test)]
        if let Some(fake) = fake {
            let issue = read_issue(
                fake.as_ref(),
                &reference.owner,
                &reference.repo,
                reference.number,
            )?;
            return Ok(cached(reference, issue));
        }
        let transport = gh(&name, &identity, &directory)?.with_directory(directory);
        let issue = read_issue(
            &transport,
            &reference.owner,
            &reference.repo,
            reference.number,
        )?;
        Ok(cached(reference, issue))
    })
    .await
}

fn cached(reference: IssueRef, issue: IssueText) -> CachedIssue {
    let (comments_json, comments_cut) = capped_comments(&issue.comments);
    CachedIssue {
        reference,
        node_id: issue.node_id,
        title: issue.title,
        body: issue.body,
        state: if issue.closed {
            IssueState::Closed
        } else {
            IssueState::Open
        },
        author: issue.author,
        editor: issue.editor,
        comments_json,
        comments_cut,
        updated_at: issue.updated_at,
        fetched_ms: now_ms(),
    }
}

fn capped_comments(comments: &[IssueComment]) -> (String, i64) {
    let mut kept = Vec::new();
    let mut size = 2; // Array brackets.
    for comment in comments.iter().rev().take(COMMENT_COUNT) {
        let entry = json!({
            "author": comment.author, "editor": comment.editor, "body": comment.body,
            "created_at": comment.created_at,
        })
        .to_string();
        size += entry.len() + usize::from(!kept.is_empty());
        if size > COMMENT_BYTES {
            break;
        }
        kept.push(entry);
    }
    let cut = i64::try_from(comments.len() - kept.len()).unwrap_or(i64::MAX);
    kept.reverse();
    (format!("[{}]", kept.join(",")), cut)
}

pub(super) fn writes(card: CardLinkTarget, issue: CachedIssue, role: CardLinkRole) -> [Write; 2] {
    let link = Write::CardLinked {
        card,
        issue: issue.reference.clone(),
        role: match role {
            CardLinkRole::Refs => bosun_store::CardLinkRole::Refs,
            CardLinkRole::Closes => bosun_store::CardLinkRole::Closes,
        },
        inline: true,
        at_ms: issue.fetched_ms,
    };
    [
        Write::IssueCached {
            issue: Box::new(issue),
            require_link: false,
        },
        link,
    ]
}

pub(super) async fn link(
    state: &State,
    served: &Served,
    p: CardLinkParams,
) -> Result<CardChanged, ErrorObject> {
    let _guard = served.issue_writes.lock().await;
    let row = get(state, served, p.card).await?;
    if served
        .store
        .reader()
        .card_link(p.card)
        .await
        .map_err(failed)?
        .is_some()
    {
        return Err(failed(format!(
            "card C-{} already has an issue; unlink first",
            p.card
        )));
    }
    let issue = read_for_link(served, &row.repo, &p.issue).await?;
    #[cfg(test)]
    let node = issue.node_id.clone();
    let result = change(
        served,
        p.card,
        writes(CardLinkTarget::Id(p.card), issue, p.role).into(),
    )
    .await?;
    // Mutant (`mutant_link_writes_issue`): a link posts a comment on the fake GitHub issue.
    #[cfg(test)]
    if bosun_mutant::mutant!("mutant_link_writes_issue")
        && let Some(fake) = served.issue_github.clone()
    {
        use bosun_queue::projects_v2::GraphQl as _;
        blocking(move || {
            fake.execute(
                "mutation AddComment($subject: ID!, $body: String!) {
                addComment(input: {subjectId: $subject, body: $body}) { clientMutationId }
            }",
                &json!({ "subject": node, "body": "Synthetic link comment" }),
            )
        })
        .await
        .map_err(failed)?;
    }
    Ok(result)
}

pub(super) async fn unlink(
    state: &State,
    served: &Served,
    card: u64,
) -> Result<CardChanged, ErrorObject> {
    let _guard = served.issue_writes.lock().await;
    get(state, served, card).await?;
    change(
        served,
        card,
        vec![Write::CardUnlinked {
            card,
            at_ms: now_ms(),
        }],
    )
    .await
}

pub(super) async fn sync(
    state: &State,
    served: &Served,
    card: Option<u64>,
) -> Result<CardSync, ErrorObject> {
    let _guard = served.issue_writes.lock().await;
    let reader = served.store.reader();
    let cards = match card {
        Some(card) => vec![card],
        None => reader.active_issue_cards().await.map_err(failed)?,
    };
    let identity = served.identity_config();
    let mut result = CardSync {
        issues: Vec::new(),
        rate_limited: false,
    };
    for id in cards {
        let row = get(state, served, id).await?;
        let link = reader.card_link(id).await.map_err(failed)?.ok_or_else(|| {
            ErrorObject::new(code::NOT_FOUND, format!("card C-{id} has no linked issue"))
        })?;
        let issue = link.issue.reference.url();
        let (status, reason) = match fetch(
            served,
            identity.clone(),
            &row.repo,
            link.issue.reference.clone(),
        )
        .await
        {
            Ok(fresh) => match refresh(served, link.issue, fresh).await {
                Ok(status) => (status, None),
                Err(e) => (CardSyncStatus::Failed, Some(e.to_string())),
            },
            Err(error) => {
                result.rate_limited = matches!(error, QueueError::RateLimited(_));
                (CardSyncStatus::Failed, Some(error.to_string()))
            }
        };
        result.issues.push(CardIssueSync {
            issue,
            status,
            reason,
        });
        if result.rate_limited {
            break;
        }
    }
    Ok(result)
}

async fn refresh(
    served: &Served,
    mut old: CachedIssue,
    mut fresh: CachedIssue,
) -> Result<CardSyncStatus, bosun_store::Error> {
    old.fetched_ms = fresh.fetched_ms;
    let status = if old == fresh {
        CardSyncStatus::Unchanged
    } else if old.state == IssueState::Open && fresh.state == IssueState::Closed {
        CardSyncStatus::NowClosed
    } else {
        CardSyncStatus::Updated
    };
    // Mutant (`mutant_link_sync_keeps_state`): write the old state back after sync.
    if bosun_mutant::mutant!("mutant_link_sync_keeps_state") {
        fresh.state = old.state;
    }
    served
        .store
        .writer()
        .write(vec![Write::IssueCached {
            issue: Box::new(fresh),
            require_link: true,
        }])
        .await?;
    Ok(status)
}

#[derive(Deserialize)]
struct CommentLogins {
    author: Option<String>,
    editor: Option<String>,
}

pub(super) async fn detail(
    served: &Served,
    card: u64,
) -> Result<Option<CardLinkDetail>, ErrorObject> {
    let Some(CardLinkRow { issue, role, .. }) = served
        .store
        .reader()
        .card_link(card)
        .await
        .map_err(failed)?
    else {
        return Ok(None);
    };
    let identity = served.identity_config();
    let comments: Vec<CommentLogins> =
        serde_json::from_str(&issue.comments_json).map_err(failed)?;
    let off_allowlist = |author: Option<&str>, editor: Option<&str>| {
        !allowed(&identity.author_allowlist, author, editor)
    };
    Ok(Some(CardLinkDetail {
        role: match role {
            bosun_store::CardLinkRole::Refs => CardLinkRole::Refs,
            bosun_store::CardLinkRole::Closes => CardLinkRole::Closes,
        },
        issue: issue.reference.url(),
        title: issue.title,
        state: issue.state.as_str().to_owned(),
        updated_at: issue.updated_at,
        fetched_ms: issue.fetched_ms,
        body_off_allowlist: off_allowlist(issue.author.as_deref(), issue.editor.as_deref()),
        comments_off_allowlist: comments
            .iter()
            .filter(|c| off_allowlist(c.author.as_deref(), c.editor.as_deref()))
            .count(),
        comments_cut: issue.comments_cut,
    }))
}
