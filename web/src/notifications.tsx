import { createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { createBoardRead, type ReadScope } from "./board-read";
import { dateOf, ObservedTime, progressHash, type ObservedRepository } from "./progress";
import type { ChannelStatus, NotificationDeliveryHold, NotificationHistoryOutcome, NotificationRouteState, TelegramHealth, TelegramHealthError } from "./wire";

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

const EVENTS = [
  ["needs_you", "Needs you"],
  ["repo_batch_result", "Full batch outcome"],
  ["repo_paused", "Repository paused"],
  ["ready_drained", "Ready queue drained"],
  ["resource_unhealthy", "Resource unhealthy"],
  ["session_needs_you", "Interactive session needs you"],
  ["session_done", "Interactive session done"],
] as const;
const EVENT_LABEL = new Map<string, string>(EVENTS);

const HISTORY_OUTCOME: Record<NotificationHistoryOutcome, string> = {
  pending: "Pending",
  sent: "Sent",
  suppressed: "Suppressed",
};

const ROUTE_STATE: Record<NotificationRouteState, string> = {
  eligible: "Eligible",
  not_subscribed: "Disabled · Channel does not subscribe to this event",
  repo_opted_out: "Disabled · Post-batch verification is off for this repository",
  missing_credential: "Missing credential · Route matches",
};

const DELIVERY_HOLD: Record<NotificationDeliveryHold, string> = {
  paused: "Delivery paused by the daemon",
  pending_mark: "Waiting for the previous delivery to be recorded",
  service_backoff: "Destination requested a delay",
  minimum_gap: "Waiting for the channel’s minimum interval",
};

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
  const overview = createBoardRead(scope, "status.overview", () => params);
  const repositories = createMemo(() => overview.data()?.repos.map(({ repo }) => repo) ?? []);
  const [selectedRepo, setSelectedRepo] = createSignal("");
  const [event, setEvent] = createSignal("");
  const repo = createMemo(() => {
    const names = repositories();
    const preferred = props.observedRepo?.repo;
    return names.includes(selectedRepo()) ? selectedRepo()
      : preferred && names.includes(preferred) ? preferred : names[0] ?? "";
  });
  const routeParams = createMemo(() => ({ identity, repo: repo(), event: event() }));
  const routing = createBoardRead({ ...scope, visible: () => scope.visible() && !!repo() && !!event() },
    "notify.routing.preview", routeParams);
  const historyParams = createMemo(() => ({ identity, repo: repo() }));
  const history = createBoardRead({ ...scope, visible: () => scope.visible() && !!repo() },
    "notify.history", historyParams);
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
    overview.retry();
    routing.retry();
    history.retry();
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
      <div class="notification-filters">
        <Show when={overview.error()}>{(error) => <p class="read-error" role="alert">{error()}</p>}</Show>
        <Show when={repositories().length > 0} fallback={<>
          <Show when={overview.loading()}><p role="status">Loading repositories…</p></Show>
          <Show when={overview.data()}><p role="status">No repositories are served for this identity.</p></Show>
        </>}>
          <label>Repository
            <select value={repo()} onChange={(e) => setSelectedRepo(e.currentTarget.value)}>
              <For each={repositories()}>{(name) => <option value={name}>{name}</option>}</For>
            </select>
          </label>
        </Show>
      </div>
      <Show when={repo()}>
        <section class="progress-panel" aria-labelledby="notifications-history">
          <h2 id="notifications-history">Delivery history</h2>
          <ReadStatus read={history} online={online()} />
          <Show when={history.loading() && !history.data()}><p role="status">Loading delivery history…</p></Show>
          <Show when={history.data()}>{(view) => (
            <Show when={view().entries.length} fallback={<p role="status">No retained delivery history for this repository.</p>}>
              <ol class="notification-history" aria-label="Retained deliveries">
                <For each={view().entries}>{(entry) => (
                  <li class="notification-channel">
                    <strong>{EVENT_LABEL.get(entry.event) ?? "Notification"}</strong> · {HISTORY_OUTCOME[entry.outcome]}
                    <div><ObservedTime date={dateOf(entry.at_ms)} /></div>
                    <Show when={dateOf(entry.retry_at_ms)}>{(retry) => (
                      <div>Retry from <ObservedTime date={retry()} /></div>
                    )}</Show>
                    <Show when={entry.reference}>{(reference) => {
                      const ref = reference();
                      return ref.type === "card" ? <div>Card #{ref.card}</div> : <div>Commit <code>{ref.sha}</code></div>;
                    }}</Show>
                  </li>
                )}</For>
              </ol>
            </Show>
          )}</Show>
        </section>
      </Show>
      <section class="progress-panel" aria-labelledby="notifications-routing">
        <h2 id="notifications-routing">Routing preview</h2>
        <Show when={repo()}>
          <div class="notification-filters">
            <label>Event
              <select value={event()} onChange={(e) => setEvent(e.currentTarget.value)}>
                <option value="">Select an event</option>
                <For each={EVENTS}>{([value, label]) => <option value={value}>{label}</option>}</For>
              </select>
            </label>
          </div>
          <p>Matching routes allow queueing. Delivery depends on the destination and current conditions.</p>
          <ReadStatus read={routing} online={online()} />
          <Show when={routing.loading() && !routing.data()}><p role="status">Loading routing preview…</p></Show>
          <Show when={routing.data()}>{(preview) => (
            <Show when={preview().channels.length} fallback={<p role="status">No outbound channels configured.</p>}>
              <ul class="notification-routes" aria-label="Channel routes">
                <For each={preview().channels}>{(channel) => (
                  <li class="notification-channel">
                    <strong>{channel.name}</strong> · {channel.kind}
                    <div>{ROUTE_STATE[channel.state]}</div>
                    <Show when={channel.hold}>{(hold) => <div>Hold · {DELIVERY_HOLD[hold()]}</div>}</Show>
                  </li>
                )}</For>
              </ul>
            </Show>
          )}</Show>
        </Show>
      </section>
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
          <a href={progressHash(repo() || props.observedRepo?.repo)} onClick={props.followRoute}>Open Progress</a>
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
