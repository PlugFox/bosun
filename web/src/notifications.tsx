import { createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { createBoardRead, type ReadScope } from "./board-read";
import { dateOf, ObservedTime, progressHash, type ObservedRepository } from "./progress";
import type { ChannelStatus, TelegramHealth, TelegramHealthError } from "./wire";

const TEST_MUTANT = import.meta.env.MODE === "test" ? import.meta.env.VITE_BOSUN_WEB_MUTANT : undefined;

const WORKER_STATE = {
  disabled: "Disabled",
  unavailable: "Blocked",
  starting: "Awaiting first poll",
  backoff: "Retrying",
  healthy: "Polling healthy",
};

const TELEGRAM_HINT: Record<TelegramHealthError, string> = {
  startup: "The worker could not start. Check the Telegram channel and worker configuration.",
  channel_unavailable: "The configured Telegram channel is no longer available.",
  inbox: "The worker could not record an inbound update.",
  conflict: "Polling conflict. Another poller or a webhook may be using this bot.",
  rate_limited: "Telegram requested a delay before the next attempt.",
  rejected: "Telegram rejected a request.",
  unavailable: "The worker could not reach Telegram.",
};

const DELIVERY_HINT = new Map([
  ["rate_limited", "The destination rate-limited delivery."],
  ["transient", "Delivery encountered a temporary failure."],
  ["expired", "A notice expired before delivery."],
  ["terminal", "A notice was dropped after a permanent delivery failure."],
]);

export function Notifications(props: Pick<ReadScope, "acceptToken" | "rejectToken" | "visible"> & {
  connection: { identity: string; token: string };
  disconnect: () => void;
  observedRepo?: ObservedRepository;
  followRoute: (event: MouseEvent & { currentTarget: HTMLAnchorElement }) => void;
}) {
  const { identity, token } = props.connection;
  const [online, setOnline] = createSignal(navigator.onLine);
  const updateOnline = () => setOnline(navigator.onLine);
  window.addEventListener("online", updateOnline);
  window.addEventListener("offline", updateOnline);
  onCleanup(() => {
    window.removeEventListener("online", updateOnline);
    window.removeEventListener("offline", updateOnline);
  });

  const scope: ReadScope = {
    token, visible: () => props.visible() && online(), revision: () => 0,
    acceptToken: props.acceptToken, rejectToken: props.rejectToken,
  };
  const params = { identity };
  const telegram = createBoardRead(scope, "notify.telegram.health", () => params);
  const outbound = createBoardRead(scope, "notify.channel.status", () => params);
  const channels = () => outbound.data()?.channels ?? [];
  const channelsByName = createMemo(() => new Map(channels().map((channel) => [channel.name, channel])));
  const totals = createMemo(() => channels().reduce((total, channel) => ({
    pending: total.pending + channel.pending, dropped: total.dropped + channel.dropped,
  }), { pending: 0, dropped: 0 }));
  const telegramHealth = () => {
    const observed = telegram.data();
    // Mutant (`mutant_follow_notify_inbound_equals_outbox`): count outbound notices as inbound replies.
    if (observed && TEST_MUTANT === "mutant_follow_notify_inbound_equals_outbox") {
      return { ...observed, reply_successes: channels().reduce((sent, channel) => sent + channel.sent, 0),
        reply_failures: totals().dropped };
    }
    return observed;
  };
  const telegramStatus = () => {
    const health = telegramHealth();
    return health ? telegramState(health) : telegram.loading() ? "Loading Telegram command health…" : "";
  };
  const outboundStatus = () => {
    if (!outbound.data()) return outbound.loading() ? "Loading outbound notifications…" : "";
    const count = channels().length;
    return count ? `${count} configured ${count === 1 ? "channel" : "channels"}`
      : "Disabled · No outbound channels configured";
  };
  const refresh = () => {
    telegram.retry();
    outbound.retry();
  };

  return (
    <div class="notifications-view">
      <div class="toolbar">
        <button type="button" onClick={refresh} disabled={!online()}>Refresh notifications</button>
        <span class="identity">Identity <strong>{identity}</strong></span>
        <button type="button" onClick={props.disconnect}>Change connection</button>
      </div>
      <Show when={!online()}><p class="read-error" role="alert">Connection is offline.</p></Show>
      <div class="notifications-grid">
        <section class="progress-panel" aria-labelledby="notifications-telegram">
          <h2 id="notifications-telegram">Telegram commands</h2>
          <ReadStatus read={telegram} online={online()} />
          <p class="notification-state" role="status">{telegramStatus()}</p>
          <Show when={telegramHealth()}>{(health) => (
            <TelegramDetails health={health()} />
          )}</Show>
        </section>
        <section class="progress-panel" aria-labelledby="notifications-outbound">
          <h2 id="notifications-outbound">Outbound delivery</h2>
          <ReadStatus read={outbound} online={online()} />
          <p class="notification-state" role="status">{outboundStatus()}</p>
          <Show when={outbound.data()}>
            <dl class="progress-facts">
              <dt>Pending notices</dt><dd>{totals().pending}</dd>
              <dt>Dropped notices</dt><dd>{totals().dropped}</dd>
            </dl>
            <For each={[...channelsByName().keys()]}>{(name) => (
              <Show when={channelsByName().get(name)}>{(channel) => (
                <ChannelDetails channel={channel()} />
              )}</Show>
            )}</For>
          </Show>
        </section>
      </div>
      <section class="progress-panel" aria-labelledby="notifications-repository">
        <h2 id="notifications-repository">Repository context</h2>
        <Show when={props.observedRepo}>{(repo) => (
          <dl class="progress-facts">
            <dt>Last state from Progress</dt>
            <dd>{repo().repo} · {repo().state === "working" ? "Working" : "Idle"}</dd>
            <dt>Observed on</dt><dd><ObservedTime date={dateOf(repo().at)} /></dd>
          </dl>
        )}</Show>
        <div class="toolbar">
          <a href="#repositories" onClick={props.followRoute}>Repository settings</a>
          <a href={progressHash(props.observedRepo?.repo)} onClick={props.followRoute}>Open Progress</a>
        </div>
      </section>
    </div>
  );
}

function ReadStatus(props: {
  read: { updatedAt: () => Date | undefined; error: () => string | undefined };
  online: boolean;
}) {
  return (
    <>
      <Show when={props.read.updatedAt()}>{(time) => (
        <p class="read-updated">
          {props.read.error() || !props.online ? "Stale · Last checked " : "Last checked "}
          <ObservedTime date={time()} />
        </p>
      )}</Show>
      <Show when={props.read.error()}>{(error) => <p class="read-error" role="alert">{error()}</p>}</Show>
    </>
  );
}

function telegramState(health: TelegramHealth) {
  if (health.state === "disabled") return WORKER_STATE.disabled;
  const state = health.state === "backoff" && health.last_error === "conflict"
    ? "Blocked · Polling conflict" : WORKER_STATE[health.state];
  return health.reply_failures > 0 ? `${state} · Reply failures observed` : state;
}

function TelegramDetails(props: { health: TelegramHealth }) {
  const health = () => props.health;
  const lastError = () => health().last_error;

  return (
    <Show when={health().state !== "disabled"}>
      <dl class="progress-facts">
        <dt>Last successful poll</dt><dd><ObservedTime date={dateOf(health().last_poll_ok_ms)} fallback="None observed" /></dd>
        <dt>Last successful reply</dt>
        <dd><ObservedTime date={dateOf(health().last_reply_ok_ms)}
          fallback={health().reply_failures ? "None observed" : "Awaiting first reply"} /></dd>
        <dt>Successful reply attempts</dt><dd>{health().reply_successes}</dd>
        <dt>Failed reply attempts</dt><dd>{health().reply_failures}</dd>
        <dt>Rate limits</dt><dd>{health().rate_limits}</dd>
        <dt>Observations since</dt><dd><ObservedTime date={dateOf(health().daemon_started_ms)} /></dd>
        <Show when={lastError()}>{(error) => (
          <><dt>Most recent error</dt><dd>{TELEGRAM_HINT[error()]}</dd></>
        )}</Show>
      </dl>
    </Show>
  );
}

function ChannelDetails(props: { channel: ChannelStatus }) {
  const channel = () => props.channel;
  const state = () => !channel().secret_present ? "Blocked · Missing credential"
    : channel().next_retry_at_ms != null && channel().pending > 0 ? "Retrying"
    : channel().pending > 0 ? "Pending"
    : channel().sent === 0 && channel().dropped === 0 ? "Awaiting first event" : "Idle";
  const lastFailure = () => DELIVERY_HINT.get(channel().last_failure ?? "");
  const oldest = () => channel().oldest_pending_age_ms;

  return (
    <details class="notification-channel">
      <summary><strong>{channel().name}</strong> · {state()}</summary>
      <dl class="progress-facts">
        <dt>Channel type</dt><dd>{channel().kind === "telegram" ? "Telegram" : channel().kind === "webhook" ? "Webhook" : "Other"}</dd>
        <dt>Pending</dt><dd>{channel().pending}</dd>
        <dt>Sent</dt><dd>{channel().sent}</dd>
        <dt>Dropped</dt><dd>{channel().dropped}</dd>
        <Show when={oldest() != null}>
          <dt>Oldest pending</dt><dd>{Math.floor(oldest()! / 1000).toLocaleString()} s</dd>
        </Show>
        <Show when={dateOf(channel().next_retry_at_ms)}>{(retry) => (
          <><dt>Next retry</dt><dd><ObservedTime date={retry()} /></dd></>
        )}</Show>
        <Show when={lastFailure()}>{(failure) => <><dt>Most recent failure</dt><dd>{failure()}</dd></>}</Show>
      </dl>
    </details>
  );
}
