//! The `telegram` kind (#9): sends a message to one chat through the Telegram Bot API.
//! The daemon's opt-in command poller uses the same HTTPS client.
//!
//! A channel has one parameter, `chat`, and a secret, the bot's token:
//!
//! - The token comes from `@BotFather` in Telegram: `/newbot`, a name, a username; it answers
//!   with a token shaped like `123456789:AAAA...` (the bot's id, a colon, 35 characters).
//! - The chat: write the bot a first message (or add it to the group or the channel), then open
//!   `https://api.telegram.org/bot<token>/getUpdates` in a browser once; `message.chat.id` of
//!   the answer is the chat id (`123456789` for a person, `-1001234567890` for a group or a
//!   channel). A public channel or group may be named by its username instead (`@demo_alerts`).
//!   bosun asks for updates only when its inbound mode is explicitly configured.
//!
//! ```text
//! bosun notify add ops --kind telegram --param chat=-1001234567890 < token.txt
//! bosun notify test ops
//! ```
//!
//! PowerShell has no `<` redirection; there the token is piped:
//!
//! ```text
//! Get-Content token.txt | bosun notify add ops --kind telegram --param chat=-1001234567890
//! ```
//!
//! Each message is `POST https://api.telegram.org/bot<token>/sendMessage` with the chat, the
//! text and the link preview off, over HTTPS with the operating system's trust store (no
//! bundled root list). Plain text only: no `parse_mode`, ever (#208: an escaping error drops a
//! message). The text goes through `bosun_core::publish::scrub` and is cut to [`TEXT_CAP`]
//! characters (Telegram's own cap is 4,096).
//!
//! The answer: `ok` is a delivery; a 429 waits as Telegram says (`retry_after`); another 5xx, a
//! timeout or a transport failure is retried; a 4xx (a wrong chat, a revoked token, a bot
//! removed from the chat) is permanent. The token is in the request's URL, so no error string
//! leaves this module with it: each names the request as
//! `POST https://api.telegram.org/bot[redacted]/sendMessage`, and the token is replaced in
//! whatever the client or the service said. (`ureq` logs through the `log` facade, which bosun
//! installs no logger for.)
//!
//! The base URL is fixed in production. The client never configures or removes webhooks.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::{Notifier, SendError, check_keys};

/// The kind's name.
pub const KIND: &str = "telegram";

/// Its parameters.
const KEYS: &[&str] = &["chat"];

/// The Bot API.
const BASE: &str = "https://api.telegram.org";

/// The longest text a message carries, in characters (Telegram's cap is 4,096).
pub const TEXT_CAP: usize = 4_000;

/// The Bot API allows up to 1,024 characters in a photo caption.
const CAPTION_CAP: usize = 1_000;

/// A small chart stays well below Telegram's photo upload limit.
const CHART_BYTES_CAP: usize = 256 * 1024;

const JSON: &str = "application/json";

/// What a cut text ends with.
const CUT_MARK: &str = "...";

/// What the token is replaced with in an error.
const REDACTED: &str = "[redacted]";

/// The longest answer read, in bytes.
const ANSWER_CAP: u64 = 64 * 1024;

/// A full batch may contain long text, captions and entities even for ignored messages.
const UPDATES_CAP: u64 = 4 * 1024 * 1024;

/// The maximum number of updates requested at once.
pub const UPDATE_BATCH: u16 = 32;
/// The server's long poll fits inside the client's 30-second request deadline.
const POLL_SECONDS: u64 = 20;

/// A new ordinary message. The daemon checks its chat, sender and timestamp before using it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingMessage {
    pub chat_id: i64,
    pub private: bool,
    pub sender_id: i64,
    pub date: i64,
    pub text: String,
}

/// The chat and message Telegram associates with a callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallbackMessage {
    pub chat_id: i64,
    pub private: bool,
    /// Absent for an inaccessible message (Telegram sends a zero date).
    pub message_id: Option<i64>,
}

/// A callback from a human sender. The daemon validates its chat and menu handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingCallback {
    pub id: String,
    pub sender_id: i64,
    pub message: Option<CallbackMessage>,
    pub data: Option<String>,
}

/// A button whose data is an opaque handle of at most 64 bytes.
#[derive(Debug)]
pub struct InlineButton<'a> {
    pub text: &'a str,
    pub callback_data: &'a str,
}

/// An update to acknowledge, with any message or callback that could carry a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    pub id: i64,
    pub message: Option<IncomingMessage>,
    pub callback: Option<IncomingCallback>,
}

/// The failure categories the inbound worker can act on, with no remote or secret text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotError {
    Conflict,
    RateLimited(Option<Duration>),
    PhotoPreparation,
    PhotoFormatRejected,
    Rejected(u16),
    Unavailable,
}

/// The chat a channel posts to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Chat {
    /// A chat id: a person, or a group or a channel (negative).
    Id(i64),
    /// `@` and a public username.
    Username(String),
}

impl Chat {
    fn parse(chat: &str) -> Result<Self, String> {
        if let Ok(id) = chat.parse::<i64>() {
            return Ok(Self::Id(id));
        }
        if let Some(name) = chat.strip_prefix('@')
            && (5..=32).contains(&name.len())
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Ok(Self::Username(chat.to_owned()));
        }
        Err(format!(
            "the `chat` of a telegram channel is a chat id (an integer, negative for a group or \
             a channel) or `@` and a public username of 5 to 32 of A-Z, a-z, 0-9 and _, not \
             {chat:?}"
        ))
    }

    fn json(&self) -> Value {
        match self {
            Self::Id(id) => json!(id),
            Self::Username(name) => json!(name),
        }
    }
}

/// Whether `token` is shaped like a bot token: digits, a colon, then of A-Z, a-z, 0-9, _ and -.
fn token_shaped(token: &str) -> bool {
    token.split_once(':').is_some_and(|(id, key)| {
        !id.is_empty()
            && id.bytes().all(|b| b.is_ascii_digit())
            && key.len() >= 30
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    })
}

/// A `telegram` channel.
pub struct Telegram {
    agent: ureq::Agent,
    base: String,
    token: String,
    chat: Chat,
}

impl fmt::Debug for Telegram {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Telegram")
            .field("base", &self.base)
            .field("token", &REDACTED)
            .field("chat", &self.chat)
            .finish_non_exhaustive()
    }
}

impl Telegram {
    /// Builds a client using Telegram's HTTPS endpoint and the channel's stored parameters.
    ///
    /// # Errors
    ///
    /// The channel parameters or bot token are invalid.
    pub fn new(params: &BTreeMap<String, String>, secret: Option<&str>) -> Result<Self, String> {
        Self::with_base(BASE, params, secret)
    }

    /// A channel that talks to `base` instead of the Bot API: this crate's tests only.
    #[cfg(test)]
    pub(crate) fn for_test(
        base: &str,
        params: &BTreeMap<String, String>,
        secret: Option<&str>,
    ) -> Result<Self, String> {
        Self::with_base(base, params, secret)
    }

    /// A client for a synthetic Bot API on the IPv4 loopback interface.
    ///
    /// # Errors
    ///
    /// The channel parameters or bot token are invalid.
    #[cfg(feature = "test-endpoint")]
    pub fn loopback_for_test(
        port: u16,
        params: &BTreeMap<String, String>,
        secret: Option<&str>,
    ) -> Result<Self, String> {
        Self::with_base(&format!("http://127.0.0.1:{port}"), params, secret)
    }

    fn with_base(
        base: &str,
        params: &BTreeMap<String, String>,
        secret: Option<&str>,
    ) -> Result<Self, String> {
        check_keys(KIND, params, KEYS)?;
        let chat = params
            .get("chat")
            .ok_or_else(|| {
                "a telegram channel needs its `chat` parameter; the known ones: chat".to_owned()
            })
            .and_then(|chat| Chat::parse(chat))?;
        let token = secret
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                "a telegram channel needs its secret, the bot's token (from @BotFather), on stdin"
                    .to_owned()
            })?;
        if !token_shaped(token) {
            return Err(
                "the secret of a telegram channel is a bot token: the bot's id, a colon and its \
                 key (as @BotFather gives it)"
                    .to_owned(),
            );
        }
        let tls = ureq::tls::TlsConfig::builder()
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .build();
        let agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(crate::SEND_TIMEOUT))
            .build()
            .into();
        Ok(Self {
            agent,
            base: base.to_owned(),
            token: token.to_owned(),
            chat,
        })
    }

    /// The request, as an error names it.
    fn request(&self, method: &str) -> String {
        // Mutant (`mutant_telegram_token_in_error`): the URL with the token goes into errors.
        if bosun_mutant::mutant!("mutant_telegram_token_in_error") {
            return format!("POST {}/bot{}/{method}", self.base, self.token);
        }
        format!("POST {}/bot{REDACTED}/{method}", self.base)
    }

    /// `detail` with the token replaced, for an error.
    fn clean(&self, detail: &str) -> String {
        if bosun_mutant::mutant!("mutant_telegram_token_in_error") {
            return detail.to_owned();
        }
        detail.replace(&self.token, REDACTED)
    }

    /// What the answer of status `status` and body `body` means.
    fn answer(&self, status: u16, body: &str) -> Result<(), SendError> {
        let answer = serde_json::from_str::<Value>(body).ok();
        let ok = answer
            .as_ref()
            .and_then(|a| a.get("ok"))
            .and_then(Value::as_bool);
        if (200..300).contains(&status) && ok == Some(true) {
            return Ok(());
        }
        let description = answer
            .as_ref()
            .and_then(|a| a.get("description"))
            .and_then(Value::as_str)
            .map_or_else(|| "no description".to_owned(), |d| self.clean(d));
        let error = format!("{}: {status} {description}", self.request("sendMessage"));
        match status {
            429 => {
                let after = answer.as_ref().and_then(retry_after);
                Err(SendError::Retry { after, error })
            }
            // A server error, or a 2xx answer that is not the Bot API's (a proxy's page, a cut
            // body): try again.
            200..=299 | 500..=599 => Err(SendError::Retry { after: None, error }),
            _ => Err(SendError::Permanent(error)),
        }
    }

    fn post(
        &self,
        method: &str,
        content_type: &str,
        body: &[u8],
        cap: u64,
    ) -> Result<(u16, String), SendError> {
        let url = format!("{}/bot{}/{method}", self.base, self.token);
        let mut response = self
            .agent
            .post(&url)
            .header("Content-Type", content_type)
            .send(body)
            .map_err(|e| SendError::Retry {
                after: None,
                error: format!("{}: {}", self.request(method), self.clean(&e.to_string())),
            })?;
        let status = response.status().as_u16();
        let mut answer = String::new();
        response
            .body_mut()
            .as_reader()
            .take(cap + 1)
            .read_to_string(&mut answer)
            .map_err(|e| SendError::Retry {
                after: None,
                error: format!(
                    "{}: {status}, reading the answer: {}",
                    self.request(method),
                    self.clean(&e.to_string())
                ),
            })?;
        if answer.len() as u64 > cap {
            return Err(SendError::Retry {
                after: None,
                error: format!("{}: {status}, response too large", self.request(method)),
            });
        }
        Ok((status, answer))
    }

    /// The numeric bot ID from the token prefix. It is stable across token rotations.
    #[must_use]
    pub fn bot_id(&self) -> Option<i64> {
        self.token
            .split_once(':')?
            .0
            .parse()
            .ok()
            .filter(|id| *id > 0)
    }

    /// Reads a bounded batch. Telegram confirms earlier updates when the offset is sent.
    ///
    /// # Errors
    ///
    /// The request failed or Telegram returned unusable updates.
    pub fn get_updates(&self, offset: Option<i64>) -> Result<Vec<Update>, BotError> {
        let mut body = json!({
            "limit": UPDATE_BATCH,
            "timeout": POLL_SECONDS,
            "allowed_updates": ["message", "callback_query"],
        });
        if let Some(offset) = offset {
            body["offset"] = json!(offset);
        }
        let data = self.bot_request("getUpdates", JSON, body.to_string(), UPDATES_CAP)?;
        let updates = data["result"].as_array().ok_or(BotError::Unavailable)?;
        if updates.len() > usize::from(UPDATE_BATCH) {
            return Err(BotError::Unavailable);
        }
        updates
            .iter()
            .map(|value| {
                let id = value["update_id"]
                    .as_i64()
                    .filter(|id| (0..i64::MAX).contains(id))
                    .ok_or(BotError::Unavailable)?;
                Ok(Update {
                    id,
                    message: incoming(value),
                    callback: incoming_callback(value),
                })
            })
            .collect()
    }

    /// Sends a plain-text command reply to the validated requester's chat.
    ///
    /// # Errors
    ///
    /// The request failed or Telegram rejected the message.
    pub fn reply(&self, chat_id: i64, text: &str) -> Result<(), BotError> {
        self.bot_request(
            "sendMessage",
            JSON,
            Self::message_body(&Chat::Id(chat_id), text).to_string(),
            ANSWER_CAP,
        )?;
        Ok(())
    }

    /// Sends a plain-text menu and returns the assigned message ID.
    ///
    /// # Errors
    ///
    /// The request failed or its response did not identify the delivered message.
    pub fn send_menu(
        &self,
        chat_id: i64,
        text: &str,
        keyboard: &[Vec<InlineButton<'_>>],
    ) -> Result<i64, BotError> {
        let body = Self::menu_body(chat_id, text, keyboard)?;
        let answer = self.bot_request("sendMessage", JSON, body.to_string(), ANSWER_CAP)?;
        result_message_id(&answer, chat_id).ok_or(BotError::Unavailable)
    }

    /// Edits the existing menu in place, including its keyboard.
    ///
    /// # Errors
    ///
    /// The request failed or Telegram rejected the edit for a reason other than unchanged content.
    pub fn edit_menu(
        &self,
        chat_id: i64,
        message_id: i64,
        text: &str,
        keyboard: &[Vec<InlineButton<'_>>],
    ) -> Result<(), BotError> {
        let mut body = Self::menu_body(chat_id, text, keyboard)?;
        body["message_id"] = json!(message_id);
        let answer = self.bot_request("editMessageText", JSON, body.to_string(), ANSWER_CAP)?;
        // A no-change rejection has already been classified as a successful edit.
        if answer["ok"] == true && result_message_id(&answer, chat_id) != Some(message_id) {
            return Err(BotError::Unavailable);
        }
        Ok(())
    }

    /// Stops Telegram's callback spinner, with an optional short notification.
    ///
    /// # Errors
    ///
    /// Telegram did not confirm the acknowledgement.
    pub fn answer_callback(&self, id: &str, notice: Option<&str>) -> Result<(), BotError> {
        let mut body = json!({"callback_query_id": id});
        if let Some(notice) = notice {
            body["text"] = json!(message(notice, 200));
        }
        let answer = self.bot_request("answerCallbackQuery", JSON, body.to_string(), ANSWER_CAP)?;
        if answer["result"] != true {
            return Err(BotError::Unavailable);
        }
        Ok(())
    }

    /// Uploads a generated WebP chart as a photo to the validated requester's chat.
    ///
    /// # Errors
    ///
    /// The upload could not be prepared or sent, or Telegram rejected it.
    pub fn reply_chart(&self, chat_id: i64, caption: &str, webp: &[u8]) -> Result<(), BotError> {
        const BOUNDARY: &str = "bosun-usage-chart-boundary";
        let caption = message(caption, CAPTION_CAP);
        if webp.is_empty()
            || webp.len() > CHART_BYTES_CAP
            || caption.contains(BOUNDARY)
            || webp
                .windows(BOUNDARY.len())
                .any(|window| window == BOUNDARY.as_bytes())
        {
            return Err(BotError::PhotoPreparation);
        }
        // Mutant (`mutant_follow_tg_chart_sends_document`): upload outside the inline photo path.
        // Mutant (`mutant_expand_tg_delivery_uses_document`): send the report as a document.
        let (method, field) = if bosun_mutant::mutant!("mutant_follow_tg_chart_sends_document")
            || bosun_mutant::mutant!("mutant_expand_tg_delivery_uses_document")
        {
            ("sendDocument", "document")
        } else {
            ("sendPhoto", "photo")
        };
        let mut body = format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"chat_id\"\r\n\r\n{chat_id}\r\n\
             --{BOUNDARY}\r\nContent-Disposition: form-data; name=\"caption\"\r\n\r\n{caption}\r\n\
             --{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"usage.webp\"\r\n\
             Content-Type: image/webp\r\n\r\n"
        ).into_bytes();
        body.extend_from_slice(webp);
        body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
        let content_type = format!("multipart/form-data; boundary={BOUNDARY}");
        self.bot_request(method, &content_type, body, ANSWER_CAP)?;
        Ok(())
    }

    fn bot_request(
        &self,
        method: &str,
        content_type: &str,
        body: impl AsRef<[u8]>,
        cap: u64,
    ) -> Result<Value, BotError> {
        let (status, body) = self
            .post(method, content_type, body.as_ref(), cap)
            .map_err(|_| BotError::Unavailable)?;
        let answer = serde_json::from_str::<Value>(&body).unwrap_or(Value::Null);
        match status {
            200..=299 if answer["ok"] == true => Ok(answer),
            400 if method == "editMessageText"
                && answer["ok"] == false
                && answer["error_code"] == 400
                && answer["description"].as_str().is_some_and(|detail| {
                    detail == "Bad Request: message is not modified"
                        || detail.starts_with("Bad Request: message is not modified: ")
                }) =>
            {
                Ok(answer)
            }
            400 if method == "sendPhoto"
                && answer["ok"] == false
                && answer["error_code"] == 400
                && matches!(
                    answer["description"].as_str(),
                    Some(
                        "Bad Request: IMAGE_PROCESS_FAILED"
                            | "Bad Request: PHOTO_EXT_INVALID"
                            | "Bad Request: PHOTO_INVALID_DIMENSIONS"
                    )
                ) =>
            {
                Err(BotError::PhotoFormatRejected)
            }
            409 => Err(BotError::Conflict),
            429 => Err(BotError::RateLimited(retry_after(&answer))),
            200..=299 | 500..=599 => Err(BotError::Unavailable),
            _ => Err(BotError::Rejected(status)),
        }
    }

    fn menu_body(
        chat_id: i64,
        text: &str,
        keyboard: &[Vec<InlineButton<'_>>],
    ) -> Result<Value, BotError> {
        if keyboard
            .iter()
            .flatten()
            .any(|button| !(1..=64).contains(&button.callback_data.len()))
        {
            return Err(BotError::Unavailable);
        }
        let mut body = Self::message_body(&Chat::Id(chat_id), text);
        let inline_keyboard = keyboard
            .iter()
            .map(|row| {
                row.iter()
                    .map(|button| json!({"text": button.text, "callback_data": button.callback_data}))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        body["reply_markup"] = json!({"inline_keyboard": inline_keyboard});
        Ok(body)
    }

    fn message_body(chat: &Chat, text: &str) -> Value {
        let mut body = json!({
            "chat_id": chat.json(),
            "text": message(text, TEXT_CAP),
            "link_preview_options": {"is_disabled": true},
        });
        // Mutant (`mutant_telegram_parse_mode`): the request asks for a markup mode.
        if bosun_mutant::mutant!("mutant_telegram_parse_mode") {
            body["parse_mode"] = json!("MarkdownV2");
        }
        body
    }
}

fn result_message_id(answer: &Value, chat_id: i64) -> Option<i64> {
    let message = answer.get("result")?;
    if message.pointer("/chat/id")?.as_i64()? != chat_id {
        return None;
    }
    message["message_id"].as_i64().filter(|&id| id > 0)
}

fn retry_after(answer: &Value) -> Option<Duration> {
    // Mutant (`mutant_telegram_ignore_retry_after`): Telegram's wait is dropped.
    if bosun_mutant::mutant!("mutant_telegram_ignore_retry_after") {
        return None;
    }
    answer
        .pointer("/parameters/retry_after")
        .and_then(Value::as_u64)
        .map(Duration::from_secs)
}

fn incoming(update: &Value) -> Option<IncomingMessage> {
    let message = update.get("message")?;
    if message.get("sender_chat").is_some()
        || message.pointer("/from/is_bot") == Some(&Value::Bool(true))
    {
        return None;
    }
    Some(IncomingMessage {
        chat_id: message.pointer("/chat/id")?.as_i64()?,
        private: message.pointer("/chat/type")?.as_str()? == "private",
        sender_id: message.pointer("/from/id")?.as_i64()?,
        date: message.get("date")?.as_i64()?,
        text: message.get("text")?.as_str()?.to_owned(),
    })
}

fn incoming_callback(update: &Value) -> Option<IncomingCallback> {
    let callback = update.get("callback_query")?;
    if callback.pointer("/from/is_bot") == Some(&Value::Bool(true)) {
        return None;
    }
    let id = callback["id"].as_str().filter(|id| !id.is_empty())?;
    Some(IncomingCallback {
        id: id.to_owned(),
        sender_id: callback.pointer("/from/id")?.as_i64()?,
        message: callback.get("message").and_then(callback_message),
        data: callback["data"]
            .as_str()
            .filter(|data| (1..=64).contains(&data.len()))
            .map(str::to_owned),
    })
}

fn callback_message(message: &Value) -> Option<CallbackMessage> {
    Some(CallbackMessage {
        chat_id: message.pointer("/chat/id")?.as_i64()?,
        private: message.pointer("/chat/type")?.as_str()? == "private",
        message_id: message["date"]
            .as_i64()
            .filter(|&date| date > 0)
            .and_then(|_| message["message_id"].as_i64())
            .filter(|&id| id > 0),
    })
}

/// `text` as a reply carries it: scrubbed and redacted, then cut to `cap` characters
/// on a character boundary, ending in `...`.
fn message(text: &str, cap: usize) -> String {
    // Mutant (`mutant_telegram_no_cap`): the text is posted uncut and unscrubbed.
    if bosun_mutant::mutant!("mutant_telegram_no_cap") {
        return text.to_owned();
    }
    let clean = bosun_core::publish::scrub(text);
    if clean.chars().count() <= cap {
        return clean;
    }
    let mut cut = clean.chars().take(cap - CUT_MARK.len()).collect::<String>();
    cut.push_str(CUT_MARK);
    cut
}

impl Notifier for Telegram {
    fn send(&self, text: &str) -> Result<(), SendError> {
        let (status, answer) = self.post(
            "sendMessage",
            JSON,
            Self::message_body(&self.chat, text).to_string().as_bytes(),
            ANSWER_CAP,
        )?;
        self.answer(status, &answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    /// A synthetic bot token.
    fn token() -> String {
        format!("123456789:{}", "A".repeat(35))
    }

    fn params(chat: &str) -> BTreeMap<String, String> {
        BTreeMap::from([("chat".to_owned(), chat.to_owned())])
    }

    /// A fake Bot API on a local port that answers one request with `status` and `body`; the
    /// receiver gets the request line and the request body.
    fn serve(status: u16, body: &'static str) -> (String, mpsc::Receiver<(String, String)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut length = 0;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                let header = header.trim_end();
                if header.is_empty() {
                    break;
                }
                if let Some((name, value)) = header.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut request = vec![0; length];
            reader.read_exact(&mut request).unwrap();
            let mut stream = stream;
            write!(
                stream,
                "HTTP/1.1 {status} Canned\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            stream.flush().unwrap();
            tx.send((
                line.trim_end().to_owned(),
                String::from_utf8(request).unwrap(),
            ))
            .unwrap();
        });
        (base, rx)
    }

    fn channel(base: &str, chat: &str) -> Telegram {
        Telegram::for_test(base, &params(chat), Some(&token())).unwrap()
    }

    fn posted(rx: &mpsc::Receiver<(String, String)>) -> (String, Value) {
        let (line, body) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        (line, serde_json::from_str(&body).unwrap())
    }

    #[test]
    fn telegram_follow_menu_edit_only_accepts_a_genuine_no_change_error() {
        let keyboard = [vec![InlineButton {
            text: "Status",
            callback_data: "synthetic-handle",
        }]];
        let unchanged = r#"{"ok":false,"error_code":400,"description":"Bad Request: message is not modified: specified new message content and reply markup are exactly the same as a current content and reply markup of the message"}"#;
        let (base, rx) = serve(400, unchanged);
        assert_eq!(
            channel(&base, "42").edit_menu(42, 17, "Status", &keyboard),
            Ok(())
        );
        assert!(posted(&rx).0.contains("/editMessageText "));

        let (base, rx) = serve(
            400,
            r#"{"ok":false,"error_code":400,"description":"Bad Request: message to edit not found"}"#,
        );
        assert_eq!(
            channel(&base, "42").edit_menu(42, 17, "Status", &keyboard),
            Err(BotError::Rejected(400)),
        );
        assert!(posted(&rx).0.contains("/editMessageText "));
    }

    #[test]
    fn a_message_is_posted_as_plain_text_to_the_chat() {
        let text = "demo#4 needs you (lint), attempt 2";
        let (base, rx) = serve(200, r#"{"ok":true,"result":{}}"#);
        channel(&base, "-1001234567890").send(text).unwrap();
        let (line, body) = posted(&rx);
        assert_eq!(
            line,
            format!("POST /bot{}/sendMessage HTTP/1.1", token()),
            "{line}"
        );
        assert_eq!(body["chat_id"], json!(-1_001_234_567_890_i64), "{body}");
        assert_eq!(body["text"], json!(text), "{body}");
        assert!(body.get("parse_mode").is_none(), "{body}");
        assert_eq!(body["link_preview_options"]["is_disabled"], json!(true));

        let (base, rx) = serve(200, r#"{"ok":true,"result":{}}"#);
        channel(&base, "@demo_alerts").send(text).unwrap();
        let (_, body) = posted(&rx);
        assert_eq!(body["chat_id"], json!("@demo_alerts"), "{body}");
        assert!(body.get("parse_mode").is_none(), "{body}");
    }

    #[test]
    fn a_long_message_is_cut_to_the_cap_and_its_secrets_redacted() {
        let secret = format!("ghp_{}", "abcdefghijklmnopqrstuvwxyzABCDEFGHIJ");
        let text = format!("leaked {secret} here {}", "x".repeat(10_000));
        let text = text.chars().take(10_000).collect::<String>();
        let (base, rx) = serve(200, r#"{"ok":true,"result":{}}"#);
        channel(&base, "-100123").send(&text).unwrap();
        let (_, body) = posted(&rx);
        let sent = body["text"].as_str().unwrap();
        assert!(sent.chars().count() <= TEXT_CAP, "{}", sent.chars().count());
        assert!(sent.ends_with("..."), "{sent}");
        assert!(sent.contains("[redacted]"), "{sent}");
        assert!(!sent.contains(&secret), "{sent}");
    }

    #[test]
    fn a_rate_limit_waits_as_told_and_no_error_names_the_token() {
        let token = token();
        let prefix = "123456789:";
        let check = |error: &SendError| {
            let text = error.to_string();
            assert!(text.contains("bot[redacted]/sendMessage"), "{text}");
            assert!(!text.contains(&token), "{text}");
            assert!(!text.contains(prefix), "{text}");
        };

        let (base, _rx) = serve(
            429,
            r#"{"ok":false,"error_code":429,"description":"Too Many Requests: retry after 7","parameters":{"retry_after":7}}"#,
        );
        let error = channel(&base, "-100123").send("hello").unwrap_err();
        assert!(
            matches!(&error, SendError::Retry { after: Some(after), .. } if *after == Duration::from_secs(7)),
            "{error:?}"
        );
        check(&error);

        let (base, _rx) = serve(
            401,
            r#"{"ok":false,"error_code":401,"description":"Unauthorized"}"#,
        );
        let error = channel(&base, "-100123").send("hello").unwrap_err();
        assert!(matches!(&error, SendError::Permanent(_)), "{error:?}");
        assert!(error.to_string().contains("Unauthorized"), "{error}");
        check(&error);

        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let error = channel(&format!("http://127.0.0.1:{port}"), "-100123")
            .send("hello")
            .unwrap_err();
        assert!(
            matches!(&error, SendError::Retry { after: None, .. }),
            "{error:?}"
        );
        check(&error);
    }

    #[test]
    fn a_telegram_channel_is_built_from_its_row_and_refuses_a_bad_chat() {
        let token = token();
        let kinds = crate::Kinds::default();
        let built = crate::build(KIND, &params("-100123"), Some(&token), kinds).unwrap();
        assert!(!format!("{built:?}").contains(&token));
        crate::build(KIND, &params("@demo_alerts"), Some(&token), kinds).unwrap();

        let mut extra = params("-100123");
        extra.insert("parse_mode".to_owned(), "MarkdownV2".to_owned());
        let refusals = [
            crate::build(KIND, &params("hello"), Some(&token), kinds).unwrap_err(),
            crate::build(KIND, &params("@abc"), Some(&token), kinds).unwrap_err(),
            crate::build(KIND, &BTreeMap::new(), Some(&token), kinds).unwrap_err(),
            crate::build(KIND, &extra, Some(&token), kinds).unwrap_err(),
            crate::build(KIND, &params("-100123"), None, kinds).unwrap_err(),
            crate::build(KIND, &params("-100123"), Some("not a token"), kinds).unwrap_err(),
        ];
        for refused in &refusals {
            assert!(!refused.contains(&token), "{refused}");
            assert!(!refused.contains("123456789:"), "{refused}");
        }
        assert!(refusals[0].contains("\"hello\""), "{}", refusals[0]);
        assert!(refusals[2].contains("chat"), "{}", refusals[2]);
        assert!(
            refusals[3].contains("\"parse_mode\"") && refusals[3].contains("chat"),
            "{}",
            refusals[3]
        );
        assert!(refusals[4].contains("secret"), "{}", refusals[4]);
    }
}
