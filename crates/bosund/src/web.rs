//! The optional IPv4-loopback HTTP listener for the board shell and read-only RPC.

#[cfg(test)]
mod tests;

use std::convert::Infallible;
use std::io::{self, Write as _};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bosun_api::rpc::{ErrorObject, Response as RpcResponse, code};
use bosun_api::{Method as _, method};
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

const BODY_LIMIT: usize = 64 << 10;
const HEADER_BUFFER: usize = 16 << 10;
const CONNECTION_LIMIT: usize = 32;
const CONNECTION_TIME: Duration = Duration::from_secs(10);
const SHELL: &str = "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\">\
                     <title>Bosun</title><body><main id=\"app\"></main></body></html>";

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
        let token = TokenFile::issue(token_path(operator_file))?;
        let access = Arc::new(Access {
            host: addr.to_string(),
            origin: format!("http://{addr}"),
            digest: token.digest,
        });
        Ok(Some(Self {
            listener,
            addr,
            access,
            token,
        }))
    }

    /// Closes the listener and all HTTP connections before the token is withdrawn.
    pub(crate) async fn serve(self, state: &Arc<State>, stop: impl Future<Output = ()>) {
        crate::log::log!(
            "bosund: board HTTP at http://{} (web token file {})",
            self.addr,
            self.token.path.display()
        );
        let mut connections = JoinSet::new();
        tokio::pin!(stop);
        loop {
            tokio::select! {
                () = &mut stop => break,
                accepted = self.listener.accept(), if connections.len() < CONNECTION_LIMIT => {
                    match accepted {
                        Ok((stream, _)) => {
                            connections.spawn(connection(stream, state.clone(), self.access.clone()));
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

fn token_path(operator_file: &Path) -> PathBuf {
    let mut path = operator_file.as_os_str().to_owned();
    path.push(".web-token");
    path.into()
}

struct TokenFile {
    path: PathBuf,
    digest: [u8; 32],
}

impl TokenFile {
    fn issue(path: PathBuf) -> Result<Self, String> {
        let token = control::random_token("bosun-web-")
            .map_err(|e| format!("daemon.web_port: cannot generate the web token: {e}"))?;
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

async fn connection(stream: TcpStream, state: Arc<State>, access: Arc<Access>) {
    let service =
        service_fn(|request| async { Ok::<_, Infallible>(access.handle(&state, request).await) });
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
}

impl Access {
    async fn handle(&self, state: &State, request: Request<Incoming>) -> Reply {
        let headers = request.headers();
        // Mutant (`mutant_board_web_no_host_check`): the browser's Host is unchecked.
        if !bosun_mutant::mutant!("mutant_board_web_no_host_check")
            && !matches!(single(headers, header::HOST), Ok(Some(host)) if host == self.host.as_str())
        {
            return refused(StatusCode::FORBIDDEN);
        }
        match single(headers, header::ORIGIN) {
            Ok(None) => {}
            Ok(Some(origin)) if origin == self.origin.as_str() => {}
            _ => return refused(StatusCode::FORBIDDEN),
        }
        let uri = request.uri();
        if uri.query().is_some() || uri.scheme().is_some() || uri.authority().is_some() {
            return refused(StatusCode::BAD_REQUEST);
        }
        match (request.method(), uri.path()) {
            (&Method::GET, "/") => reply(StatusCode::OK, "text/html; charset=utf-8", SHELL),
            (&Method::POST, "/rpc") => {
                // Mutant (`mutant_board_web_no_bearer_check`): RPC admits any caller.
                if !bosun_mutant::mutant!("mutant_board_web_no_bearer_check")
                    && !self.authorized(headers)
                {
                    let mut reply = refused(StatusCode::UNAUTHORIZED);
                    reply
                        .headers_mut()
                        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
                    return reply;
                }
                rpc(state, request.into_body()).await
            }
            (_, path @ ("/" | "/rpc")) => {
                let mut reply = refused(StatusCode::METHOD_NOT_ALLOWED);
                reply.headers_mut().insert(
                    header::ALLOW,
                    HeaderValue::from_static(if path == "/" { "GET" } else { "POST" }),
                );
                reply
            }
            _ => refused(StatusCode::NOT_FOUND),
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

async fn rpc(state: &State, body: Incoming) -> Reply {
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
    let bytes = match collected {
        Ok(body) if body.trailers().is_none() => body.to_bytes(),
        Ok(_) => return refused(StatusCode::BAD_REQUEST),
        Err(status) => return refused(status),
    };
    let Ok(line) = std::str::from_utf8(&bytes) else {
        return rpc_reply(RpcResponse::error(
            Value::Null,
            ErrorObject::new(code::PARSE_ERROR, ""),
        ));
    };
    let request = match api::request(line) {
        Ok(request) if request.id.as_ref().is_none_or(valid_id) => request,
        Ok(_) => {
            return rpc_reply(RpcResponse::error(
                Value::Null,
                ErrorObject::new(code::INVALID_REQUEST, ""),
            ));
        }
        Err(response) => return rpc_reply(*response),
    };
    // Mutant (`mutant_board_web_no_method_allowlist`): the full dispatcher is reachable.
    let outcome = if bosun_mutant::mutant!("mutant_board_web_no_method_allowlist")
        || matches!(
            request.method.as_str(),
            method::Hello::NAME | method::CardList::NAME | method::CardShow::NAME
        ) {
        api::dispatch(state, &request.method, request.params).await
    } else {
        Err(ErrorObject::new(code::METHOD_NOT_FOUND, ""))
    };
    match request.id {
        Some(id) => rpc_reply(match outcome {
            Ok(result) => RpcResponse::result(id, result),
            Err(error) => RpcResponse::error(id, error),
        }),
        None => reply(StatusCode::NO_CONTENT, "text/plain", Bytes::new()),
    }
}

fn valid_id(id: &Value) -> bool {
    id.is_null() || id.is_string() || id.is_number()
}

fn rpc_reply(mut response: RpcResponse) -> Reply {
    if !valid_id(&response.id) {
        response.id = Value::Null;
    }
    // The local RPC diagnostics can include caller input or internal paths. Send fixed messages.
    if let Some(error) = &mut response.error {
        let message = match error.code {
            code::PARSE_ERROR => "Parse error",
            code::INVALID_REQUEST => "Invalid request",
            code::METHOD_NOT_FOUND => "Method not found",
            code::INVALID_PARAMS => "Invalid params",
            code::UNKNOWN_IDENTITY => "Unknown identity",
            code::NOT_FOUND => "Not found",
            _ => "Request failed",
        };
        *error = ErrorObject::new(error.code, message);
    }
    match serde_json::to_vec(&response) {
        Ok(bytes) => reply(StatusCode::OK, "application/json", bytes),
        Err(_) => refused(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

fn refused(status: StatusCode) -> Reply {
    reply(
        status,
        "text/plain; charset=utf-8",
        status.canonical_reason().unwrap_or(""),
    )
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
