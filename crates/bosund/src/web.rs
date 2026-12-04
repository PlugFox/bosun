//! The optional IPv4-loopback HTTP listener for the dashboard and its RPC subset.

mod assets;
mod attempt_timeline;
mod notifications;
mod progress;
mod reflect;
mod repo_settings;
#[cfg(test)]
pub(crate) mod tests;
mod write;

use std::convert::Infallible;
use std::io::{self, Write as _};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bosun_api::rpc::{ErrorObject, Response as RpcResponse, code};
use bosun_api::{LintFinding, Method as _, method};
use bosun_client::operator::web_path as token_path;
use bosun_config::Config;
use http_body_util::{BodyExt as _, Full, LengthLimitError, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{self, HeaderName, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{HeaderMap, Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

use crate::{api, control, private_file, state::State};

use self::assets::Bundle;
pub(crate) use self::repo_settings::SettingsFile;
#[cfg(test)]
pub(crate) use self::repo_settings::identity_default::{
    apply as apply_identity_default, get as read_identity_default,
};
#[cfg(test)]
pub(crate) use self::repo_settings::{apply as apply_repo_settings, read as read_repo_settings};
use self::write::{Sessions, Write};

const BODY_LIMIT: usize = 64 << 10;
const HEADER_BUFFER: usize = 16 << 10;
const CONNECTION_LIMIT: usize = 32;
const CONNECTION_TIME: Duration = Duration::from_secs(10);

type Reply = Response<Full<Bytes>>;

pub(crate) struct Server {
    listener: TcpListener,
    addr: SocketAddr,
    access: Arc<Access>,
    token: TokenFile,
}

impl Server {
    /// Binds and publishes the token at startup, only when a port was configured.
    pub(crate) async fn configured(
        config: &Config,
        operator_file: &Path,
    ) -> Result<Option<Self>, String> {
        let Some(port) = config.daemon.web_port else {
            return Ok(None);
        };
        let address = (Ipv4Addr::LOCALHOST, port);
        let bind_error = |e| format!("daemon.web_port: cannot listen on 127.0.0.1:{port}: {e}");
        let listener = TcpListener::bind(address).await.map_err(bind_error)?;
        let addr = listener.local_addr().map_err(bind_error)?;
        let checkouts: Vec<&Path> = config
            .repos
            .values()
            .map(|repo| repo.path.as_path())
            .collect();
        control::outside_checkouts(operator_file, &checkouts)?;
        let token = TokenFile::issue(
            token_path(operator_file),
            config
                .daemon
                .web_token
                .as_ref()
                .map(bosun_config::WebToken::as_str),
        )?;
        let access = Arc::new(Access {
            host: addr.to_string(),
            origin: format!("http://{addr}"),
            digest: token.digest,
            assets: Bundle::built(),
            sessions: Sessions::new(addr.port()),
            settings: None,
        });
        Ok(Some(Self {
            listener,
            addr,
            access,
            token,
        }))
    }

    pub(crate) fn attach_repo_settings(&mut self, settings: SettingsFile) {
        Arc::get_mut(&mut self.access)
            .expect("access is owned until the server starts")
            .settings = Some(Arc::new(settings));
    }

    /// Closes the listener and all HTTP connections before the token is withdrawn.
    pub(crate) async fn serve(
        self,
        state: &Arc<State>,
        operator_token: String,
        stop: impl Future<Output = ()>,
    ) {
        crate::log::log!(
            "bosund: board HTTP at http://{} (web token file {})",
            self.addr,
            self.token.path.display()
        );
        let operator_token: Arc<str> = operator_token.into();
        let mut connections = JoinSet::new();
        tokio::pin!(stop);
        loop {
            tokio::select! {
                () = &mut stop => break,
                accepted = self.listener.accept(), if connections.len() < CONNECTION_LIMIT => {
                    match accepted {
                        Ok((stream, _)) => {
                            connections.spawn(connection(
                                stream, state.clone(), self.access.clone(), operator_token.clone(),
                            ));
                        }
                        Err(e) => {
                            crate::log::log!("bosund: board HTTP accept: {e}");
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    }
                }
                Some(_) = connections.join_next(), if !connections.is_empty() => {}
            }
        }
        drop(self.listener);
        connections.shutdown().await;
    }
}

struct TokenFile {
    path: PathBuf,
    digest: [u8; 32],
}

impl TokenFile {
    fn issue(path: PathBuf, configured: Option<&str>) -> Result<Self, String> {
        let generated;
        let token = if let Some(token) = configured {
            token
        } else {
            generated = control::random_token("bosun-web-")
                .map_err(|e| format!("daemon.web_port: cannot generate the web token: {e}"))?;
            &generated
        };
        let shown =
            |e: io::Error| format!("daemon.web_port: web token file {}: {e}", path.display());
        let dir = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir).map_err(shown)?;
        let mut temp = tempfile::Builder::new()
            .make_in(dir, private_file::create)
            .map_err(shown)?;
        writeln!(temp, "{token}").map_err(shown)?;
        temp.into_temp_path()
            .persist(&path)
            .map_err(|e| shown(e.error))?;
        Ok(Self {
            path,
            digest: digest(token.as_bytes()),
        })
    }
}

impl Drop for TokenFile {
    fn drop(&mut self) {
        let ours = std::fs::read_to_string(&self.path)
            .is_ok_and(|text| digest(text.trim_end().as_bytes()) == self.digest);
        if ours && let Err(e) = std::fs::remove_file(&self.path) {
            crate::log::log!(
                "bosund: cannot remove the web token file {}: {e}",
                self.path.display()
            );
        }
    }
}

fn digest(token: &[u8]) -> [u8; 32] {
    Sha256::digest(token).into()
}

async fn connection(
    stream: TcpStream,
    state: Arc<State>,
    access: Arc<Access>,
    operator_token: Arc<str>,
) {
    let service = service_fn(|request| async {
        Ok::<_, Infallible>(access.handle(&state, &operator_token, request).await)
    });
    let http = http1::Builder::new()
        .keep_alive(false)
        .header_read_timeout(None)
        .max_buf_size(HEADER_BUFFER)
        .serve_connection(TokioIo::new(stream), service);
    // Includes headers, body, dispatch and writing the reply. Hyper errors may carry request
    // details, so the HTTP listener does not log them or any request fields.
    let _ = tokio::time::timeout(CONNECTION_TIME, http).await;
}

struct Access {
    host: String,
    origin: String,
    digest: [u8; 32],
    assets: Bundle,
    sessions: Sessions,
    settings: Option<Arc<SettingsFile>>,
}

impl Access {
    async fn handle(&self, state: &State, operator: &str, request: Request<Incoming>) -> Reply {
        let headers = request.headers();
        // Mutant (`mutant_board_web_no_host_check`): the browser's Host is unchecked.
        if !bosun_mutant::mutant!("mutant_board_web_no_host_check")
            && !matches!(single(headers, header::HOST), Ok(Some(host)) if host == self.host.as_str())
        {
            return refused(StatusCode::FORBIDDEN);
        }
        let uri = request.uri();
        let same_origin = matches!(single(headers, header::ORIGIN),
            Ok(Some(origin)) if origin == self.origin.as_str());
        let read_origin = same_origin || !headers.contains_key(header::ORIGIN);
        // Mutant (`mutant_board_web_write_no_origin`): writes admit missing or foreign Origins.
        let write_origin = same_origin || bosun_mutant::mutant!("mutant_board_web_write_no_origin");
        if !(read_origin
            || write_origin && request.method() == Method::POST && uri.path() == "/rpc")
        {
            return refused(StatusCode::FORBIDDEN);
        }
        if uri.query().is_some() || uri.scheme().is_some() || uri.authority().is_some() {
            return refused(StatusCode::BAD_REQUEST);
        }
        match (request.method(), uri.path()) {
            (&Method::POST, "/rpc") => {
                // Mutant (`mutant_board_web_no_bearer_check`): RPC admits any caller.
                if !bosun_mutant::mutant!("mutant_board_web_no_bearer_check")
                    && !self.authorized(headers)
                {
                    return bearer_required();
                }
                self.rpc(state, operator, request, read_origin, write_origin)
                    .await
            }
            (&Method::POST, "/session") => {
                if !same_origin {
                    return refused(StatusCode::FORBIDDEN);
                }
                if !self.authorized(headers) {
                    return bearer_required();
                }
                self.sessions.issue(request).await
            }
            (_, "/rpc" | "/session") => method_not_allowed("POST"),
            (method, path) => self.assets.serve(method, path),
        }
    }

    fn authorized(&self, headers: &HeaderMap) -> bool {
        single(headers, header::AUTHORIZATION)
            .ok()
            .flatten()
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split_once(' '))
            .is_some_and(|(scheme, token)| {
                scheme.eq_ignore_ascii_case("Bearer") && digest(token.as_bytes()) == self.digest
            })
    }

    async fn rpc(
        &self,
        state: &State,
        operator: &str,
        request: Request<Incoming>,
        read_origin: bool,
        write_origin: bool,
    ) -> Reply {
        let (parts, body) = request.into_parts();
        let bytes = match body_bytes(body).await {
            Ok(bytes) => bytes,
            Err(status) => return refused(status),
        };
        let request = match parse_rpc(&bytes) {
            Ok(request) => request,
            Err(response) => return rpc_reply(*response, false, false),
        };
        let mut report_lint = false;
        let mut placement = false;
        let outcome = if let Some(write) = Write::named(&request.method) {
            if !write_origin {
                return refused(StatusCode::FORBIDDEN);
            }
            if !is_json(&parts.headers) {
                return refused(StatusCode::UNSUPPORTED_MEDIA_TYPE);
            }
            // Mutant (`mutant_board_web_write_no_cookie`): write without a browser session.
            // Mutant (`mutant_more_web_pause_accepts_without_session`): pause without a session.
            let skip_session = bosun_mutant::mutant!("mutant_board_web_write_no_cookie")
                || (matches!(write, Write::ProgressPause)
                    && bosun_mutant::mutant!("mutant_more_web_pause_accepts_without_session"));
            if !skip_session && !self.sessions.valid(&parts.headers) {
                return refused(StatusCode::UNAUTHORIZED);
            }
            // Writes require a response so the browser can distinguish a refusal from a loss.
            if request.id.is_none() {
                return rpc_reply(
                    RpcResponse::error(Value::Null, ErrorObject::new(code::INVALID_REQUEST, "")),
                    false,
                    false,
                );
            }
            placement = matches!(write, Write::Place);
            report_lint =
                matches!(write, Write::Move | Write::Place) && request.params["column"] == "Ready";
            write
                .dispatch(state, operator, self.settings.as_ref(), request.params)
                .await
        } else if !read_origin {
            return refused(StatusCode::FORBIDDEN);
        } else if request.method == method::CardReadyPreview::NAME {
            placement = true;
            api::call::<method::CardReadyPreview, _, _>(request.params, |p| async move {
                let revision = match &self.settings {
                    Some(file) => Some(file.ready_preview_revision().await?),
                    None => None,
                };
                crate::cards::ready_preview::read(state, p, revision.as_deref()).await
            })
            .await
        } else if request.method == method::IdentityModelDefaultGet::NAME {
            repo_settings::identity_default::get(state, self.settings.as_ref(), request.params)
                .await
        } else if matches!(
            request.method.as_str(),
            method::RepoSettingsGet::NAME | method::RepoSettingsPreview::NAME
        ) {
            repo_settings::read(
                state,
                self.settings.as_ref(),
                &request.method,
                request.params,
            )
            .await
        // Mutant (`mutant_board_web_no_method_allowlist`): the full dispatcher is reachable.
        // Mutant (`mutant_night_web_usage_allow_unknown`): reads outside the allowlist are reachable.
        } else if bosun_mutant::mutant!("mutant_board_web_no_method_allowlist")
            || bosun_mutant::mutant!("mutant_night_web_usage_allow_unknown")
        {
            api::dispatch(state, &request.method, request.params).await
        } else {
            read(state, &request.method, request.params).await
        };
        match request.id {
            Some(id) => rpc_reply(
                match outcome {
                    Ok(result) => RpcResponse::result(id, result),
                    Err(error) => RpcResponse::error(id, error),
                },
                report_lint,
                placement,
            ),
            None => reply(StatusCode::NO_CONTENT, "text/plain", Bytes::new()),
        }
    }
}

pub(super) async fn read(state: &State, name: &str, params: Value) -> Result<Value, ErrorObject> {
    match name {
        method::Hello::NAME
        | method::CardList::NAME
        | method::CardPage::NAME
        | method::CardShow::NAME
        | method::CardBlockerChain::NAME
        | method::TokensUsage::NAME
        | method::NotifyChannelStatus::NAME
        | method::NotifyTelegramHealth::NAME
        | method::CleanupInventory::NAME => api::dispatch(state, name, params).await,
        method::NotificationRoutingPreview::NAME => notifications::preview(state, params).await,
        method::NotificationHistory::NAME => notifications::history(state, params).await,
        method::ReflectGet::NAME => reflect::get(state, params).await,
        method::TokensByModel::NAME => {
            api::call::<method::TokensByModel, _, _>(params, |p| async move {
                api::tokens_by_model(state, &p).await
            })
            .await
        }
        method::TokensPace::NAME => {
            api::call::<method::TokensPace, _, _>(params, |p| async move {
                crate::pace::pace(
                    state,
                    state.identity(&p.identity)?,
                    crate::overview::now_ms(),
                )
                .await
            })
            .await
        }
        method::StatusOverview::NAME => progress::overview(state, params).await,
        method::CardAttemptTimeline::NAME => attempt_timeline::get(state, params).await,
        _ => Err(ErrorObject::new(code::METHOD_NOT_FOUND, "")),
    }
}

fn single(headers: &HeaderMap, name: HeaderName) -> Result<Option<&HeaderValue>, ()> {
    let mut values = headers.get_all(name).into_iter();
    let first = values.next();
    if values.next().is_some() {
        Err(())
    } else {
        Ok(first)
    }
}

fn is_json(headers: &HeaderMap) -> bool {
    let Ok(Some(value)) = single(headers, header::CONTENT_TYPE) else {
        return false;
    };
    value.to_str().is_ok_and(|value| {
        value
            .split(';')
            .next()
            .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
    })
}

async fn body_bytes(body: Incoming) -> Result<Bytes, StatusCode> {
    // Mutant (`mutant_board_web_unbounded_body`): RPC collects the body without a size limit.
    let collected = if bosun_mutant::mutant!("mutant_board_web_unbounded_body") {
        body.collect().await.map_err(|_| StatusCode::BAD_REQUEST)
    } else {
        Limited::new(body, BODY_LIMIT)
            .collect()
            .await
            .map_err(|err| {
                if err.is::<LengthLimitError>() {
                    StatusCode::PAYLOAD_TOO_LARGE
                } else {
                    StatusCode::BAD_REQUEST
                }
            })
    };
    let body = collected?;
    if body.trailers().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(body.to_bytes())
}

fn parse_rpc(bytes: &[u8]) -> Result<bosun_api::rpc::Request, Box<RpcResponse>> {
    let line = std::str::from_utf8(bytes).map_err(|_| {
        Box::new(RpcResponse::error(
            Value::Null,
            ErrorObject::new(code::PARSE_ERROR, ""),
        ))
    })?;
    let request = api::request(line)?;
    if request.id.as_ref().is_some_and(|id| !valid_id(id)) {
        return Err(Box::new(RpcResponse::error(
            Value::Null,
            ErrorObject::new(code::INVALID_REQUEST, ""),
        )));
    }
    Ok(request)
}

fn valid_id(id: &Value) -> bool {
    id.is_null() || id.is_string() || id.is_number()
}

fn rpc_reply(mut response: RpcResponse, report_lint: bool, placement: bool) -> Reply {
    if !valid_id(&response.id) {
        response.id = Value::Null;
    }
    // The local RPC diagnostics can include caller input or internal paths. Send fixed messages.
    if let Some(error) = &mut response.error {
        let findings = error
            .data
            .take()
            .filter(|_| report_lint && error.code == code::FAILED)
            .and_then(|data| serde_json::from_value::<Vec<LintFinding>>(data).ok())
            .and_then(|findings| serde_json::to_value(findings).ok());
        let message = match error.code {
            code::PARSE_ERROR => "Parse error",
            code::INVALID_REQUEST => "Invalid request",
            code::METHOD_NOT_FOUND => "Method not found",
            code::INVALID_PARAMS => "Invalid params",
            code::UNKNOWN_IDENTITY => "Unknown identity",
            code::NOT_FOUND => "Not found",
            // Placement conflicts contain only fixed text and numeric card IDs.
            code::CONFLICT if placement => &error.message,
            code::CONFLICT => "The card or anchor is no longer in this column",
            code::BOARD_PAGE_CHANGED => "The board changed. Restart paging.",
            code::REPO_SETTINGS_CHANGED => "The configuration changed. Read settings again.",
            code::REPO_SETTINGS_INVALID => "The configuration file failed validation.",
            code::FAILED if findings.is_some() => "The card failed Ready lint",
            _ => "Request failed",
        };
        *error = ErrorObject::new(error.code, message);
        error.data = findings;
    }
    match serde_json::to_vec(&response) {
        Ok(bytes) => reply(StatusCode::OK, "application/json", bytes),
        Err(_) => refused(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

fn bearer_required() -> Reply {
    let mut response = refused(StatusCode::UNAUTHORIZED);
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

fn refused(status: StatusCode) -> Reply {
    reply(
        status,
        "text/plain; charset=utf-8",
        status.canonical_reason().unwrap_or(""),
    )
}

fn method_not_allowed(allow: &'static str) -> Reply {
    let mut response = refused(StatusCode::METHOD_NOT_ALLOWED);
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static(allow));
    response
}

fn reply(status: StatusCode, content_type: &'static str, body: impl Into<Bytes>) -> Reply {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; frame-ancestors 'none'; base-uri 'none'",
        )
        .body(Full::new(body.into()))
        .expect("static response headers are valid")
}
