//! Runtime-only status of a served identity's Telegram command worker.

use std::fmt;
use std::sync::Arc;

use bosun_api::{
    TelegramHealth, TelegramHealthError as Error, TelegramWorkerState as Worker, method,
};
use bosun_notify::telegram::BotError;
use bosun_store::Reader;
use serde_json::Value;
use tokio::sync::watch;

use crate::api;
use crate::state::State;

pub(super) struct ChannelBinding {
    pub(super) name: String,
    pub(super) entry: String,
}

impl ChannelBinding {
    pub(super) async fn is_current(&self, reader: &Reader) -> bool {
        super::channel(reader, &self.name)
            .await
            .is_ok_and(|row| row.is_some_and(|row| row.secret_entry == self.entry))
    }
}

#[derive(Clone, Default)]
struct Snapshot {
    status: TelegramHealth,
    channel: Option<Arc<ChannelBinding>>,
}

#[derive(Clone, Default)]
pub(crate) struct Health(watch::Sender<Snapshot>);

impl fmt::Debug for Health {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.borrow().status.fmt(f)
    }
}

impl Health {
    pub(super) fn starting(&self, channel: Arc<ChannelBinding>) {
        self.0.send_modify(|snapshot| {
            snapshot.channel = Some(channel);
            snapshot.status.state = Worker::Starting;
        });
    }

    pub(super) fn startup_failed(&self) {
        self.0.send_modify(|snapshot| {
            // A second local launch may fail to acquire the lock of an active worker.
            if snapshot.channel.is_none() {
                snapshot.status.state = Worker::Unavailable;
                snapshot.status.last_error = Some(Error::Startup);
            }
        });
    }

    pub(super) fn channel_unavailable(&self) {
        self.update(channel_unavailable);
    }

    pub(super) fn stopped(&self) {
        self.update(|status| status.state = Worker::Unavailable);
    }

    pub(super) fn polled(&self) {
        self.update(|status| {
            status.state = Worker::Healthy;
            status.last_poll_ok_ms = Some(crate::overview::now_ms());
        });
    }

    pub(super) fn backed_off(&self, failure: super::Failure) {
        let error = match failure {
            super::Failure::Api(error) => category(error),
            super::Failure::Store => Error::Inbox,
        };
        self.update(|status| {
            status.state = Worker::Backoff;
            record_error(status, error);
        });
    }

    pub(super) fn ready(&self) {
        self.update(|status| {
            if status.state == Worker::Backoff {
                status.state = Worker::Healthy;
            }
        });
    }

    pub(super) fn called(&self, reply: bool, error: Option<BotError>) {
        self.update(|status| {
            if let Some(error) = error {
                let error = category(error);
                record_error(status, error);
                if error == Error::RateLimited {
                    status.state = Worker::Backoff;
                }
                if reply {
                    status.reply_failures = status.reply_failures.saturating_add(1);
                }
            } else if reply {
                status.reply_successes = status.reply_successes.saturating_add(1);
                status.last_reply_ok_ms = Some(crate::overview::now_ms());
            }
        });
    }

    fn update(&self, f: impl FnOnce(&mut TelegramHealth)) {
        self.0.send_modify(|snapshot| f(&mut snapshot.status));
    }
}

fn category(error: BotError) -> Error {
    match error {
        BotError::Conflict => Error::Conflict,
        BotError::RateLimited(_) => Error::RateLimited,
        BotError::Rejected(_) | BotError::PhotoFormatRejected => Error::Rejected,
        BotError::Unavailable | BotError::PhotoPreparation => Error::Unavailable,
    }
}

fn record_error(status: &mut TelegramHealth, error: Error) {
    status.last_error = Some(error);
    if error == Error::RateLimited {
        status.rate_limits = status.rate_limits.saturating_add(1);
    }
}

fn channel_unavailable(status: &mut TelegramHealth) {
    status.state = Worker::Unavailable;
    status.last_error = Some(Error::ChannelUnavailable);
}

pub(crate) async fn project(
    state: &State,
    params: Value,
) -> Result<Value, bosun_api::rpc::ErrorObject> {
    let params = api::params::<method::NotifyTelegramHealth>(params)?;
    let served = state.identity(&params.identity)?;
    let Snapshot {
        mut status,
        channel,
    } = served.telegram_health.0.borrow().clone();
    status.daemon_started_ms = state.started_ms;
    // A channel can disappear while the worker is in a long poll or waiting to retry.
    if let Some(channel) = &channel
        && !channel.is_current(served.store.reader()).await
    {
        channel_unavailable(&mut status);
    }
    let mut result = api::result(&status)?;
    // Mutant (`mutant_follow_tg_health_leaks_channel`): include the configured channel name.
    if bosun_mutant::mutant!("mutant_follow_tg_health_leaks_channel")
        && let Some(channel) = channel
    {
        result["channel"] = Value::String(channel.name.clone());
    }
    Ok(result)
}
