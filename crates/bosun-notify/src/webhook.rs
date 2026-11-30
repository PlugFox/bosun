//! The `webhook` kind (#9): a signed JSON `POST` to any HTTP receiver, outbound only (a home
//! server, an automation tool, a chat bridge).
//!
//! A channel has one parameter, `url`, and a secret, the key of the signature (any non-empty
//! text, used as its UTF-8 bytes; the CLI takes the first line of stdin, its line end trimmed):
//!
//! ```text
//! bosun notify add hook --kind webhook --param url=https://hooks.example.com/bosun < secret.txt
//! bosun notify test hook
//! ```
//!
//! PowerShell has no `<` redirection; there the secret is piped:
//!
//! ```text
//! Get-Content secret.txt | bosun notify add hook --kind webhook --param url=https://hooks.example.com/bosun
//! ```
//!
//! The URL is `https`, or `http` to a loopback IP literal only (`127.0.0.1`, `[::1]`; a name such
//! as `localhost` can resolve anywhere). It carries no userinfo and no fragment. Its query (a
//! token a receiver may want there) is shown as `[redacted]` wherever the channel is
//! ([`redacted_url`]): in `bosun notify list`, in the channel's `Debug` and in every error.
//!
//! Each notice of an outbox pass is one request, oldest first, with a compact JSON body:
//!
//! ```text
//! {"version":1,"delivery":"a-17","identity":"a","kind":"needs_you","repository":"demo",
//!  "item":"demo#4","at_ms":1764400000000,"text":"bosun a: demo#4 needs you (lint), attempt 2"}
//! ```
//!
//! `delivery` is `<identity>-<outbox row id>`, `kind` the notice's event, `item` `null` for an
//! event without one, `at_ms` when the event was queued (ms since the Unix epoch), `text` the
//! notice's one line as a Telegram message would say it. `bosun notify test` sends one with
//! `kind` `test` and a random `delivery` (`test-<hex>`). The headers:
//!
//! - `Content-Type: application/json`, `User-Agent: bosun/<version>`;
//! - `X-Bosun-Event`: the `kind`;
//! - `X-Bosun-Delivery`: the `delivery`;
//! - `X-Bosun-Signature-256`: `sha256=` and the lowercase hex of the HMAC-SHA256 of the raw
//!   request body under the channel's secret ([`sign`]).
//!
//! A receiver checks the signature over the bytes it got, before it parses them: it computes the
//! HMAC-SHA256 of the raw body with the secret and compares its hex with the one after `sha256=`
//! in constant time. The order of the body's keys is not part of the contract.
//!
//! Delivery is at least once: a send stops at its first failure, and the outbox retries the
//! whole batch, so a notice that was accepted may come again. It comes under the same
//! `X-Bosun-Delivery`, so a receiver drops the repeat.
//!
//! The answer (read and dropped) decides: a 2xx is a delivery; a 429 waits as its `Retry-After`
//! says (whole seconds; an HTTP date is not read); a 408, a 5xx, a timeout or a transport
//! failure is retried with the outbox's backoff; a 3xx or another 4xx is permanent. No redirect
//! is followed: it could carry the signed body to another host. One send of a batch takes at
//! most [`crate::SEND_TIMEOUT`] in all.

use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Write as _;
use std::io::Read;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hmac::{Hmac, KeyInit as _, Mac as _};
use serde_json::{Value, json};
use sha2::Sha256;
use ureq::http::Uri;

use crate::{Batch, Notifier, SendError, check_keys};

/// The kind's name.
pub const KIND: &str = "webhook";

/// Its parameters.
const KEYS: &[&str] = &["url"];

/// What a URL's query and the secret are replaced with.
const REDACTED: &str = "[redacted]";

/// The longest answer read, in bytes.
const ANSWER_CAP: u64 = 64 * 1024;

/// The version of the body.
const VERSION: u64 = 1;

/// `url` as it is shown: everything after its first `?` replaced by `[redacted]`
/// (`https://hooks.example.com/bosun?[redacted]`); unchanged without a query.
#[must_use]
pub fn redacted_url(url: &str) -> String {
    // Mutant (`mutant_webhook_query_shown`): the URL is returned as it is.
    if bosun_mutant::mutant!("mutant_webhook_query_shown") {
        return url.to_owned();
    }
    match url.split_once('?') {
        Some((before, _)) => format!("{before}?{REDACTED}"),
        None => url.to_owned(),
    }
}

/// The signature of `body` under `secret`: `sha256=` and the HMAC-SHA256 in lowercase hex.
///
/// # Panics
///
/// Never: HMAC takes a key of any length (a longer one than the block is hashed first).
#[must_use]
pub fn sign(secret: &[u8], body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC takes a key of any length");
    mac.update(body);
    let digest = mac.finalize().into_bytes();
    digest.iter().fold(String::from("sha256="), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// `url` checked as a webhook's: `https`, or `http` to a loopback IP literal; no userinfo, no
/// fragment. No refusal names the URL's query.
fn check_url(url: &str) -> Result<Uri, String> {
    const WHAT: &str = "the `url` of a webhook channel";
    if url.contains('#') {
        return Err(format!(
            "{WHAT} has a fragment (`#`), which is never sent; drop it"
        ));
    }
    let uri = url
        .parse::<Uri>()
        .map_err(|_| format!("{WHAT} is not a URL (https://host/path)"))?;
    let scheme = uri.scheme_str().unwrap_or_default();
    if scheme != "https" && scheme != "http" {
        return Err(format!("{WHAT} is https:// (or http:// to 127.0.0.1)"));
    }
    let Some(host) = uri.host().filter(|h| !h.is_empty()) else {
        return Err(format!("{WHAT} has no host"));
    };
    if uri.authority().is_some_and(|a| a.as_str().contains('@')) {
        return Err(format!(
            "{WHAT} carries a user or a password (`@`), which would be shown; put a token in \
             the query or in the secret"
        ));
    }
    // Mutant (`mutant_webhook_http_anywhere`): http to any host is accepted.
    if scheme == "http" && !bosun_mutant::mutant!("mutant_webhook_http_anywhere") {
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        let loopback = bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
        if !loopback {
            return Err(format!(
                "{WHAT} is http:// only to a loopback IP address (use 127.0.0.1 or [::1], not \
                 a name such as localhost); any other host takes https://"
            ));
        }
    }
    Ok(uri)
}

/// A `webhook` channel.
pub struct Webhook {
    agent: ureq::Agent,
    url: String,
    uri: Uri,
    secret: String,
}

impl fmt::Debug for Webhook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Webhook")
            .field("url", &redacted_url(&self.url))
            .field("secret", &REDACTED)
            .finish_non_exhaustive()
    }
}

/// What one request carries.
struct Post {
    kind: String,
    delivery: String,
    body: String,
}

impl Webhook {
    pub(crate) fn new(
        params: &BTreeMap<String, String>,
        secret: Option<&str>,
    ) -> Result<Self, String> {
        check_keys(KIND, params, KEYS)?;
        let url = params.get("url").ok_or_else(|| {
            "a webhook channel needs its `url` parameter; the known ones: url".to_owned()
        })?;
        let uri = check_url(url)?;
        let secret = secret.filter(|s| !s.is_empty()).ok_or_else(|| {
            "a webhook channel needs its secret, the key of the signature, on stdin".to_owned()
        })?;
        let tls = ureq::tls::TlsConfig::builder()
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .build();
        // With no redirect followed, ureq hands a 3xx back as the response.
        let agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(crate::SEND_TIMEOUT))
            .build()
            .into();
        Ok(Self {
            agent,
            url: url.clone(),
            uri,
            secret: secret.to_owned(),
        })
    }

    /// The request, as an error names it.
    fn request(&self) -> String {
        format!("POST {}", redacted_url(&self.url))
    }

    /// `detail` with the URL, its query and the secret replaced, for an error.
    fn clean(&self, detail: &str) -> String {
        let mut clean = detail.replace(&self.url, &redacted_url(&self.url));
        if let Some(query) = self.uri.query().filter(|q| !q.is_empty()) {
            clean = clean.replace(query, REDACTED);
        }
        clean.replace(&self.secret, REDACTED)
    }

    /// Posts `post`, giving it at most `left`.
    fn post(&self, post: &Post, left: Duration) -> Result<(), SendError> {
        // Mutant (`mutant_webhook_signs_other_bytes`): the signature is over
        // `serde_json::to_string_pretty` of the body while the compact body is sent.
        let signed = if bosun_mutant::mutant!("mutant_webhook_signs_other_bytes") {
            serde_json::from_str::<Value>(&post.body)
                .and_then(|v| serde_json::to_string_pretty(&v))
                .unwrap_or_default()
        } else {
            post.body.clone()
        };
        let signature = sign(self.secret.as_bytes(), signed.as_bytes());
        let response = self
            .agent
            .post(self.uri.clone())
            .config()
            .timeout_global(Some(left))
            .build()
            .header("Content-Type", "application/json")
            .header("User-Agent", concat!("bosun/", env!("CARGO_PKG_VERSION")))
            .header("X-Bosun-Event", post.kind.as_str())
            .header("X-Bosun-Delivery", post.delivery.as_str())
            .header("X-Bosun-Signature-256", signature.as_str())
            .send(post.body.as_str());
        let mut response = match response {
            Ok(response) => response,
            Err(e) => {
                return Err(SendError::Retry {
                    after: None,
                    error: format!("{}: {}", self.request(), self.clean(&e.to_string())),
                });
            }
        };
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(Duration::from_secs);
        // The answer is read and dropped: no body of it goes into an error.
        let _ = std::io::copy(
            &mut response.body_mut().as_reader().take(ANSWER_CAP),
            &mut std::io::sink(),
        );
        answer(&self.request(), status, retry_after)
    }

    /// The request of one notice of `batch`.
    fn notice(batch: &Batch<'_>, queued: &crate::Queued) -> Post {
        // Mutant (`mutant_webhook_delivery_random`): each POST gets a fresh random delivery id
        // (`crate::entry_id()`).
        let delivery = if bosun_mutant::mutant!("mutant_webhook_delivery_random") {
            format!(
                "{}-{}",
                batch.identity,
                crate::entry_id().unwrap_or_default()
            )
        } else {
            format!("{}-{}", batch.identity, queued.id)
        };
        let notice = &queued.notice;
        let body = json!({
            "version": VERSION,
            "delivery": delivery,
            "identity": batch.identity,
            "kind": notice.event,
            "repository": notice.repo,
            "item": notice.item,
            "at_ms": queued.at_ms,
            "text": crate::render(batch.identity, std::slice::from_ref(notice), crate::TEXT_CAP),
        });
        Post {
            kind: notice.event.clone(),
            delivery,
            body: body.to_string(),
        }
    }
}

/// What an answer of `status` to `request` means; `retry_after` is its `Retry-After` in
/// seconds, when it has one.
fn answer(request: &str, status: u16, retry_after: Option<Duration>) -> Result<(), SendError> {
    let error = format!("{request}: {status}");
    match status {
        200..=299 => Ok(()),
        429 => {
            // Mutant (`mutant_webhook_ignore_retry_after`): the header is ignored.
            let after = if bosun_mutant::mutant!("mutant_webhook_ignore_retry_after") {
                None
            } else {
                retry_after
            };
            Err(SendError::Retry { after, error })
        }
        408 | 500..=599 => Err(SendError::Retry { after: None, error }),
        300..=399 => Err(SendError::Permanent(format!(
            "{error} (a redirect, which is not followed)"
        ))),
        _ => Err(SendError::Permanent(error)),
    }
}

impl Notifier for Webhook {
    /// The test message: one request of kind `test`.
    fn send(&self, text: &str) -> Result<(), SendError> {
        let id = crate::entry_id().map_err(|error| SendError::Retry { after: None, error })?;
        let delivery = format!("test-{id}");
        let at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        let body = json!({
            "version": VERSION,
            "delivery": delivery,
            "identity": Value::Null,
            "kind": "test",
            "repository": Value::Null,
            "item": Value::Null,
            "at_ms": at_ms,
            "text": crate::text(text),
        });
        let post = Post {
            kind: "test".to_owned(),
            delivery,
            body: body.to_string(),
        };
        self.post(&post, crate::SEND_TIMEOUT)
    }

    /// One request per notice, oldest first; it stops at the first failure.
    fn send_batch(&self, batch: &Batch<'_>) -> Result<(), SendError> {
        let start = Instant::now();
        let total = batch.notices.len();
        for (done, queued) in batch.notices.iter().enumerate() {
            let left = crate::SEND_TIMEOUT.saturating_sub(start.elapsed());
            if left.is_zero() {
                return Err(SendError::Retry {
                    after: None,
                    error: format!(
                        "{}: the send's time ran out after {done} of {total} notices",
                        self.request()
                    ),
                });
            }
            self.post(&Self::notice(batch, queued), left)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    use crate::{Kinds, Notice, Queued};

    const SECRET: &str = "synthetic-webhook-secret-7d2e";
    const QUERY: &str = "token=synthetic-query-91ab";

    /// One request a listener got.
    #[derive(Debug)]
    struct Request {
        line: String,
        headers: BTreeMap<String, String>,
        body: Vec<u8>,
    }

    impl Request {
        fn header(&self, name: &str) -> &str {
            self.headers.get(name).map_or("", String::as_str)
        }

        fn json(&self) -> Value {
            serde_json::from_slice(&self.body).unwrap()
        }
    }

    /// A receiver on a local port that accepts one connection per answer (a status and extra
    /// header lines) and sends each request it reads to the returned receiver.
    fn serve(answers: Vec<(u16, &str)>) -> (u16, mpsc::Receiver<Request>) {
        let answers: Vec<(u16, String)> = answers
            .into_iter()
            .map(|(s, h)| (s, h.to_owned()))
            .collect();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for (status, extra) in answers {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut headers = BTreeMap::new();
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    let header = header.trim_end();
                    if header.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = header.split_once(':') {
                        headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
                    }
                }
                let length = headers
                    .get("content-length")
                    .map_or(0, |l| l.parse().unwrap());
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let mut stream = stream;
                let extra = if extra.is_empty() {
                    String::new()
                } else {
                    format!("{extra}\r\n")
                };
                write!(
                    stream,
                    "HTTP/1.1 {status} Canned\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
                stream.flush().unwrap();
                let _ = tx.send(Request {
                    line: line.trim_end().to_owned(),
                    headers,
                    body,
                });
            }
        });
        (port, rx)
    }

    fn params(url: &str) -> BTreeMap<String, String> {
        BTreeMap::from([("url".to_owned(), url.to_owned())])
    }

    fn channel(url: &str) -> Box<dyn Notifier> {
        crate::build(KIND, &params(url), Some(SECRET), Kinds::default()).unwrap()
    }

    fn queued(id: i64, event: &str, item: Option<&str>, facts: &[(&str, &str)]) -> Queued {
        Queued {
            id,
            at_ms: 1_764_400_000_000,
            notice: Notice {
                event: event.to_owned(),
                repo: "demo".to_owned(),
                item: item.map(str::to_owned),
                facts: facts
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect(),
            },
        }
    }

    fn batch(notices: &[Queued]) -> Batch<'_> {
        Batch {
            identity: "a",
            text: "bosun a: coalesced",
            notices,
        }
    }

    fn got(rx: &mpsc::Receiver<Request>) -> Request {
        rx.recv_timeout(Duration::from_secs(10)).unwrap()
    }

    /// A local port nobody listens on.
    fn closed_port() -> u16 {
        TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    #[test]
    fn a_notice_is_posted_as_json_signed_over_its_raw_body() {
        assert_eq!(
            sign(b"Jefe", b"what do ya want for nothing?"),
            "sha256=5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );

        let (port, rx) = serve(vec![(204, ""), (204, "")]);
        let notices = [
            queued(
                17,
                "needs_you",
                Some("demo#4"),
                &[("reason", "lint"), ("attempt", "2")],
            ),
            queued(18, "ready_drained", None, &[]),
        ];
        channel(&format!("http://127.0.0.1:{port}/hook"))
            .send_batch(&batch(&notices))
            .unwrap();
        let first = got(&rx);
        assert_eq!(first.line, "POST /hook HTTP/1.1");
        assert_eq!(
            first.header("x-bosun-signature-256"),
            sign(SECRET.as_bytes(), &first.body),
            "{first:?}"
        );
        assert_eq!(first.header("x-bosun-event"), "needs_you");
        assert_eq!(first.header("x-bosun-delivery"), "a-17");
        assert_eq!(first.header("content-type"), "application/json");
        assert!(
            first.header("user-agent").starts_with("bosun/"),
            "{first:?}"
        );
        assert_eq!(
            first.json(),
            json!({
                "version": 1,
                "delivery": "a-17",
                "identity": "a",
                "kind": "needs_you",
                "repository": "demo",
                "item": "demo#4",
                "at_ms": 1_764_400_000_000_i64,
                "text": "bosun a: demo#4 needs you (lint), attempt 2",
            })
        );
        let second = got(&rx);
        assert_eq!(
            second.header("x-bosun-signature-256"),
            sign(SECRET.as_bytes(), &second.body)
        );
        assert_eq!(second.header("x-bosun-delivery"), "a-18");
        assert_eq!(second.json()["item"], Value::Null);
        assert_eq!(second.json()["kind"], json!("ready_drained"));
    }

    #[test]
    fn a_retried_notice_keeps_its_delivery_id() {
        let (port, rx) = serve(vec![(503, ""), (200, ""), (200, "")]);
        let notices = [
            queued(17, "needs_you", Some("demo#4"), &[("reason", "lint")]),
            queued(18, "repo_paused", None, &[("sessions", "3")]),
        ];
        let hook = channel(&format!("http://127.0.0.1:{port}/hook"));
        let error = hook.send_batch(&batch(&notices)).unwrap_err();
        assert!(
            matches!(&error, SendError::Retry { after: None, .. }),
            "{error:?}"
        );
        let failed = got(&rx);
        hook.send_batch(&batch(&notices)).unwrap();
        let again = [got(&rx), got(&rx)];
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        assert_eq!(failed.header("x-bosun-delivery"), "a-17");
        assert_eq!(
            again
                .iter()
                .map(|r| r.header("x-bosun-delivery"))
                .collect::<Vec<_>>(),
            ["a-17", "a-18"]
        );
        assert_eq!(
            again
                .iter()
                .map(|r| r.header("x-bosun-event"))
                .collect::<Vec<_>>(),
            ["needs_you", "repo_paused"]
        );
        assert_eq!(
            failed.header("x-bosun-delivery"),
            again[0].header("x-bosun-delivery")
        );
    }

    #[test]
    fn a_rate_limit_waits_as_told_and_a_client_error_is_permanent() {
        let notices = [queued(17, "needs_you", Some("demo#4"), &[])];
        let outcome = |status: u16, extra: &str| {
            let (port, rx) = serve(vec![(status, extra)]);
            let result =
                channel(&format!("http://127.0.0.1:{port}/hook")).send_batch(&batch(&notices));
            got(&rx);
            result
        };

        let error = outcome(429, "Retry-After: 7").unwrap_err();
        assert!(
            matches!(&error, SendError::Retry { after: Some(after), .. } if *after == Duration::from_secs(7)),
            "{error:?}"
        );
        let error = outcome(429, "Retry-After: Wed, 21 Oct 2026 07:28:00 GMT").unwrap_err();
        assert!(
            matches!(&error, SendError::Retry { after: None, .. }),
            "{error:?}"
        );
        let error = outcome(500, "").unwrap_err();
        assert!(
            matches!(&error, SendError::Retry { after: None, .. }),
            "{error:?}"
        );
        let error = outcome(404, "").unwrap_err();
        assert!(matches!(&error, SendError::Permanent(_)), "{error:?}");

        let other = TcpListener::bind("127.0.0.1:0").unwrap();
        let location = format!(
            "Location: http://127.0.0.1:{}/elsewhere",
            other.local_addr().unwrap().port()
        );
        let error = outcome(301, &location).unwrap_err();
        assert!(matches!(&error, SendError::Permanent(_)), "{error:?}");
        other.set_nonblocking(true).unwrap();
        assert!(
            matches!(other.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "the redirect was followed"
        );

        let error = channel(&format!("http://127.0.0.1:{}/hook", closed_port()))
            .send_batch(&batch(&notices))
            .unwrap_err();
        assert!(
            matches!(&error, SendError::Retry { after: None, .. }),
            "{error:?}"
        );
    }

    #[test]
    fn only_https_or_loopback_http_urls_are_accepted() {
        let kinds = Kinds::default();
        for url in [
            "https://hooks.example.com/bosun",
            "https://hooks.example.com:8443/x?token=synthetic-query-91ab",
            "http://127.0.0.1:8080/hook",
            "http://127.5.6.7/h",
            "http://[::1]:9/h",
        ] {
            crate::build(KIND, &params(url), Some(SECRET), kinds)
                .unwrap_or_else(|e| panic!("{url}: {e}"));
        }

        let mut refusals = Vec::new();
        for url in [
            "http://hooks.example.com/bosun",
            "http://localhost:8080/",
            "http://10.0.0.1/",
            "http://[::2]/",
            "ftp://hooks.example.com/",
            "https://user:pw@hooks.example.com/",
            "https://hooks.example.com/#x",
            "not a url",
            "http://hooks.example.com/bosun?token=synthetic-query-91ab",
        ] {
            let refused = crate::build(KIND, &params(url), Some(SECRET), kinds)
                .map(|_| ())
                .expect_err(url);
            refusals.push(refused);
        }
        assert!(refusals[1].contains("127.0.0.1"), "{}", refusals[1]);
        assert!(!refusals[5].contains("pw"), "{}", refusals[5]);

        let missing = crate::build(KIND, &BTreeMap::new(), Some(SECRET), kinds)
            .map(|_| ())
            .unwrap_err();
        assert!(missing.contains("url"), "{missing}");
        let mut extra = params("https://hooks.example.com/bosun");
        extra.insert("method".to_owned(), "PUT".to_owned());
        let unknown = crate::build(KIND, &extra, Some(SECRET), kinds)
            .map(|_| ())
            .unwrap_err();
        assert!(
            unknown.contains("\"method\"") && unknown.contains("url"),
            "{unknown}"
        );
        let good = params("https://hooks.example.com/bosun?token=synthetic-query-91ab");
        let no_secret = crate::build(KIND, &good, None, kinds)
            .map(|_| ())
            .unwrap_err();
        assert!(
            no_secret.contains("secret") && no_secret.contains("stdin"),
            "{no_secret}"
        );
        let empty = crate::build(KIND, &good, Some(""), kinds)
            .map(|_| ())
            .unwrap_err();
        assert!(empty.contains("secret"), "{empty}");
        refusals.extend([missing, unknown, no_secret, empty]);

        for refused in &refusals {
            assert!(!refused.contains("synthetic-query-91ab"), "{refused}");
            assert!(!refused.contains(SECRET), "{refused}");
        }
    }

    #[test]
    fn no_error_or_view_names_the_secret_or_the_query() {
        let (port, rx) = serve(vec![(500, "")]);
        let url = format!("http://127.0.0.1:{port}/hook?{QUERY}");
        let hook = channel(&url);
        let notices = [queued(17, "needs_you", Some("demo#4"), &[])];
        let answered = hook.send_batch(&batch(&notices)).unwrap_err();
        let request = got(&rx);
        assert_eq!(request.line, format!("POST /hook?{QUERY} HTTP/1.1"));
        // The listener has answered its one connection and is gone: the port is closed.
        thread::sleep(Duration::from_millis(100));
        let refused = hook.send_batch(&batch(&notices)).unwrap_err();
        let debug = format!("{hook:?}");
        for shown in [answered.to_string(), refused.to_string(), debug.clone()] {
            assert!(!shown.contains("synthetic-query-91ab"), "{shown}");
            assert!(!shown.contains(SECRET), "{shown}");
        }
        for error in [&answered, &refused] {
            assert!(error.to_string().contains("/hook?[redacted]"), "{error}");
        }
        assert!(debug.contains("/hook?[redacted]"), "{debug}");

        assert_eq!(
            crate::shown_params(KIND, &params(&url)),
            params(&format!("http://127.0.0.1:{port}/hook?[redacted]"))
        );
        let chat = BTreeMap::from([("chat".to_owned(), "-100123".to_owned())]);
        assert_eq!(crate::shown_params("telegram", &chat), chat);
    }
}
