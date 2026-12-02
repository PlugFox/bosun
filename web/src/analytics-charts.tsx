import { createMemo, createSignal, createUniqueId, For, Show } from "solid-js";
import type { DeliveryBucket, ProviderModelRow, UsageBucket } from "./wire";

type Interval = { from_ms: number; to_ms: number };
type Sample = { value: number | null; samples: number; total?: number };
type Series<Bin> = { label: string; pick: (bin: Bin) => Sample };

const exact = new Intl.NumberFormat("en", { maximumSignificantDigits: 21 });
const percent = new Intl.NumberFormat("en", { maximumFractionDigits: 2 });
const scale = new Intl.NumberFormat("en", { notation: "compact", maximumFractionDigits: 2 });
const day = new Intl.DateTimeFormat("en", { timeZone: "UTC", month: "short", day: "numeric" });
const hour = new Intl.DateTimeFormat("en", { timeZone: "UTC", hourCycle: "h23", hour: "2-digit", minute: "2-digit" });

export function usageEqv(sums: UsageBucket["sums"]) {
  return sums.messages > sums.unpriced_messages ? sums.eqv : null;
}

export function formatEqv(value: number | null) {
  return value === null ? "Unavailable" : exact.format(value);
}

function IntervalLabel(props: { time: Interval }) {
  const start = () => new Date(props.time.from_ms).toISOString();
  const end = () => new Date(props.time.to_ms).toISOString();
  return <span><time datetime={start()}>{start()}</time> to <time datetime={end()}>{end()}</time></span>;
}

function metric(value: number | null, unit: string) {
  return value === null ? "Unavailable" : unit === "%" ? `${percent.format(value)}%` : `${exact.format(value)} ${unit}`;
}

function coverage(sample: Sample, unit: string) {
  return `${exact.format(sample.samples)}${sample.total === undefined ? "" : ` of ${exact.format(sample.total)}`} ${unit}`;
}

function createInspection() {
  const [hovered, setHovered] = createSignal<number>();
  const [focused, setFocused] = createSignal<number>();
  const [pinned, setPinned] = createSignal<number>();
  const current = () => hovered() ?? focused() ?? pinned();
  const id = createUniqueId();
  return {
    id, current, pinned,
    leave: () => setHovered(undefined),
    events: (index: number) => ({
      onMouseEnter: () => setHovered(index),
      onFocus: () => {
        setHovered(undefined);
        setFocused(index);
      },
      onBlur: () => setFocused(undefined),
      onClick: () => setPinned((previous) => previous === index ? undefined : index),
      onKeyDown: (event: KeyboardEvent) => {
        if (event.key !== "Escape" || current() === undefined) return;
        event.stopPropagation();
        setHovered(undefined);
        setFocused(undefined);
        setPinned(undefined);
      },
    }),
  };
}

function TrendChart<Bin extends Interval>(props: {
  title: string;
  bins: Bin[];
  series: Series<Bin>[];
  unit: string;
  sampleUnit: string;
  empty: string;
  hasData: boolean;
  max?: number;
}) {
  const heading = createUniqueId();
  const view = createInspection();
  const points = createMemo(() => props.bins.map((bin) => ({
    time: bin,
    samples: props.series.map((series) => series.pick(bin)),
  })));
  const daily = () => props.bins.length > 0 &&
    props.bins[props.bins.length - 1].to_ms - props.bins[0].from_ms > 86_400_000;
  const max = () => props.max ?? Math.max(1, ...points().flatMap((point) => point.samples.map((sample) => sample.value ?? 0)));
  const selected = () => points()[view.current() ?? -1];

  return (
    <figure class="trend-chart" aria-labelledby={heading} onMouseLeave={view.leave}>
      <figcaption id={heading}>{props.title} <small>· {props.unit} · {daily() ? "Daily" : "Hourly"} UTC</small></figcaption>
      <Show when={props.hasData} fallback={<p>{props.empty}</p>}>
        <ul class="trend-legend">
          <For each={props.series}>{(series, index) => <li><span class={`trend-fill series-${index()}`} aria-hidden="true" />{series.label}</li>}</For>
        </ul>
        <div class="trend-plot">
          <div class="trend-scale" aria-hidden="true"><span>{scale.format(max())}</span><span>0</span></div>
          <div class="trend-scroller">
            <div class="trend-bins" style={{ "--bins": points().length, "--series": props.series.length }}>
              <For each={points()}>{(point, index) => (
                <button type="button" class="trend-bin" {...view.events(index())}
                  aria-label={`${new Date(point.time.from_ms).toISOString()} to ${new Date(point.time.to_ms).toISOString()}`}
                  aria-describedby={view.current() === index() ? view.id : undefined}
                  aria-pressed={view.pinned() === index()}>
                  <span class="trend-bars" aria-hidden="true">
                    <For each={point.samples}>{(sample, series) => (
                      <span class={`trend-fill series-${series()}`} classList={{ "trend-zero": sample.value === 0 }}
                        style={{ height: `${100 * (sample.value ?? 0) / max()}%` }} />
                    )}</For>
                  </span>
                  <span class="trend-tick" aria-hidden="true">{daily() ? day.format(point.time.from_ms) : hour.format(point.time.from_ms)}</span>
                </button>
              )}</For>
            </div>
          </div>
        </div>
        <div class="chart-inspection">
          <Show when={selected()}>{(point) => (
            <div id={view.id} role="tooltip">
              <IntervalLabel time={point().time} />
              <ul>
                <For each={point().samples}>{(sample, index) => (
                  <li>{props.series[index()].label} · {metric(sample.value, props.unit)} · {coverage(sample, props.sampleUnit)}</li>
                )}</For>
              </ul>
            </div>
          )}</Show>
        </div>
      </Show>
      <details>
        <summary>Exact values for {props.title.toLowerCase()}</summary>
        <div class="usage-scroll" role="region" aria-label={`${props.title} exact values`} tabIndex={0}>
          <table>
            <caption>{props.title} · {props.unit} · UTC intervals (end exclusive)</caption>
            <thead><tr><th scope="col">Interval</th><For each={props.series}>{(series) => <th scope="col">{series.label}</th>}</For></tr></thead>
            <tbody>
              <For each={points()}>{(point) => (
                <tr><th scope="row"><IntervalLabel time={point.time} /></th>
                  <For each={point.samples}>{(sample) => <td>{metric(sample.value, props.unit)} · {coverage(sample, props.sampleUnit)}</td>}</For>
                </tr>
              )}</For>
            </tbody>
          </table>
        </div>
      </details>
    </figure>
  );
}

const completions: Series<DeliveryBucket>[] = [
  { label: "Completed", pick: ({ delivery }) => ({ value: delivery.completed, samples: delivery.completed }) },
];
const retries: Series<DeliveryBucket>[] = [
  { label: "Retried", pick: ({ delivery }) => ({
    value: delivery.completed ? 100 * delivery.retried / delivery.completed : null,
    samples: delivery.retried, total: delivery.completed,
  }) },
];
const phases = ([
  ["Queue", "queue_ms"], ["Agent", "agent_ms"], ["Checks", "checks_ms"],
] as const).map(([label, key]): Series<DeliveryBucket> => ({
  label, pick: ({ delivery }) => ({ value: delivery[key].median ?? null, samples: delivery[key].samples, total: delivery.completed }),
}));

export function DeliveryTrends(props: { bins: DeliveryBucket[] }) {
  const completed = () => props.bins.some(({ delivery }) => delivery.completed > 0);
  return (
    <div class="analytics-trends">
      <TrendChart title="Completed cards over time" bins={props.bins} series={completions} unit="cards" sampleUnit="samples"
        hasData={completed()} empty="No successful completions in this range." />
      <TrendChart title="Retry rate over time" bins={props.bins} series={retries} unit="%" sampleUnit="completed cards"
        max={100} hasData={completed()} empty="Retry rate needs at least one completed card." />
      <TrendChart title="Median phase duration" bins={props.bins} series={phases} unit="ms" sampleUnit="completed cards"
        hasData={props.bins.some((bin) => phases.some((phase) => phase.pick(bin).samples > 0))}
        empty="No completed cards with recorded phase timings in this range." />
    </div>
  );
}

const rawTokens = ([
  ["Input (uncached)", "input"], ["Output", "output"], ["Cache read", "cache_read"],
  ["Cache write (5m)", "cache_write_5m"], ["Cache write (1h)", "cache_write_1h"],
] as const).map(([label, key]): Series<UsageBucket> => ({
  label, pick: ({ sums }) => ({ value: sums.messages ? sums[key] : null, samples: sums.messages }),
}));
const eqv: Series<UsageBucket>[] = [
  { label: "Priced usage", pick: ({ sums }) => {
    const priced = sums.messages - sums.unpriced_messages;
    return { value: usageEqv(sums), samples: priced, total: sums.messages };
  } },
];

export function UsageTrends(props: { bins: UsageBucket[] }) {
  return (
    <div class="analytics-trends">
      <TrendChart title="Raw tokens over time" bins={props.bins} series={rawTokens} unit="raw tokens" sampleUnit="messages"
        hasData={props.bins.some(({ sums }) => sums.messages > 0)} empty="No local transcript messages in this range." />
      <TrendChart title="Weighted usage over time" bins={props.bins} series={eqv} unit="eqv" sampleUnit="messages"
        hasData={props.bins.some(({ sums }) => sums.messages > sums.unpriced_messages)} empty="No priced local transcript messages in this range." />
    </div>
  );
}

export function ModelChart(props: { rows: ProviderModelRow[]; eqv: number | null; time: Interval }) {
  const view = createInspection();
  const max = () => props.rows.reduce((largest, { sums }) => Math.max(largest, sums.eqv), 1);
  const selected = () => props.rows[view.current() ?? -1];
  const eqv = (row: ProviderModelRow) => usageEqv(row.sums);
  const label = (row: ProviderModelRow) => `${row.provider} / ${row.model}`;
  return (
    <figure class="usage-chart" onMouseLeave={view.leave}>
      <figcaption>Weighted usage by provider and model · Total {metric(props.eqv, "eqv")}</figcaption>
      <ul>
        <For each={props.rows}>{(row, index) => (
          <li>
            <button type="button" {...view.events(index())} aria-label={`${label(row)}, weighted usage`}
              aria-describedby={view.current() === index() ? view.id : undefined} aria-pressed={view.pinned() === index()}>
              <span>{label(row)}</span>
              <Show when={eqv(row) !== null} fallback={<span />}>
                <meter min={0} max={max()} value={row.sums.eqv} aria-label={`${label(row)}, weighted usage`}
                  aria-valuetext={metric(eqv(row), "eqv")} />
              </Show>
              <span>{metric(eqv(row), "eqv")}</span>
            </button>
          </li>
        )}</For>
      </ul>
      <div class="chart-inspection">
        <Show when={selected()}>{(row) => (
          <div id={view.id} role="tooltip">
            <IntervalLabel time={props.time} />
            <p>{label(row())} · {metric(eqv(row()), "eqv")} · {coverage({
              value: eqv(row()), samples: row().sums.messages - row().sums.unpriced_messages, total: row().sums.messages,
            }, "messages")}</p>
          </div>
        )}</Show>
      </div>
    </figure>
  );
}
