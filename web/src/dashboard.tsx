import { createEffect, createMemo, createSignal, For, Show, type Accessor, type JSX } from "solid-js";
import { DeliveryTrends, formatEqv, ModelChart, usageEqv, UsageTrends } from "./analytics-charts";
import { createBoardRead, type ReadScope } from "./board-read";
import { scopeName, type AnalyticsRange, type FilterRoute, type ViewFilters } from "./routes";
import type { AccountLimit, CardPage, Overview, Pace, RepoOverview, ReportParams, TokenSums, UsageReport } from "./wire";
import "./dashboard.css";

type DashboardProps = Pick<ReadScope, "connection" | "visible" | "acceptToken" | "rejectToken"> & {
  disconnect: () => void;
  route: Accessor<FilterRoute | undefined>;
  updateFilters: (filters: ViewFilters, mode?: "push" | "replace") => void;
};

const RANGE_MS: Record<AnalyticsRange, number> = { "24h": 86_400_000, "7d": 604_800_000 };
const QUEUE_COLUMNS = [
  { label: "Ready", tone: "blue" },
  { label: "In progress", tone: "green" },
  { label: "Needs you", tone: "amber" },
] as const;
const TOKEN_PARTS = [
  { key: "input", label: "Uncached input", tone: "blue" },
  { key: "output", label: "Output", tone: "green" },
  { key: "cache_read", label: "Cache read", tone: "teal" },
  { key: "cache_write_5m", label: "Cache write (5m)", tone: "amber" },
  { key: "cache_write_1h", label: "Cache write (1h)", tone: "violet" },
] as const;
const compact = new Intl.NumberFormat("en", { notation: "compact", maximumFractionDigits: 1 });
const number = new Intl.NumberFormat("en", { maximumFractionDigits: 2 });

export function Dashboard(props: DashboardProps) {
  const { identity } = props.connection;
  const [revision, setRevision] = createSignal(0);
  const [removedRepo, setRemovedRepo] = createSignal<string>();
  let deliveryDetails!: HTMLDetailsElement;
  const scope: ReadScope = { ...props, revision };
  const repo = createMemo(() => props.route()?.repo);
  const range = createMemo(() => props.route()?.range ?? "24h");
  const provider = createMemo(() => props.route()?.provider);
  const identityParams = { identity };
  const pace = createBoardRead(scope, "tokens.pace", () => identityParams);
  const status = createBoardRead(scope, "status.overview", () => identityParams);
  const reportWindow = createMemo(() => {
    const duration = RANGE_MS[range()];
    const repository = repo();
    return () => {
      const to_ms = Date.now();
      return { identity, repo: repository, from_ms: to_ms - duration, to_ms };
    };
  });
  function removeMissingRepo(missing: string) {
    if (repo() !== missing) return;
    setRemovedRepo(missing);
    props.updateFilters({ repo: undefined }, "replace");
  }

  const usage = createBoardRead(scope, "tokens.usage", () => {
    const window = reportWindow();
    const selected = provider();
    return () => ({ ...window(), provider: selected });
  }, removeMissingRepo);
  const queue = QUEUE_COLUMNS.map((column) => ({
    ...column,
    read: createBoardRead(scope, "card.page", () => ({ identity, repo: repo(), column: column.label, limit: 1 })),
  }));
  const ready = queue[0].read;
  const queueError = () => queue.some(({ read }) => read.error());
  const [catalog, setCatalog] = createSignal({ repositories: [] as string[], providers: [] as string[] });
  createEffect(() => {
    const data = usage.data();
    if (!data) return;
    setCatalog({
      repositories: data.repositories,
      providers: [...(data.transcript_providers ?? []), ...(data.provider_rows ?? []).map((row) => row.provider)],
    });
  });
  const repositories = createMemo(() => choices(repo(), [
    ...catalog().repositories, ...(status.data()?.repos ?? []).map(({ repo }) => repo),
  ]));
  const providers = createMemo(() => choices(provider(), [
    ...catalog().providers, ...(status.data()?.accounts ?? []).map(({ provider }) => provider),
  ]));
  const scopedRepos = () => status.data()?.repos.filter((entry) => !repo() || entry.repo === repo()) ?? [];
  const waiting = () => scopedRepos().reduce((total, entry) => total + (entry.waiting?.length ?? 0), 0);

  return (
    <div class="ops-dashboard">
      <div class="dash-toolbar" role="group" aria-label="Dashboard filters">
        <label>Repository
          <select value={repo() ?? ""} onChange={(event) => {
            setRemovedRepo(undefined);
            props.updateFilters({ repo: event.currentTarget.value || undefined });
          }}>
            <option value="">All repositories</option>
            <For each={repositories()}>{(name) => <option value={name} selected={name === repo()}>{name}</option>}</For>
          </select>
        </label>
        <label>Time range
          <select value={range()} onChange={(event) => props.updateFilters({ range: event.currentTarget.value as AnalyticsRange })}>
            <option value="24h">Last 24 hours</option>
            <option value="7d">Last 7 days</option>
          </select>
        </label>
        <label>Provider
          <select value={provider() ?? ""} onChange={(event) => props.updateFilters({ provider: event.currentTarget.value || undefined })}>
            <option value="">All providers</option>
            <For each={providers()}>{(name) => <option value={name} selected={name === provider()}>{name}</option>}</For>
          </select>
        </label>
        <div class="dash-actions">
          <button type="button" onClick={() => setRevision((value) => value + 1)}>Refresh dashboard</button>
          <span class="dash-identity">Identity <strong>{identity}</strong></span>
          <button type="button" onClick={props.disconnect}>Change connection</button>
        </div>
      </div>
      <Show when={removedRepo()}>{(name) => <p class="dash-note" role="status">{name()} is unavailable for this identity. Showing all repositories.</p>}</Show>

      <div class="dash-grid">
        <section class="dash-panel dash-pace" aria-labelledby="dash-pace-title">
          <PanelHeading id="dash-pace-title" title="Token pace" scope="Identity-wide" />
          <ReadFailure error={pace.error()} stale={!!pace.data()} retry={pace.retry} />
          <Show when={pace.data()} fallback={<ReadPending loading={pace.loading()} error={pace.error()} label="token pace" />}>
            {(data) => <PaceGauge pace={data()} />}
          </Show>
        </section>

        <section class="dash-panel dash-usage" aria-labelledby="dash-usage-title">
          <PanelHeading id="dash-usage-title" title="Transcript usage" scope={range() === "7d" ? "Last 7 days" : "Last 24 hours"} />
          <ReadFailure error={usage.error()} stale={!!usage.data()} retry={usage.retry} />
          <Show when={usage.data()} fallback={<ReadPending loading={usage.loading()} error={usage.error()} label="transcript usage" />}>
            {(data) => <UsageSummary data={data()} />}
          </Show>
        </section>

        <section class="dash-panel dash-queue" aria-labelledby="dash-queue-title">
          <PanelHeading id="dash-queue-title" title="Board queue" scope={repo() ?? "All repositories"} />
          <ReadFailure error={queueError() ? "Some queue counts could not be refreshed." : undefined}
            stale={queue.some(({ read }) => !!read.data())} retry={() => queue.forEach(({ read }) => read.retry())} />
          <dl class="dash-counts">
            <For each={queue}>{({ label, tone, read }) => (
              <div data-tone={tone}>
                <dt>{label}</dt>
                <dd>{read.data() ? number.format(read.data()!.total) : <span class="dash-note" aria-label={read.error() ? "Unavailable" : "Awaiting data"}>—</span>}</dd>
              </div>
            )}</For>
          </dl>
          <Show when={waiting() > 0}>
            <p class="dash-note"><strong>{number.format(waiting())}</strong> waiting on a blocker or resource probe in the last scheduler plan.</p>
          </Show>
          <p class="dash-note">Current, non-archived board cards across providers.</p>
          <button class="dash-estimate-action" type="button" aria-controls="dash-delivery" onClick={() => {
            deliveryDetails.open = true;
            deliveryDetails.querySelector("summary")?.focus();
          }}>Estimate Ready workload</button>
        </section>

        <section class="dash-panel dash-execution" aria-labelledby="dash-execution-title">
          <PanelHeading id="dash-execution-title" title="Execution" scope={repo() ?? "All repositories"} />
          <ReadFailure error={status.error()} stale={!!status.data()} retry={status.retry} />
          <Show when={status.data()} fallback={<ReadPending loading={status.loading()} error={status.error()} label="execution status" />}>
            {(data) => <Execution status={data()} repositories={scopedRepos()} />}
          </Show>
        </section>

        <section class="dash-panel dash-limits" aria-labelledby="dash-limits-title">
          <PanelHeading id="dash-limits-title" title="Provider limits" scope="Identity-wide · current windows" />
          <ReadFailure error={status.error()} stale={!!status.data()} retry={status.retry} />
          <Show when={status.data()} fallback={<ReadPending loading={status.loading()} error={status.error()} label="provider limits" />}>
            {(data) => (
              <ul class="dash-accounts">
                <For each={provider() ? [provider()!] : providers()} fallback={<li class="dash-note">No provider limit sample reported.</li>}>
                  {(name) => <ProviderLimit provider={name} account={data().accounts?.find((account) => account.provider === name)} now={data().now_ms} />}
                </For>
              </ul>
            )}
          </Show>
        </section>
      </div>
      <div class="dash-explore">
        <DeepDive title="Models and usage trends">{() =>
          <Show when={usage.data()} fallback={<p class="dash-note dash-detail-body">Transcript report unavailable.</p>}>
            {(data) => <UsageDetails data={data()} providers={providers()} />}
          </Show>
        }</DeepDive>
        <DeepDive id="dash-delivery" element={(element) => { deliveryDetails = element; }} title="Ready workload estimate and delivery history">{() =>
          <DeliveryDetails scope={scope} reportWindow={reportWindow} ready={ready.data} freshReady={() => !ready.error()}
            status={status.data} freshStatus={() => !status.error()} repo={repo} onMissingRepo={removeMissingRepo} />
        }</DeepDive>
      </div>
    </div>
  );
}

function choices(selected: string | undefined, names: string[]) {
  return [...new Set([...names, selected].filter((name): name is string => !!scopeName(name)))].sort();
}

function PanelHeading(props: { id: string; title: string; scope: string }) {
  return <header class="dash-panel-heading"><h2 id={props.id}>{props.title}</h2><p>{props.scope}</p></header>;
}

function ReadFailure(props: { error?: string; stale: boolean; retry: () => void }) {
  return <Show when={props.error}><div class="dash-read-error">
    <p role="alert">{props.error}{props.stale && " Showing last available data."}</p>
    <button type="button" onClick={props.retry}>Retry</button>
  </div></Show>;
}

function ReadPending(props: { loading: boolean; error?: string; label: string }) {
  return <Show when={!props.error}><p class="dash-note" role="status">
    {props.loading ? `Loading ${props.label}…` : `Waiting for ${props.label}.`}
  </p></Show>;
}

function DeepDive(props: { id?: string; element?: (element: HTMLDetailsElement) => void; title: string; children: () => JSX.Element }) {
  const [open, setOpen] = createSignal(false);
  return <details class="dash-details" id={props.id} ref={(element) => props.element?.(element)} onToggle={(event) => setOpen(event.currentTarget.open)}>
    <summary>{props.title}</summary>
    <Show when={open()}>{props.children()}</Show>
  </details>;
}

function Timestamp(props: { ms: number; short?: boolean }) {
  const date = () => new Date(props.ms);
  return <time datetime={date().toISOString()} title={date().toISOString()}>{props.short
    ? date().toLocaleTimeString([], { hour: "numeric", minute: "2-digit" })
    : date().toLocaleString([], { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" })}</time>;
}

function duration(ms: number) {
  if (ms < 60_000) return `${number.format(Math.max(0, Math.round(ms / 1_000)))}s`;
  const minutes = Math.floor(ms / 60_000);
  if (minutes < 60) return `${minutes}m`;
  return `${Math.floor(minutes / 60)}h${minutes % 60 ? ` ${minutes % 60}m` : ""}`;
}

function CompactNumber(props: { value: number }) {
  return <><span aria-hidden="true" title={formatEqv(props.value)}>{compact.format(props.value)}</span><span class="sr-only">{formatEqv(props.value)}</span></>;
}

function PaceGauge(props: { pace: Pace }) {
  const recent = createMemo(() => {
    const width = props.pace.bucket_ms;
    if (width <= 0) return;
    const buckets = props.pace.buckets.slice(-Math.max(1, Math.round(300_000 / width)));
    if (!props.pace.buckets.some((value) => value > 0)) return;
    const minutes = buckets.length * width / 60_000;
    return { minutes, rate: buckets.reduce((sum, value) => sum + value, 0) / minutes };
  });
  const target = () => props.pace.reference?.eqv_per_minute;
  const ratio = () => target() && recent() ? recent()!.rate / target()! : undefined;
  const limit = () => target() === 0;
  const status = () => {
    if (target() === undefined) return "No daily budget configured";
    if (limit()) return "Daily cap reached";
    if (!recent()) return "Recent pace unavailable";
    return ratio()! > 1 ? "Above budget pace" : "Within budget pace";
  };
  const budget = () => props.pace.reference;

  return <>
    <div class="dash-gauge" data-tone={limit() || (ratio() ?? 0) > 1 ? "amber" : "blue"}>
      <div class="dash-dial" aria-hidden="true" style={{ "--dash-sweep": `${Math.min(2, ratio() ?? 0) * 90}deg` }}>
        <div class="dash-dial-ring" />
        <Show when={ratio() !== undefined}><span class="dash-dial-target" /></Show>
      </div>
      <div class="dash-dial-reading">
        <strong><Show when={recent()} fallback={<span aria-label="Unavailable">—</span>}>
          {(value) => <CompactNumber value={value().rate} />}
        </Show></strong>
        <span>eqv/min <Show when={recent()}>{(value) => <>· {number.format(value().minutes)} min mean</>}</Show></span>
      </div>
    </div>
    <div class="dash-gauge-scale">
      <span>{status()}</span>
      <Show when={target() !== undefined}>
        <span title={formatEqv(target()!)}>Reference {compact.format(target()!)} eqv/min</span>
      </Show>
    </div>
    <p class="dash-note">
      Priced local transcripts · {props.pace.reference_model}
      <Show when={budget()}> · resets at <Timestamp ms={props.pace.reset_ms} short /></Show>
    </p>
    <dl class="dash-odometer">
      <div><dt>Today</dt><dd><RecordedPaceTotal value={props.pace.today_eqv} /></dd></div>
      <div><dt>Since daemon start</dt><dd><RecordedPaceTotal value={props.pace.run_eqv} /></dd></div>
    </dl>
    <DeepDive title="Pace and budget details">{() => <div class="dash-detail-body">
      <p>Prices convert recorded tokens to input-equivalent tokens of {props.pace.reference_model}. Pace has no message coverage counts. Empty or all-zero recent buckets leave the pace unavailable.</p>
      <Show when={recent()}>{(value) => <p>Mean across the last {number.format(value().minutes)} minutes of returned buckets.</p>}</Show>
      <Show when={budget()}>{(ref) => <p>Daily budget {number.format(BigInt(ref().daily_eqv))} eqv, reserve {number.format(BigInt(ref().reserve_eqv))} eqv, run cap {number.format(BigInt(ref().cap_eqv))} eqv. The reference spreads the remaining cap until the daemon’s local midnight. The gauge midpoint marks that reference and the far end represents twice that rate.</p>}</Show>
      <p>Measured at <Timestamp ms={props.pace.now_ms} />.</p>
    </div>}</DeepDive>
  </>;
}

function RecordedPaceTotal(props: { value: number }) {
  return <Show when={props.value > 0} fallback={<span class="dash-note">No priced eqv recorded</span>}>
    <CompactNumber value={props.value} /> <small>eqv</small>
  </Show>;
}

function UsageSummary(props: { data: UsageReport }) {
  const sums = () => props.data.summary.total;
  const eqv = () => usageEqv(sums());
  const raw = () => TOKEN_PARTS.reduce((total, part) => total + sums()[part.key], 0);

  return <>
    <Show when={sums().messages > 0} fallback={<p class="dash-empty">No local transcript usage recorded in this range.</p>}>
      <div class="dash-usage-total">
        <strong><Show when={eqv() !== null} fallback={<span class="dash-note">Weighted usage unavailable</span>}>
          <CompactNumber value={eqv()!} /> <small>eqv</small>
        </Show></strong>
        <span class="dash-note">{number.format(sums().messages)} recorded messages</span>
      </div>
      <Show when={raw() > 0}>
        <div class="dash-mix" aria-hidden="true">
          <For each={TOKEN_PARTS}>{(part) => <span data-tone={part.tone} style={{ width: `${100 * sums()[part.key] / raw()}%` }} />}</For>
        </div>
      </Show>
      <dl class="dash-mix-legend" aria-label="Raw token counts">
        <For each={TOKEN_PARTS}>{(part) => <div data-tone={part.tone}>
          <dt>{part.label}</dt><dd><CompactNumber value={sums()[part.key]} /></dd>
        </div>}</For>
      </dl>
      <p class="dash-note">Eqv reference {props.data.summary.reference_model}.
        <Show when={sums().unpriced_messages > 0}> {number.format(sums().unpriced_messages)} messages without prices.</Show>
      </p>
    </Show>
  </>;
}

function UsageDetails(props: { data: UsageReport; providers: string[] }) {
  const summary = () => props.data.summary;
  const rows = () => props.data.provider_rows ?? props.data.rows.map((row) => ({ ...row, provider: "Provider unavailable" }));
  const missing = () => props.data.provider_rows == null ? [] : (props.data.provider ? [props.data.provider] : props.providers)
    .filter((provider) => !rows().some((row) => row.provider === provider));
  return <div class="dash-detail-body">
    <p>From <Timestamp ms={summary().from_ms!} /> (inclusive) to <Timestamp ms={summary().to_ms!} /> (exclusive).</p>
    <Show when={rows().length > 0}>
      <ModelChart rows={rows()} eqv={usageEqv(summary().total)} time={{ from_ms: summary().from_ms!, to_ms: summary().to_ms! }} />
    </Show>
    <Show when={rows().length > 0 || missing().length > 0}>
      <div class="usage-scroll" role="region" aria-label="Transcript usage table" tabIndex={0}>
        <table>
          <caption>Recorded usage by provider and model</caption>
          <thead><tr><th scope="col">Provider / model</th><th scope="col">Messages</th>
            <For each={TOKEN_PARTS}>{(part) => <th scope="col">{part.label}</th>}</For>
            <th scope="col">Eqv</th><th scope="col">Unpriced</th></tr></thead>
          <tbody>
            <For each={rows()}>{(row) => <tr><th scope="row">{row.provider} / {row.model}</th><TokenCells sums={row.sums} /></tr>}</For>
            <For each={missing()}>{(provider) => <tr><th scope="row">{provider}</th><td colSpan={8}>No local transcripts recorded.</td></tr>}</For>
          </tbody>
          <Show when={rows().length > 0}><tfoot><tr><th scope="row">Total recorded</th><TokenCells sums={summary().total} /></tr></tfoot></Show>
        </table>
      </div>
    </Show>
    <UsageTrends bins={props.data.buckets} />
  </div>;
}

function TokenCells(props: { sums: TokenSums }) {
  return <>
    <td>{number.format(props.sums.messages)}</td>
    <For each={TOKEN_PARTS}>{(part) => <td>{number.format(props.sums[part.key])}</td>}</For>
    <td>{formatEqv(usageEqv(props.sums))}</td><td>{number.format(props.sums.unpriced_messages)}</td>
  </>;
}

function Execution(props: { status: Overview; repositories: RepoOverview[] }) {
  const cap = () => props.status.daily_cap_until_ms;
  const slots = () => props.status.sessions;
  const active = () => props.repositories.filter((repo) => !!repo.current).length;
  return <>
    <div class="dash-execution-summary">
      <strong>{active()} in flight</strong>
      <Show when={slots()} fallback={<span>Identity-wide session slots unavailable</span>}>
        {(value) => <span>{value().held} / {value().limit} identity-wide session slots</span>}
      </Show>
      <span>Updated <Timestamp ms={props.status.now_ms} short /></span>
    </div>
    <Show when={props.status.killed || props.status.paused || cap() != null}>
      <ul class="dash-alerts">
        <Show when={props.status.killed}><li>Daemon kill switch active.</li></Show>
        <Show when={props.status.paused}><li>Identity paused.</li></Show>
        <Show when={cap() != null}><li>Daily cap holds this identity until <Timestamp ms={cap()!} />.</li></Show>
      </ul>
    </Show>
    <ul class="dash-repositories">
      <For each={props.repositories} fallback={<li class="dash-note">No configured repositories in this scope.</li>}>
        {(repo) => <RepositoryRow repo={repo} now={props.status.now_ms} />}
      </For>
    </ul>
  </>;
}

function RepositoryRow(props: { repo: RepoOverview; now: number }) {
  const holds: Record<string, string> = { kill: "Kill switch", pause: "Paused", limit: "Provider limit", reserve: "Provider reserve", daily_cap: "Daily cap" };
  const current = () => props.repo.current;
  const hold = () => props.repo.hold;
  const state = () => current()?.state ?? props.repo.state;
  return <li class="dash-repository">
    <div class="dash-repository-name"><strong>{props.repo.repo}</strong>
      <Show when={current()} fallback={<Show when={props.repo.queue === "none"}><span class="dash-note">No queue configured</span></Show>}>
        {(item) => <span class="dash-note">{item().item} · {duration(props.now - item().since_ms)} in state</span>}
      </Show>
    </div>
    <div class="dash-repository-states">
      <span class="dash-state" data-tone={state() === "parked" ? "amber" : current() ? "green" : undefined}>{state().replaceAll("_", " ")}</span>
      <Show when={hold()}>{(value) => <span class="dash-state" data-tone="amber">{holds[value()] ?? value().replaceAll("_", " ")}</span>}</Show>
      <Show when={props.repo.tripped}><span class="dash-state" data-tone="amber" title={props.repo.tripped!}>Breaker tripped</span></Show>
      <Show when={props.repo.slot === "waiting"}><span class="dash-state" data-tone="amber">Waiting for slot</span></Show>
    </div>
    <Show when={props.repo.waiting?.length || current()?.waiting?.length}>
      <p class="dash-note dash-repository-wait">
        <Show when={props.repo.waiting?.length}>{props.repo.waiting!.length} Ready cards waiting. </Show>
        <Show when={current()?.waiting?.length}>Waiting for {current()!.waiting!.map(({ resource }) => resource).join(", ")}.</Show>
      </p>
    </Show>
  </li>;
}

function ProviderLimit(props: { provider: string; account?: AccountLimit; now: number }) {
  const reserve = () => props.account?.reserve;
  const sample = () => reserve()?.reported;
  const isCurrent = () => {
    const reported = sample();
    return reported && (reported.reset_ms ?? reported.observed_ms + reported.window_minutes * 60_000) > props.now;
  };
  const windows = () => props.account?.windows ?? [];
  const hold = () => props.account?.held_until_ms;
  return <li class="dash-account">
    <div class="dash-account-heading"><h3>{props.provider}</h3>
      <Show when={hold() != null && hold()! > props.now} fallback={<Show when={reserve()?.held}>
        <span class="dash-state" data-tone="amber">Reserve hold</span>
      </Show>}><span class="dash-state" data-tone="amber">Limit hold</span></Show>
    </div>
    <Show when={sample()} fallback={<Show when={!windows().some((window) => window.source === "reported") && reserve()?.size_eqv == null}>
      <p class="dash-note">No provider limit sample reported.</p>
    </Show>}>
      {(reported) => <Show when={isCurrent()} fallback={<p class="dash-note">Stale {duration(reported().window_minutes * 60_000)} sample · observed <Timestamp ms={reported().observed_ms} />.</p>}>
        <div class="dash-window-label"><span>{duration(reported().window_minutes * 60_000)} window</span>
          <strong>{number.format(Math.max(0, 100 - reported().used_pct))}% remaining</strong></div>
        <div class="dash-window" aria-hidden="true">
          <span style={{ width: `${Math.min(100, reported().used_pct)}%` }} />
          <i style={{ left: `${reported().limit_pct}%` }} />
        </div>
        <p class="dash-note">Provider reported {number.format(reported().used_pct)}% used · run threshold {number.format(reported().limit_pct)}% · observed <Timestamp ms={reported().observed_ms} />
          <Show when={reported().reset_ms != null}> · resets <Timestamp ms={reported().reset_ms!} /></Show>.</p>
      </Show>}
    </Show>
    <Show when={!isCurrent() && reserve()?.size_eqv != null}>
      <p class="dash-note">Bosun estimate ({windowName(reserve()?.kind ?? "window")}) · {number.format(BigInt(reserve()!.used_eqv))} eqv used / {number.format(BigInt(reserve()!.limit_eqv))} eqv run threshold.</p>
    </Show>
    <For each={windows()}>{(window) => <p class="dash-note">
      {window.source === "reported" ? "Reported" : "Inferred"} {windowName(window.kind)} {window.reset_ms > props.now ? "limit" : "limit (expired)"} · reset <Timestamp ms={window.reset_ms} />.
    </p>}</For>
    <Show when={reserve()}>{(value) => <p class="dash-note">Configured reserve {number.format(value().share_pct)}%{value().held && " · holding runs"}.</p>}</Show>
    <Show when={hold() != null && hold()! > props.now}><p class="dash-note">Held until <Timestamp ms={hold()!} />.</p></Show>
  </li>;
}

function windowName(kind: string) {
  return kind === "five_hour" ? "5-hour" : kind === "seven_day" ? "7-day" : kind.replaceAll("_", " ");
}

function DeliveryDetails(props: {
  scope: ReadScope;
  reportWindow: Accessor<() => ReportParams>;
  ready: Accessor<CardPage | undefined>;
  freshReady: Accessor<boolean>;
  status: Accessor<Overview | undefined>;
  freshStatus: Accessor<boolean>;
  repo: Accessor<string | undefined>;
  onMissingRepo: (repo: string) => void;
}) {
  const report = createBoardRead({ ...props.scope, poll: false }, "reflect.get", props.reportWindow, props.onMissingRepo);
  const delivery = () => report.data()?.delivery;
  const ready = () => props.ready()?.total;
  const boardRepos = () => props.status()?.repos.filter((repo) => repo.queue === "board" && (!props.repo() || repo.repo === props.repo())) ?? [];
  const scenario = createMemo(() => {
    const count = ready();
    const current = props.status();
    const stats = delivery();
    const repos = boardRepos();
    if (!props.freshReady() || count === undefined) return { reason: "Ready count unavailable." };
    if (count === 0) return { reason: "No Ready board cards in this scope." };
    if (!current || !props.freshStatus()) return { reason: "Scheduler status unavailable." };
    if (!repos.length) return { reason: "No board-backed repositories in this scope." };
    const unheld = repos.filter((repo) => !repo.hold && !repo.tripped);
    if (current.paused || current.killed || (current.daily_cap_until_ms ?? 0) > current.now_ms || !unheld.length) {
      return { reason: "The scheduler is holding Ready work in this scope." };
    }
    if (report.error() || !stats || stats.agent_ms.median == null || stats.checks_ms.median == null
      || Math.min(stats.agent_ms.samples, stats.checks_ms.samples) < Math.max(5, Math.ceil(stats.completed / 2))) {
      return { reason: "Too few verified completions with recorded timings in this range." };
    }

    const perCard = stats.agent_ms.median + stats.checks_ms.median;
    const slots = current.sessions;
    const free = slots ? Math.max(0, slots.limit - slots.held) : 0;
    const idle = unheld.filter((repo) => !repo.current).length;
    const lanes = Math.min(count, free, idle);
    return {
      serial: count * perCard,
      parallel: lanes > 1 ? Math.ceil(count / lanes) * perCard : undefined,
      lanes,
      heldRepos: repos.length - unheld.length,
      waiting: repos.reduce((total, repo) => total + (repo.waiting?.length ?? 0), 0),
    };
  });

  return <div class="dash-detail-body">
    <p class="dash-note">{props.repo() ?? "All repositories"} · all providers</p>
    <ReadFailure error={report.error()} stale={!!report.data()} retry={report.retry} />
    <Show when={report.data()} fallback={<ReadPending loading={report.loading()} error={report.error()} label="delivery history" />}>
      {(data) => <>
        <div class="dash-estimate">
          <Show when={scenario().reason} fallback={
            <p><strong>{scenario().parallel === undefined ? `About ${duration(scenario().serial!)} of serial work`
              : `About ${duration(scenario().parallel!)} to ${duration(scenario().serial!)} of processing`} for {ready()} Ready {ready() === 1 ? "card" : "cards"}</strong></p>
          }><p><strong>Ready estimate unavailable</strong> · {scenario().reason}</p></Show>
          <p class="dash-note">The scenario multiplies the Ready board count by the sum of median agent and check times for verified completions in this range. Each phase needs at least five measured cards and coverage of at least half the completions.</p>
          <p class="dash-note">It assumes the counted cards eventually run. Ready can include inbox, blocked, or held cards. The model omits waiting, holds, active work, and additional retries or phases outside the historical timings.</p>
          <Show when={scenario().parallel !== undefined}><p class="dash-note">The shorter time assumes an even spread across {scenario().lanes} currently available slots and idle, unheld board repositories. The longer time assumes one card at a time.</p></Show>
          <Show when={scenario().heldRepos || scenario().waiting}><p class="dash-note">{scenario().heldRepos} held board repositories · {scenario().waiting} cards waiting on blockers or probes in the last scheduler plan.</p></Show>
        </div>
        <Show when={delivery()} fallback={<p>Delivery samples unavailable for this range.</p>}>
          {(stats) => <>
            <dl class="dash-delivery-stats">
              <div><dt>Verified completions</dt><dd>{number.format(stats().completed)}</dd></div>
              <div><dt>Median agent time</dt><dd><Phase ms={stats().agent_ms.median} samples={stats().agent_ms.samples} completed={stats().completed} /></dd></div>
              <div><dt>Median check time</dt><dd><Phase ms={stats().checks_ms.median} samples={stats().checks_ms.samples} completed={stats().completed} /></dd></div>
            </dl>
          </>}
        </Show>
        <Show when={data().delivery_buckets}>{(bins) => <DeliveryTrends bins={bins()} />}</Show>
      </>}
    </Show>
  </div>;
}

function Phase(props: { ms?: number | null; samples: number; completed: number }) {
  return <>{props.ms == null ? "Unavailable" : duration(props.ms)} <small>{props.samples} of {props.completed} measured</small></>;
}
