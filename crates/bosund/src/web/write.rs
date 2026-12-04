//! Browser sessions and the board's operator commands.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use bosun_api::{
    CardArchiveParams, CardEditParams, CardLinkRole, CardMoveParams, CardNewParams,
    CardPlaceParams, CardPlaceSource, CardRankColumn, CardRankGuard, CardRankParams,
    CleanupApplyOutcome, CleanupRefusal, Method as _, method,
};
use serde::Deserialize;
use tokio::time::Instant;

use super::{
    Bytes, Duration, ErrorObject, HeaderMap, HeaderValue, Incoming, Reply, Request, State,
    StatusCode, Value, api, body_bytes, code, control, digest, header, is_json, refused, reply,
    single,
};

const SESSION_TIME: Duration = Duration::from_mins(30);
const SESSION_LIMIT: usize = 64;

struct Session {
    digest: [u8; 32],
    expires: Instant,
}

pub(super) struct Sessions {
    cookie: String,
    entries: Mutex<VecDeque<Session>>,
}

impl Sessions {
    pub(super) fn new(port: u16) -> Self {
        // Cookies are shared across ports on loopback, so give each listener its own name.
        Self {
            cookie: format!("bosun-board-session-{port}"),
            entries: Mutex::default(),
        }
    }

    pub(super) async fn issue(&self, request: Request<Incoming>) -> Reply {
        if !is_json(request.headers()) {
            return refused(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }
        let bytes = match body_bytes(request.into_body()).await {
            Ok(bytes) => bytes,
            Err(status) => return refused(status),
        };
        if !serde_json::from_slice::<Value>(&bytes)
            .is_ok_and(|value| value == serde_json::json!({}))
        {
            return refused(StatusCode::BAD_REQUEST);
        }
        let Ok(token) = control::random_token("bosun-session-") else {
            return refused(StatusCode::INTERNAL_SERVER_ERROR);
        };
        let cookie = format!(
            "{}={token}; Path=/rpc; Max-Age={}; HttpOnly; SameSite=Strict",
            self.cookie,
            SESSION_TIME.as_secs(),
        );
        let now = Instant::now();
        let mut entries = self.entries.lock().expect("session lock");
        entries.retain(|session| session.expires > now);
        if entries.len() == SESSION_LIMIT {
            entries.pop_front();
        }
        entries.push_back(Session {
            digest: digest(token.as_bytes()),
            expires: now + SESSION_TIME,
        });
        let mut response = reply(StatusCode::NO_CONTENT, "text/plain", Bytes::new());
        response.headers_mut().insert(
            header::SET_COOKIE,
            HeaderValue::from_str(&cookie).expect("the session cookie is ASCII"),
        );
        response
    }

    pub(super) fn valid(&self, headers: &HeaderMap) -> bool {
        let Ok(Some(cookie)) = single(headers, header::COOKIE) else {
            return false;
        };
        let Ok(cookie) = cookie.to_str() else {
            return false;
        };
        let mut tokens = cookie.split(';').filter_map(|pair| {
            let (name, value) = pair.trim().split_once('=')?;
            (name == self.cookie).then_some(value)
        });
        let Some(token) = tokens.next() else {
            return false;
        };
        if tokens.next().is_some() {
            return false;
        }
        let presented = digest(token.as_bytes());
        let now = Instant::now();
        self.entries
            .lock()
            .expect("session lock")
            .iter()
            .any(|session| session.expires > now && session.digest == presented)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct New {
    identity: String,
    repo: Option<String>,
    title: String,
    body: String,
    request_key: Option<String>,
    #[serde(rename = "column")]
    _column: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    identity: String,
    card: u64,
    title: Option<String>,
    body: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Move {
    identity: String,
    card: u64,
    column: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rank {
    identity: String,
    card: u64,
    guard: CardRankGuard,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    identity: String,
    card: u64,
    archived: bool,
    guard: String,
}

pub(super) enum Write {
    New,
    Edit,
    Move,
    Rank,
    Place,
    Archive,
    ProgressPause,
    ProgressResume,
    RepoSettings,
    IdentityDefaultPreview,
    IdentityDefaultApply,
    Cleanup,
}

impl Write {
    pub(super) fn named(method: &str) -> Option<Self> {
        match method {
            method::CardNew::NAME => Some(Self::New),
            method::CardEdit::NAME => Some(Self::Edit),
            method::CardMove::NAME => Some(Self::Move),
            method::CardRank::NAME => Some(Self::Rank),
            method::CardPlace::NAME => Some(Self::Place),
            method::CardArchive::NAME => Some(Self::Archive),
            method::ProgressPause::NAME => Some(Self::ProgressPause),
            method::ProgressResume::NAME => Some(Self::ProgressResume),
            method::RepoSettingsApply::NAME => Some(Self::RepoSettings),
            method::IdentityModelDefaultPreview::NAME => Some(Self::IdentityDefaultPreview),
            method::IdentityModelDefaultApply::NAME => Some(Self::IdentityDefaultApply),
            method::CleanupApply::NAME => Some(Self::Cleanup),
            _ => None,
        }
    }

    pub(super) async fn dispatch(
        self,
        state: &State,
        operator: &str,
        settings: Option<&Arc<super::SettingsFile>>,
        params: Value,
    ) -> Result<Value, ErrorObject> {
        let (method, params) = match self {
            Self::ProgressPause | Self::ProgressResume => {
                return super::progress::change_pause(
                    state,
                    operator,
                    params,
                    matches!(self, Self::ProgressPause),
                )
                .await;
            }
            Self::RepoSettings => {
                return super::repo_settings::apply(state, settings, params).await;
            }
            Self::IdentityDefaultPreview => {
                return super::repo_settings::identity_default::preview(state, settings, params)
                    .await;
            }
            Self::IdentityDefaultApply => {
                return super::repo_settings::identity_default::apply(state, settings, params)
                    .await;
            }
            Self::Cleanup => return cleanup(state, params).await,
            Self::New => return create(state, operator, params).await,
            Self::Edit => {
                let p: Edit = parse(params)?;
                (
                    method::CardEdit::NAME,
                    api::result(&CardEditParams {
                        identity: p.identity,
                        card: p.card,
                        title: p.title,
                        body: p.body,
                        operator: operator.to_owned(),
                        labels: None,
                        repo: None,
                    })?,
                )
            }
            Self::Move => {
                let p: Move = parse(params)?;
                // Mutant (`mutant_board_web_write_allows_any_column`): any move destination reaches the operator path.
                if !bosun_mutant::mutant!("mutant_board_web_write_allows_any_column")
                    && !matches!(p.column.as_str(), "Backlog" | "Ready")
                {
                    return Err(ErrorObject::new(code::INVALID_PARAMS, ""));
                }
                (
                    method::CardMove::NAME,
                    api::result(&CardMoveParams {
                        identity: p.identity,
                        card: p.card,
                        column: p.column,
                        operator: operator.to_owned(),
                    })?,
                )
            }
            Self::Rank => {
                let p: Rank = parse(params)?;
                (
                    method::CardRank::NAME,
                    api::result(&CardRankParams {
                        identity: p.identity,
                        card: p.card,
                        operator: operator.to_owned(),
                        before: None,
                        guard: Some(p.guard),
                    })?,
                )
            }
            Self::Place => return place(state, operator, settings, params).await,
            Self::Archive => {
                let p: Archive = parse(params)?;
                (
                    method::CardArchive::NAME,
                    api::result(&CardArchiveParams {
                        identity: p.identity,
                        operator: operator.to_owned(),
                        card: p.card,
                        archived: p.archived,
                        guard: Some(p.guard),
                    })?,
                )
            }
        };
        crate::cards::dispatch(state, method, params).await
    }
}

async fn place(
    state: &State,
    operator: &str,
    settings: Option<&Arc<super::SettingsFile>>,
    params: Value,
) -> Result<Value, ErrorObject> {
    if params.get("operator").is_some() {
        return Err(ErrorObject::new(code::INVALID_PARAMS, ""));
    }
    let p: CardPlaceParams = parse(params)?;
    state.control.authorize(operator)?;
    let served = state.identity(&p.identity)?;
    if p.column == CardRankColumn::Ready
        && p.source != CardPlaceSource::Ready
        && p.ready_preview_guard.is_none()
    {
        return Err(ErrorObject::new(
            code::CONFLICT,
            "Preview the move into Ready before confirming.",
        ));
    }
    let revision = match settings.filter(|_| p.ready_preview_guard.is_some()) {
        Some(file) => Some(file.ready_preview_revision().await?),
        None => None,
    };
    api::result(&crate::cards::place::place(state, served, p, revision.as_deref()).await?)
}

async fn create(state: &State, operator: &str, params: Value) -> Result<Value, ErrorObject> {
    let p: New = parse(params)?;
    let request_key = match p.request_key {
        Some(key)
            if key.len() == 32
                && key
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f')) =>
        {
            Some(format!("web:{key}"))
        }
        Some(_) => {
            return Err(ErrorObject::new(
                code::INVALID_PARAMS,
                "invalid create request key",
            ));
        }
        None => None,
    };
    let result = crate::cards::create(
        state,
        CardNewParams {
            identity: p.identity,
            repo: p.repo,
            title: p.title,
            body: p.body,
            operator: operator.to_owned(),
            column: "Backlog".to_owned(),
            labels: Vec::new(),
            issue: None,
            role: CardLinkRole::default(),
        },
        request_key,
    )
    .await?;
    api::result(&result)
}

async fn cleanup(state: &State, params: Value) -> Result<Value, ErrorObject> {
    api::call::<method::CleanupApply, _, _>(params, |mut params| async move {
        let hex = |part: &str| {
            part.len() == 32
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        };
        if !params
            .candidate_id
            .split_once('.')
            .is_some_and(|(record, proof)| hex(record) && hex(proof))
        {
            return Ok(CleanupApplyOutcome::Refused {
                reason: CleanupRefusal::CandidateChanged,
            });
        }
        // Mutant (`mutant_run_repo_cleanup_missing_confirm`): submitting an ID confirms removal.
        if bosun_mutant::mutant!("mutant_run_repo_cleanup_missing_confirm") {
            params.confirm = true;
        }
        crate::executor::workspace::cleanup::apply(state, &params).await
    })
    .await
}

fn parse<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, ErrorObject> {
    serde_json::from_value(params).map_err(|_| ErrorObject::new(code::INVALID_PARAMS, ""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_http_write_refuses_expired_sessions() {
        let sessions = Sessions::new(1234);
        let mut cookie = HeaderMap::new();
        cookie.insert(
            header::COOKIE,
            HeaderValue::from_static("bosun-board-session-1234=synthetic"),
        );
        let mut entries = sessions.entries.lock().unwrap();
        entries.push_back(Session {
            digest: digest(b"synthetic"),
            expires: Instant::now() + SESSION_TIME,
        });
        drop(entries);
        assert!(sessions.valid(&cookie));
        sessions.entries.lock().unwrap()[0].expires = Instant::now();
        assert!(!sessions.valid(&cookie));
    }
}
