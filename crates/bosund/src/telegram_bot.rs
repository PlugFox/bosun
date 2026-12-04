//! Opt-in Telegram commands for one identity. The worker has the bot's notification
//! credential, a durable inbox, typed queries, and an optional draft approval path.
//! It never enters RPC dispatch.

use std::fmt::Write as _;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bosun_config::{TelegramAccess, TelegramBot, TelegramDraftPlanner};
use bosun_notify::telegram::{self, BotError, IncomingCallback, Telegram, UPDATE_BATCH, Update};
use bosun_store::{ChannelRow, Reader, Writer};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::executor::blocking;
use crate::repo_set::RepoSet;
use crate::state::{LiveConfig, Served, State};

mod batch;
mod chart;
mod delivery_report;
mod draft;
mod health;
mod menu;
mod report;

use health::ChannelBinding;
pub(crate) use health::{Health, project as health_rpc};

/// Telegram keeps queued updates for at most 24h and may reassign IDs after a week of idle.
const CURSOR_LIFETIME_S: i64 = 48 * 60 * 60;
const MAX_AGE_S: i64 = 5 * 60;
const CLOCK_SKEW_S: i64 = 30;
const POLL_GAP: Duration = Duration::from_millis(250);
const INITIAL_BACKOFF: Duration = Duration::from_secs(5);
const MAX_BACKOFF: Duration = Duration::from_mins(1);
const QUERY_TIMEOUT: Duration = Duration::from_secs(10);
const HELP: &str = "/help /status /tokens\n/chart 1h|24h|7d [repo]\n\
                    /delivery 7d|30d [repo]\n/card C-ID [repo]\n/attention [repo]\n\
                    /queue [repo]\n/batch [repo]\n/menu [repo]";
const CHART_HELP: &str =
    "Usage: /chart 1h, /chart 24h or /chart 7d. Add an optional repository name.";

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
        |row, secret| {
            #[cfg(feature = "synthetic-smoke")]
            if let Some(port) = crate::synthetic_smoke::port() {
                return Telegram::loopback_for_test(port, &row.params, Some(secret));
            }
            Telegram::new(&row.params, Some(secret))
        },
        None,
        menu::Menus::default(),
    )
    .await
}

async fn launch(
    state: &State,
    config: Option<&TelegramBot>,
    lock_dir: &Path,
    client: impl FnOnce(&ChannelRow, &str) -> Result<Telegram, String>,
    planner: Option<Box<dyn draft::Planner>>,
    menus: menu::Menus,
) -> Option<Running> {
    let config = config?;
    let Some(served) = state.identities.get(&config.identity) else {
        crate::log::log!("bosund: Telegram inbound: identity unavailable");
        return None;
    };
    let log = format!("bosund: Telegram inbound {}", config.identity);
    let result = async {
        let (binding, bot) = connect(served, config, client).await?;
        let bot_id = bot
            .bot_id()
            .ok_or("the bot token needs a positive numeric bot ID")?;
        let lock = lock_bot(lock_dir, bot_id)?;
        let reader = served.store.reader().clone();
        // Mutant (`mutant_follow_tg_query_ignores_scope`): board reports read another identity's store.
        let board_reader = if bosun_mutant::mutant!("mutant_follow_tg_query_ignores_scope") {
            state
                .identities
                .iter()
                .find(|(name, _)| *name != &config.identity)
                .map_or_else(|| reader.clone(), |(_, other)| other.store.reader().clone())
        } else {
            reader.clone()
        };
        let cursor = reader
            .telegram_cursor(bot_id)
            .await
            .map_err(|_| "cannot read the inbox")?;
        let health = served.telegram_health.clone();
        let binding = Arc::new(binding);
        health.starting(binding.clone());
        let worker = Poller {
            config: config.clone(),
            log: log.clone(),
            bot: Arc::new(bot),
            bot_id,
            binding,
            health,
            cursor,
            bootstrap: cursor.is_none(),
            writer: served.store.writer().clone(),
            menus,
            drafts: config.draft_enabled.then(|| {
                let planner = match config.draft_planner {
                    TelegramDraftPlanner::Disabled => None,
                    TelegramDraftPlanner::Fake => Some(planner.unwrap_or_else(draft::fake)),
                };
                draft::Drafts::new(
                    planner,
                    reader.clone(),
                    served.store.writer().clone(),
                    served.repos.clone(),
                    config.draft_include_titles,
                )
            }),
            queries: Queries {
                reader,
                repos: served.repos.clone(),
                config: served.live_config(),
                board: report::BoardReports::new(
                    board_reader,
                    served.repos.clone(),
                    config.report_include_titles,
                ),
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
            served.telegram_health.startup_failed();
            crate::log::log!("{log}: {error}");
            None
        }
    }
}

async fn connect(
    served: &Served,
    config: &TelegramBot,
    client: impl FnOnce(&ChannelRow, &str) -> Result<Telegram, String>,
) -> Result<(ChannelBinding, Telegram), &'static str> {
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
    Ok((
        ChannelBinding {
            name: row.name,
            entry: row.secret_entry,
        },
        bot,
    ))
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
    binding: Arc<ChannelBinding>,
    health: Health,
    /// ID and Unix seconds. The next poll sends the ID plus one.
    cursor: Option<(i64, i64)>,
    bootstrap: bool,
    writer: Writer,
    drafts: Option<draft::Drafts>,
    menus: menu::Menus,
    queries: Queries,
}

impl Poller {
    async fn run(mut self, mut stop: watch::Receiver<bool>) {
        let mut backoff = INITIAL_BACKOFF;
        while !*stop.borrow() && self.channel_is_current().await {
            let result = self.poll(&mut stop).await;
            let delay = match result {
                Ok(()) => {
                    self.health.ready();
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
            if let Err(failure) = result {
                self.health.backed_off(failure);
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
        self.health.polled();
        self.bootstrap = false;
        updates.sort_by_key(|update| update.id);
        for update in updates {
            if *stop.borrow() {
                break;
            }
            let now = now_s();
            if !self
                .acknowledge(&update, now)
                .await
                .map_err(|_| Failure::Store)?
            {
                continue;
            }
            if let Some(callback) = &update.callback {
                self.respond_callback(callback, stop).await;
            } else if let Some((chat_id, command)) = command(&self.config, &update, now)
                && self.channel_is_current().await
            {
                self.respond(chat_id, command, stop).await;
            }
        }
        Ok(())
    }

    async fn acknowledge(&mut self, update: &Update, now: i64) -> Result<bool, bosun_store::Error> {
        let id = update.id;
        if self.cursor.is_some_and(|(last, _)| id <= last) {
            return Ok(false);
        }
        // Mutant (`mutant_night_tg_replays_updates`): the acknowledgement stays in memory.
        // Mutant (`mutant_follow_tg_menu_replays_update`): callback claims stay in memory only.
        let claimed = bosun_mutant::mutant!("mutant_night_tg_replays_updates")
            || (update.callback.is_some()
                && bosun_mutant::mutant!("mutant_follow_tg_menu_replays_update"))
            || self
                .writer
                .acknowledge_telegram_update(self.bot_id, id, now, now - CURSOR_LIFETIME_S)
                .await?;
        self.cursor = Some((id, now));
        // Mutant (`mutant_follow_tg_health_counts_ack_as_send`): claim delivery at inbox acknowledgement.
        if claimed && bosun_mutant::mutant!("mutant_follow_tg_health_counts_ack_as_send") {
            self.health.called(true, None);
        }
        Ok(claimed)
    }

    async fn channel_is_current(&self) -> bool {
        if self.binding.is_current(&self.queries.reader).await {
            return true;
        }
        self.health.channel_unavailable();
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
            Inbound::Query(query) => self.query(query, report::Pagination::Text).await,
            Inbound::Menu(owner, repo) => {
                self.open_menu(owner, repo, stop).await;
                return;
            }
            Inbound::Draft(request, owner) => Reply::Text(match &mut self.drafts {
                Some(drafts) => drafts.answer(request, owner).await,
                None => draft::UNAVAILABLE.to_owned(),
            }),
        };
        self.send_reply(chat_id, reply, stop).await;
    }

    async fn send_reply(&self, chat_id: i64, reply: Reply, stop: &mut watch::Receiver<bool>) {
        let fallback = match &reply {
            Reply::Chart { caption, .. } => Some(caption.clone()),
            _ => None,
        };
        let result = self
            .call_bot(stop, Operation::Reply("command reply"), move |bot| {
                reply.send(bot, chat_id)
            })
            .await;
        if matches!(
            result,
            Err(BotError::PhotoFormatRejected | BotError::PhotoPreparation)
        ) && let Some(summary) = fallback
        {
            let _ = self
                .call_bot(stop, Operation::Reply("chart summary"), move |bot| {
                    bot.reply(chat_id, &summary)
                })
                .await;
        }
    }

    async fn query(&self, command: Command<'_>, paging: report::Pagination) -> Reply {
        tokio::time::timeout(
            QUERY_TIMEOUT,
            self.queries.answer(command, self.drafts.is_some(), paging),
        )
        .await
        .unwrap_or_else(|_| Reply::Text(command.unavailable().to_owned()))
    }

    async fn open_menu(
        &mut self,
        owner: menu::Owner,
        repo: Option<&str>,
        stop: &mut watch::Receiver<bool>,
    ) {
        let Ok(keyboard) = menu::Keyboard::new() else {
            return;
        };
        let outgoing = keyboard.clone();
        if let Ok(message_id) = self
            .call_bot(stop, Operation::Reply("menu reply"), move |bot| {
                bot.send_menu(owner.chat_id, "Choose a report.", &outgoing.markup(None))
            })
            .await
        {
            self.menus.insert(owner, message_id, keyboard, repo);
        }
    }

    async fn respond_callback(
        &mut self,
        callback: &IncomingCallback,
        stop: &mut watch::Receiver<bool>,
    ) {
        let Some(message) = &callback.message else {
            return;
        };
        let owner = menu::Owner {
            chat_id: message.chat_id,
            sender_id: callback.sender_id,
        };
        if !message.private || !allowed(&self.config, owner) {
            return;
        }
        let request = self.menus.admit(owner, callback);
        let notice = request.is_none().then_some(menu::DISMISSED);
        let id = callback.id.clone();
        // Mutant (`mutant_follow_tg_menu_skips_callback_ack`): leave Telegram's spinner running.
        if !bosun_mutant::mutant!("mutant_follow_tg_menu_skips_callback_ack")
            && self
                .call_bot(stop, Operation::CallbackAcknowledgement, move |bot| {
                    bot.answer_callback(&id, notice)
                })
                .await
                .is_err()
        {
            return;
        }
        let (Some((index, view, after)), Some(message_id)) = (request, message.message_id) else {
            return;
        };
        self.menus.record_tap(owner);
        let repo = self.menus.entry(index).repo.clone();
        let reply = self
            .query(
                view.command(repo.as_deref()),
                report::Pagination::Menu(after),
            )
            .await;
        let (text, page) = match (view, reply) {
            (menu::View::Delivery(_), reply) | (_, reply @ Reply::Chart { .. }) => {
                self.send_reply(owner.chat_id, reply, stop).await;
                return;
            }
            (_, Reply::Report(report)) => (report.text, report.page),
            (_, Reply::Text(text)) => (text, report::Page::default()),
        };
        let selected = Some(menu::Selection { view, page });
        let keyboard = self.menus.entry(index).keyboard.clone();
        if self
            .call_bot(stop, Operation::Reply("menu edit"), move |bot| {
                bot.edit_menu(owner.chat_id, message_id, &text, &keyboard.markup(selected))
            })
            .await
            .is_ok()
        {
            self.menus.entry(index).selected = selected;
        }
    }

    async fn call_bot<T: Send + 'static>(
        &self,
        stop: &mut watch::Receiver<bool>,
        operation: Operation,
        call: impl FnOnce(&Telegram) -> Result<T, BotError> + Clone + Send + 'static,
    ) -> Result<T, BotError> {
        // Only an explicit 429 is safe to retry. A transport failure can hide a delivery.
        let mut can_retry = true;
        loop {
            if *stop.borrow() || !self.channel_is_current().await {
                return Err(BotError::Unavailable);
            }
            let bot = self.bot.clone();
            let call = call.clone();
            let result = blocking(move || call(&bot)).await;
            self.health.called(
                matches!(operation, Operation::Reply(_)),
                result.as_ref().err().copied(),
            );
            let error = match result {
                Ok(result) => return Ok(result),
                Err(error) => error,
            };
            if let BotError::RateLimited(_) = error {
                if wait(wait_after(error, INITIAL_BACKOFF), stop).await {
                    return Err(error);
                }
                if can_retry {
                    can_retry = false;
                    continue;
                }
            }
            crate::log::log!(
                "{}: {} failed ({error:?}); update recorded",
                self.log,
                operation.name()
            );
            return Err(error);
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

impl Drop for Poller {
    fn drop(&mut self) {
        self.health.stopped();
    }
}

enum Operation {
    Reply(&'static str),
    CallbackAcknowledgement,
}

impl Operation {
    fn name(&self) -> &'static str {
        match self {
            Self::Reply(name) => name,
            Self::CallbackAcknowledgement => "callback acknowledgement",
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

fn random_hex() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)?;
    let mut code = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(code, "{byte:02x}");
    }
    Ok(code)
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
enum Command<'a> {
    Help,
    Board(report::Command<'a>),
    Status,
    Tokens,
    Chart(chart::Range, Option<&'a str>),
    ChartHelp,
    Delivery(delivery_report::Window, Option<&'a str>),
    DeliveryHelp,
    Batch(Option<&'a str>),
    BatchHelp,
}

impl Command<'_> {
    fn unavailable(self) -> &'static str {
        match self {
            Self::Help | Self::ChartHelp | Self::BatchHelp | Self::DeliveryHelp => {
                "Commands unavailable."
            }
            Self::Board(query) => query.unavailable(),
            Self::Status => "Status unavailable.",
            Self::Chart(chart::Range::Week, _) => "Delivery unavailable.",
            Self::Tokens | Self::Chart(..) => "Usage unavailable.",
            Self::Delivery(..) => delivery_report::UNAVAILABLE,
            Self::Batch(_) => batch::UNAVAILABLE,
        }
    }
}

enum Inbound<'a> {
    Query(Command<'a>),
    Menu(menu::Owner, Option<&'a str>),
    Draft(draft::Request<'a>, menu::Owner),
}

#[derive(Clone)]
enum Reply {
    Text(String),
    Report(report::Report),
    Chart { caption: String, webp: Arc<[u8]> },
}

impl Reply {
    fn send(&self, bot: &Telegram, chat_id: i64) -> Result<(), BotError> {
        match self {
            Self::Text(text) => bot.reply(chat_id, text),
            Self::Report(report) => bot.reply(chat_id, &report.text),
            Self::Chart { caption, webp } => bot.reply_chart(chat_id, caption, webp),
        }
    }
}

fn allowed(config: &TelegramBot, owner: menu::Owner) -> bool {
    // Mutant (`mutant_night_tg_accepts_foreign_sender`): the private chat is enough.
    let ignore_sender = bosun_mutant::mutant!("mutant_night_tg_accepts_foreign_sender");
    match &config.access {
        TelegramAccess::Users(ids) => {
            ids.contains(&owner.chat_id) && (ignore_sender || owner.sender_id == owner.chat_id)
        }
        TelegramAccess::Legacy { chat_id, sender_id } => {
            owner.chat_id == *chat_id && (ignore_sender || owner.sender_id == *sender_id)
        }
    }
}

fn command<'a>(config: &TelegramBot, update: &'a Update, now: i64) -> Option<(i64, Inbound<'a>)> {
    let message = update.message.as_ref()?;
    let owner = menu::Owner {
        chat_id: message.chat_id,
        sender_id: message.sender_id,
    };
    if !message.private
        || !allowed(config, owner)
        || !(now - MAX_AGE_S..=now + CLOCK_SKEW_S).contains(&message.date)
    {
        return None;
    }
    if config.draft_enabled
        && let Some(request) = draft::Request::parse(&message.text)
    {
        return Some((message.chat_id, Inbound::Draft(request, owner)));
    }
    let mut words = message.text.split_whitespace();
    let query = match (words.next()?, words.next(), words.next()) {
        ("/help", None, None) => Command::Help,
        ("/menu", repo, None) => return Some((message.chat_id, Inbound::Menu(owner, repo))),
        ("/status", None, None) => Command::Status,
        ("/tokens", None, None) => Command::Tokens,
        ("/chart", Some(range), repo) if words.next().is_none() => match range {
            "1h" => Command::Chart(chart::Range::Hour, repo),
            "24h" => Command::Chart(chart::Range::Day, repo),
            "7d" => Command::Chart(chart::Range::Week, repo),
            _ => Command::ChartHelp,
        },
        ("/chart", _, _) => Command::ChartHelp,
        ("/delivery", Some(window), repo) if words.next().is_none() => match window {
            "7d" => Command::Delivery(delivery_report::Window::Week, repo),
            "30d" => Command::Delivery(delivery_report::Window::ThirtyDays, repo),
            _ => Command::DeliveryHelp,
        },
        ("/delivery", _, _) => Command::DeliveryHelp,
        ("/batch", repo, None) => Command::Batch(repo),
        ("/batch", _, _) => Command::BatchHelp,
        (name, first, second) => Command::Board(report::Command::parse(
            name,
            first,
            second,
            words.next().is_some(),
        )?),
    };
    Some((message.chat_id, Inbound::Query(query)))
}

struct Queries {
    reader: Reader,
    repos: RepoSet,
    config: LiveConfig,
    board: report::BoardReports,
    #[cfg(test)]
    count: Arc<std::sync::atomic::AtomicUsize>,
}

impl Queries {
    async fn answer(
        &self,
        query: Command<'_>,
        drafts_available: bool,
        paging: report::Pagination,
    ) -> Reply {
        #[cfg(test)]
        if !matches!(
            query,
            Command::Help
                | Command::ChartHelp
                | Command::DeliveryHelp
                | Command::BatchHelp
                | Command::Board(report::Command::Usage(_))
        ) {
            self.count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let text = match query {
            Command::Board(query) => return Reply::Report(self.board.answer(query, paging).await),
            Command::Status => self.status().await,
            Command::Tokens => self.tokens().await,
            Command::Chart(range, name) => {
                let snapshot = self.repos.snapshot();
                let repo = if let Some(name) = name {
                    let Some((_, repo)) = snapshot.list.iter().find(|(n, _)| n == name) else {
                        return Reply::Text(
                            "Unknown repository. Use its exact configured name.".to_owned(),
                        );
                    };
                    Some((name, repo.key.as_str()))
                } else {
                    None
                };
                return chart::answer(&self.reader, range, repo).await;
            }
            Command::Help => {
                let mut help = HELP.to_owned();
                if drafts_available {
                    help.push_str(draft::HELP);
                }
                help
            }
            Command::ChartHelp => CHART_HELP.to_owned(),
            Command::Delivery(window, repo) => {
                return delivery_report::answer(
                    &self.reader,
                    &self.repos.snapshot(),
                    window,
                    repo,
                    crate::overview::now_ms().saturating_add(1),
                )
                .await;
            }
            Command::DeliveryHelp => "Usage: /delivery 7d|30d [repo].".to_owned(),
            Command::Batch(repo) => {
                batch::answer(
                    &self.reader,
                    &self.config.snapshot(),
                    &self.repos.snapshot(),
                    repo,
                )
                .await
            }
            Command::BatchHelp => "Usage: /batch [repo].".to_owned(),
        };
        Reply::Text(text)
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
        report::append_limits(&mut text, &self.reader, crate::overview::now_ms()).await;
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
