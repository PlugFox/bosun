//! Opt-in Telegram commands for one identity. The worker has the bot's notification
//! credential, a durable inbox, typed queries, and an optional draft approval path.
//! It never enters RPC dispatch.

use std::fmt::Write as _;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bosun_config::{TelegramAccess, TelegramBot};
use bosun_notify::telegram::{self, BotError, Telegram, UPDATE_BATCH, Update};
use bosun_store::{ChannelRow, Reader, Writer};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::executor::blocking;
use crate::repo_set::RepoSet;
use crate::state::{Served, State};

mod chart;
mod draft;

/// Telegram keeps queued updates for at most 24h and may reassign IDs after a week of idle.
const CURSOR_LIFETIME_S: i64 = 48 * 60 * 60;
const MAX_AGE_S: i64 = 5 * 60;
const CLOCK_SKEW_S: i64 = 30;
const POLL_GAP: Duration = Duration::from_millis(250);
const INITIAL_BACKOFF: Duration = Duration::from_secs(5);
const MAX_BACKOFF: Duration = Duration::from_mins(1);
const QUERY_TIMEOUT: Duration = Duration::from_secs(10);
const REPORT_REPOS: usize = 20;

pub(crate) struct Running {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
    #[cfg(test)]
    query_count: Arc<std::sync::atomic::AtomicUsize>,
}

impl Running {
    pub(crate) async fn stop(self) {
        let _ = self.stop.send(true);
        let _ = self.task.await;
    }
}

pub(crate) async fn start(state: &State, config: Option<&TelegramBot>) -> Option<Running> {
    launch(
        state,
        config,
        &std::env::temp_dir(),
        |row, secret| Telegram::new(&row.params, Some(secret)),
        // The agent runners do not offer a bounded tool-free planner call.
        None,
    )
    .await
}

async fn launch(
    state: &State,
    config: Option<&TelegramBot>,
    lock_dir: &Path,
    client: impl FnOnce(&ChannelRow, &str) -> Result<Telegram, String>,
    planner: Option<Box<dyn draft::Planner>>,
) -> Option<Running> {
    let config = config?;
    let log = format!(
        "bosund: Telegram inbound {}/{}",
        config.identity, config.channel
    );
    let result = async {
        let served = state
            .identities
            .get(&config.identity)
            .ok_or("identity unavailable")?;
        let (entry, bot) = connect(served, config, client).await?;
        let bot_id = bot
            .bot_id()
            .ok_or("the bot token needs a positive numeric bot ID")?;
        let lock = lock_bot(lock_dir, bot_id)?;
        let reader = served.store.reader().clone();
        let cursor = reader
            .telegram_cursor(bot_id)
            .await
            .map_err(|_| "cannot read the inbox")?;
        let worker = Poller {
            config: config.clone(),
            log: log.clone(),
            bot: Arc::new(bot),
            bot_id,
            entry,
            cursor,
            bootstrap: cursor.is_none(),
            writer: served.store.writer().clone(),
            drafts: planner.filter(|_| config.draft_enabled).map(|planner| {
                draft::Drafts::new(
                    planner,
                    reader.clone(),
                    served.store.writer().clone(),
                    config.draft_include_titles,
                )
            }),
            queries: Queries {
                reader,
                repos: served.repos.clone(),
                #[cfg(test)]
                count: Arc::default(),
            },
        };
        let (stop, rx) = watch::channel(false);
        #[cfg(test)]
        let query_count = worker.queries.count.clone();
        let task = tokio::spawn(async move {
            let _lock = lock;
            worker.run(rx).await;
        });
        Ok::<_, &str>(Running {
            stop,
            task,
            #[cfg(test)]
            query_count,
        })
    }
    .await;
    match result {
        Ok(running) => Some(running),
        Err(error) => {
            crate::log::log!("{log}: {error}");
            None
        }
    }
}

async fn connect(
    served: &Served,
    config: &TelegramBot,
    client: impl FnOnce(&ChannelRow, &str) -> Result<Telegram, String>,
) -> Result<(String, Telegram), &'static str> {
    let row = channel(served.store.reader(), &config.channel)
        .await
        .map_err(|_| "cannot read notification channels")?
        .ok_or("the configured notification channel is missing")?;
    if row.kind != telegram::KIND {
        return Err("the channel must be Telegram");
    }
    if let TelegramAccess::Legacy { chat_id, .. } = config.access
        && row.params.get("chat").and_then(|chat| chat.parse().ok()) != Some(chat_id)
    {
        return Err("the channel's numeric chat must match chat_id");
    }
    let secret = served
        .notify
        .get(row.secret_entry.clone())
        .await
        .map_err(|_| "cannot open the channel credential")?
        .ok_or("the channel has no bot credential")?;
    let bot = client(&row, &secret).map_err(|_| "invalid Telegram channel or bot credential")?;
    Ok((row.secret_entry, bot))
}

async fn channel(reader: &Reader, name: &str) -> Result<Option<ChannelRow>, bosun_store::Error> {
    Ok(reader
        .channels()
        .await?
        .into_iter()
        .find(|row| row.name == name))
}

fn lock_bot(dir: &Path, bot_id: i64) -> Result<File, &'static str> {
    // Keep the lock file in place so every local daemon opens the same inode. The OS
    // releases the lock on close, including when a daemon exits without shutting down.
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(format!("bosun-telegram-{bot_id}.lock")))
        .map_err(|_| "cannot open the local bot poller lock")?;
    file.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => "another local poller already holds this bot",
        TryLockError::Error(_) => "cannot lock the local bot poller",
    })?;
    Ok(file)
}

struct Poller {
    config: TelegramBot,
    log: String,
    bot: Arc<Telegram>,
    bot_id: i64,
    entry: String,
    /// ID and Unix seconds. The next poll sends the ID plus one.
    cursor: Option<(i64, i64)>,
    bootstrap: bool,
    writer: Writer,
    drafts: Option<draft::Drafts>,
    queries: Queries,
}

impl Poller {
    async fn run(mut self, mut stop: watch::Receiver<bool>) {
        let mut backoff = INITIAL_BACKOFF;
        while !*stop.borrow() && self.channel_is_current().await {
            let result = self.poll(&mut stop).await;
            let delay = match result {
                Ok(()) => {
                    backoff = INITIAL_BACKOFF;
                    POLL_GAP
                }
                Err(Failure::Store) => {
                    crate::log::log!("{}: cannot record Telegram update in the inbox", self.log);
                    backoff
                }
                Err(Failure::Api(error)) => {
                    self.report_poll_error(error);
                    wait_after(error, backoff)
                }
            };
            if result.is_err() {
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
            if wait(delay, &mut stop).await {
                break;
            }
        }
    }

    async fn poll(&mut self, stop: &mut watch::Receiver<bool>) -> Result<(), Failure> {
        if self
            .cursor
            .is_some_and(|(_, recorded)| recorded < now_s() - CURSOR_LIFETIME_S)
        {
            self.cursor = None;
            self.bootstrap = true;
        }
        let offset = self
            .cursor
            .map(|(id, _)| id + 1)
            .or(self.bootstrap.then_some(-i64::from(UPDATE_BATCH)));
        let bot = self.bot.clone();
        let mut updates = blocking(move || bot.get_updates(offset))
            .await
            .map_err(Failure::Api)?;
        self.bootstrap = false;
        updates.sort_by_key(|update| update.id);
        for update in updates {
            if *stop.borrow() {
                break;
            }
            let now = now_s();
            if !self
                .acknowledge(update.id, now)
                .await
                .map_err(|_| Failure::Store)?
            {
                continue;
            }
            if let Some((chat_id, command)) = command(&self.config, &update, now)
                && self.channel_is_current().await
            {
                self.respond(chat_id, command, stop).await;
            }
        }
        Ok(())
    }

    async fn acknowledge(&mut self, id: i64, now: i64) -> Result<bool, bosun_store::Error> {
        if self.cursor.is_some_and(|(last, _)| id <= last) {
            return Ok(false);
        }
        // Mutant (`mutant_night_tg_replays_updates`): the acknowledgement stays in memory.
        let claimed = bosun_mutant::mutant!("mutant_night_tg_replays_updates")
            || self
                .writer
                .acknowledge_telegram_update(self.bot_id, id, now, now - CURSOR_LIFETIME_S)
                .await?;
        self.cursor = Some((id, now));
        Ok(claimed)
    }

    async fn channel_is_current(&self) -> bool {
        if channel(&self.queries.reader, &self.config.channel)
            .await
            .is_ok_and(|row| row.is_some_and(|row| row.secret_entry == self.entry))
        {
            return true;
        }
        crate::log::log!(
            "{}: channel changed or unavailable; restart to resume",
            self.log
        );
        false
    }

    async fn respond(
        &mut self,
        chat_id: i64,
        command: Inbound<'_>,
        stop: &mut watch::Receiver<bool>,
    ) {
        let reply = match command {
            Inbound::Query(query) => tokio::time::timeout(
                QUERY_TIMEOUT,
                self.queries.answer(query, self.drafts.is_some()),
            )
            .await
            .unwrap_or_else(|_| Reply::Text(query.unavailable().to_owned())),
            Inbound::Draft(request, sender) => Reply::Text(match &mut self.drafts {
                Some(drafts) => drafts.answer(request, sender).await,
                None => draft::UNAVAILABLE.to_owned(),
            }),
        };
        // Only an explicit 429 is safe to retry. A transport failure can hide a delivery.
        for attempt in 0..2 {
            if *stop.borrow() || !self.channel_is_current().await {
                return;
            }
            let bot = self.bot.clone();
            let reply = reply.clone();
            let Err(error) = blocking(move || reply.send(&bot, chat_id)).await else {
                return;
            };
            if let BotError::RateLimited(_) = error {
                if wait(wait_after(error, INITIAL_BACKOFF), stop).await {
                    return;
                }
                if attempt == 0 {
                    continue;
                }
            }
            crate::log::log!(
                "{}: command reply failed ({error:?}); update recorded",
                self.log
            );
            break;
        }
    }

    fn report_poll_error(&self, error: BotError) {
        match error {
            BotError::Conflict => crate::log::log!(
                "{}: getUpdates conflict (409): a webhook or another poller is active",
                self.log
            ),
            _ => crate::log::log!("{}: getUpdates failed ({error:?})", self.log),
        }
    }
}

#[derive(Clone, Copy)]
enum Failure {
    Api(BotError),
    Store,
}

fn now_s() -> i64 {
    crate::overview::now_ms() / 1_000
}

fn wait_after(error: BotError, fallback: Duration) -> Duration {
    match error {
        BotError::RateLimited(Some(delay)) => delay.max(Duration::from_secs(1)),
        _ => fallback,
    }
}

async fn wait(delay: Duration, stop: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        () = tokio::time::sleep(delay) => *stop.borrow(),
        _ = stop.changed() => true,
    }
}

#[derive(Clone, Copy)]
enum Command {
    Help,
    Queue,
    Status,
    Tokens,
    Chart(chart::Range),
    ChartHelp,
}

impl Command {
    fn unavailable(self) -> &'static str {
        match self {
            Self::Help | Self::ChartHelp => "Commands unavailable.",
            Self::Queue => "Queue unavailable.",
            Self::Status => "Status unavailable.",
            Self::Tokens | Self::Chart(_) => "Usage unavailable.",
        }
    }
}

enum Inbound<'a> {
    Query(Command),
    Draft(draft::Request<'a>, i64),
}

#[derive(Clone)]
enum Reply {
    Text(String),
    Chart { caption: String, webp: Arc<[u8]> },
}

impl Reply {
    fn send(&self, bot: &Telegram, chat_id: i64) -> Result<(), BotError> {
        match self {
            Self::Text(text) => bot.reply(chat_id, text),
            Self::Chart { caption, webp } => bot.reply_chart(chat_id, caption, webp),
        }
    }
}

fn command<'a>(config: &TelegramBot, update: &'a Update, now: i64) -> Option<(i64, Inbound<'a>)> {
    let message = update.message.as_ref()?;
    // Mutant (`mutant_night_tg_accepts_foreign_sender`): the private chat is enough.
    let ignore_sender = bosun_mutant::mutant!("mutant_night_tg_accepts_foreign_sender");
    let allowed = match &config.access {
        TelegramAccess::Users(ids) => {
            ids.contains(&message.chat_id)
                && (ignore_sender || message.sender_id == message.chat_id)
        }
        TelegramAccess::Legacy { chat_id, sender_id } => {
            message.chat_id == *chat_id && (ignore_sender || message.sender_id == *sender_id)
        }
    };
    if !message.private
        || !allowed
        || !(now - MAX_AGE_S..=now + CLOCK_SKEW_S).contains(&message.date)
    {
        return None;
    }
    if config.draft_enabled
        && let Some(request) = draft::Request::parse(&message.text)
    {
        return Some((message.chat_id, Inbound::Draft(request, message.sender_id)));
    }
    let mut words = message.text.split_whitespace();
    let query = match (words.next()?, words.next(), words.next()) {
        ("/help", None, None) => Command::Help,
        ("/queue", None, None) => Command::Queue,
        ("/status", None, None) => Command::Status,
        ("/tokens", None, None) => Command::Tokens,
        ("/chart", Some("1h"), None) => Command::Chart(chart::Range::Hour),
        ("/chart", Some("24h"), None) => Command::Chart(chart::Range::Day),
        ("/chart", _, _) => Command::ChartHelp,
        _ => return None,
    };
    Some((message.chat_id, Inbound::Query(query)))
}

struct Queries {
    reader: Reader,
    repos: RepoSet,
    #[cfg(test)]
    count: Arc<std::sync::atomic::AtomicUsize>,
}

impl Queries {
    async fn answer(&self, query: Command, drafts_available: bool) -> Reply {
        #[cfg(test)]
        if !matches!(query, Command::Help | Command::ChartHelp) {
            self.count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let text = match query {
            Command::Queue => self.queue().await,
            Command::Status => self.status().await,
            Command::Tokens => self.tokens().await,
            Command::Chart(range) => return chart::answer(&self.reader, range).await,
            Command::Help => {
                let mut help = "/help /queue /status /tokens\n/chart 1h or /chart 24h".to_owned();
                if drafts_available {
                    help.push_str("\n/draft <idea>\n/draft_confirm <code from preview>");
                }
                help
            }
            Command::ChartHelp => "Usage: /chart 1h or /chart 24h.".to_owned(),
        };
        Reply::Text(text)
    }

    async fn queue(&self) -> String {
        let snapshot = self.repos.snapshot();
        let mut text = format!("Queue: {} repositories", snapshot.list.len());
        for (name, _) in snapshot.list.iter().take(REPORT_REPOS) {
            let board = snapshot
                .boards
                .get(name)
                .and_then(|board| board.as_ref().ok());
            let cards = match board {
                Some(board) => {
                    let queue = board.queue.clone();
                    blocking(move || queue.poll(None)).await.ok()
                }
                None => None,
            };
            let Some(cards) = cards else {
                let _ = write!(text, "\n{name}: unavailable");
                continue;
            };
            let _ = write!(text, "\n{name}:");
            for column in bosun_queue::Column::ALL {
                let count = cards
                    .cards
                    .iter()
                    .filter(|card| card.column == column)
                    .count();
                let _ = write!(text, " {column} {count}");
            }
        }
        if snapshot.list.len() > REPORT_REPOS {
            let _ = write!(
                text,
                "\n{} more repositories",
                snapshot.list.len() - REPORT_REPOS
            );
        }
        text
    }

    async fn status(&self) -> String {
        let Ok(counts) = self.reader.item_counts().await else {
            return Command::Status.unavailable().to_owned();
        };
        let total: u64 = counts.iter().map(|(_, count)| count).sum();
        let mut text = format!("Status: {total} recorded items");
        for (state, count) in counts {
            let _ = write!(text, "\n{state}: {count}");
        }
        text
    }

    async fn tokens(&self) -> String {
        let Ok(bill) = self.reader.bill(i64::MIN, i64::MAX).await else {
            return Command::Tokens.unavailable().to_owned();
        };
        if bill.messages == 0 {
            return "Usage unavailable (no recorded messages).".to_owned();
        }
        let t = bill.tokens;
        format!(
            "Recorded usage: {} messages\nInput: {}\nOutput: {}\nCache read: {}\n\
             Cache write (5m): {}\nCache write (1h): {}",
            bill.messages, t.input, t.output, t.cache_read, t.cache_write_5m, t.cache_write_1h,
        )
    }
}

#[cfg(test)]
mod tests;
