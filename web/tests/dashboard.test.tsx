import { createSignal } from "solid-js";
import { render } from "solid-js/web";
import { afterEach, expect, test, vi } from "vitest";
import { Dashboard } from "../src/dashboard";
import type { FilterRoute } from "../src/routes";
import type { BoardRpc, Overview, Pace, Reflect, TokenSums, UsageReport } from "../src/wire";

type Method = "tokens.pace" | "tokens.usage" | "status.overview" | "card.page" | "reflect.get";
type Request = { [K in Method]: { method: K; params: BoardRpc[K]["params"]; id: number } }[Method];
type Result = BoardRpc[Method]["result"];

const identity = "fixture";
const now = 1_730_000_000_000;
const sums: TokenSums = {
  messages: 10, unpriced_messages: 1, input: 1_230, output: 212, cache_read: 18_000,
  cache_write_5m: 487, cache_write_1h: 0, cost: "1", eqv: 6_723,
};
const pace: Pace = {
  identity, bucket_ms: 60_000, buckets: [30, 40, 50, 60, 70], now_ms: now,
  day_start_ms: now - 3_600_000, reset_ms: now + 1_800_000, today_eqv: 1_200,
  run_start_ms: now - 172_800_000, run_eqv: 34_100, reference_model: "Example reference",
  reference: { type: "configured", daily_eqv: "2300", reserve_eqv: "300", cap_eqv: "2000", eqv_per_minute: 26.67 },
};
const overview: Overview = {
  identity, now_ms: now, started_ms: now - 172_800_000, daemon_version: "0.0.0",
  events: { epoch: "fixture", head: 8, subscribers: 0 }, killed: false, paused: false,
  sessions: { limit: 3, held: 1 },
  repos: [
    { repo: "studio", path: "fixture/studio", queue: "board", state: "working", current: { state: "running", since_ms: now - 90_000, item: "studio#7", attempt: 1 } },
    { repo: "workshop", path: "fixture/workshop", queue: "board", state: "idle" },
    { repo: "sandbox", path: "fixture/sandbox", queue: "board", state: "idle" },
  ],
  accounts: [{
    provider: "codex", held_until_ms: now + 150_000,
    reserve: { held: false, share_pct: 15, used_eqv: "0", limit_eqv: "0",
      reported: { used_pct: 72.5, limit_pct: 85, observed_ms: now - 60_000, window_minutes: 300, reset_ms: now + 150_000 } },
  }],
};

function usage(params: BoardRpc["tokens.usage"]["params"], total = sums): UsageReport {
  const rows = total.messages ? [{ model: "Example model", sums: total }] : [];
  return {
    repo: params.repo, provider: params.provider, repositories: ["studio", "workshop", "sandbox"],
    transcript_providers: ["codex", "claude"], rows,
    provider_rows: rows.map((row) => ({ ...row, provider: params.provider ?? "codex" })),
    summary: { identity, from_ms: params.from_ms, to_ms: params.to_ms, reference_model: "Example reference", total, unpriced: [] },
    buckets: [{ from_ms: params.from_ms, to_ms: params.to_ms, sums: total }],
  };
}

function delivery(params: BoardRpc["reflect.get"]["params"], samples = 8): Reflect {
  return { identity, from_ms: params.from_ms, to_ms: params.to_ms, repo: null, repositories: [], groups: [],
    delivery: { completed: 8, retried: 2, agent_ms: { samples, median: 120_000 }, checks_ms: { samples, median: 60_000 },
      queue_ms: { samples, median: 11_000 }, tokens: { samples, median: 20_000 } },
  };
}

function fixture(request: Request): Result {
  switch (request.method) {
    case "tokens.usage": return usage(request.params);
    case "tokens.pace": return pace;
    case "status.overview": return overview;
    case "card.page": return { rows: [], total: request.params.column === "Ready" ? 9 : 1 };
    case "reflect.get": return delivery(request.params);
  }
}

let unmount: (() => void) | undefined;
afterEach(() => {
  unmount?.();
  document.body.replaceChildren();
  vi.unstubAllGlobals();
});

function mount(initial: FilterRoute = { view: "dashboard" }, getResult: (request: Request, signal: AbortSignal) => Result | Promise<Result> = fixture) {
  const calls: Request[] = [];
  vi.stubGlobal("fetch", async (_path: string, init: RequestInit) => {
    const request = JSON.parse(String(init.body)) as Request;
    calls.push(request);
    const result = await getResult(request, init.signal!);
    return new Response(JSON.stringify({ jsonrpc: "2.0", id: request.id, result }));
  });
  const [route, setRoute] = createSignal(initial);
  const host = document.createElement("div");
  document.body.append(host);
  unmount = render(() => <Dashboard connection={{ identity, token: "fixture-token" }} visible={() => true} route={route}
    updateFilters={(filters) => setRoute((value) => ({ ...value, ...filters }))} disconnect={() => undefined}
    acceptToken={() => undefined} rejectToken={() => undefined} />, host);
  return { host, calls, setRoute };
}

test("shows measured pace and reported windows alongside repository-filtered usage and queue counts", async () => {
  const { host, calls } = mount({ view: "dashboard", repo: "studio", provider: "codex", range: "7d" });
  await vi.waitFor(() => expect(host.textContent).toContain("27.5% remaining"));
  expect(host.querySelector(".dash-dial-ring")).not.toBeNull();
  expect(host.querySelector(".dash-dial-reading")?.textContent).toContain("50");
  expect(host.textContent).toContain("Above budget pace");
  expect(host.textContent).toContain("Reference 26.7 eqv/min");
  expect(host.textContent).toContain("10 recorded messages");
  expect(host.textContent).toContain("Limit hold");
  expect(host.textContent).toContain("1 / 3 identity-wide session slots");
  expect(host.querySelector(".dash-repositories")?.textContent).toContain("studio#7");
  expect(host.querySelector(".dash-repositories")?.textContent).not.toContain("workshop");
  const usageCall = calls.find((request) => request.method === "tokens.usage")!;
  expect(usageCall.params).toMatchObject({ identity, repo: "studio", provider: "codex" });
  expect(usageCall.params.to_ms - usageCall.params.from_ms).toBe(604_800_000);
  expect(calls.filter((request) => request.method === "card.page").map((request) => request.params))
    .toEqual(["Ready", "In progress", "Needs you"].map((column) => ({ identity, repo: "studio", column, limit: 1 })));
  expect(calls.find((request) => request.method === "tokens.pace")?.params).toEqual({ identity });
});

test("shows missing measurements and stale provider samples without inventing current quota", async () => {
  const { host } = mount({ view: "dashboard" }, (request) => {
    if (request.method === "tokens.pace") return { ...pace, buckets: [0, 0], today_eqv: 0, run_eqv: 0, reference: null };
    if (request.method === "tokens.usage") return usage(request.params, { ...sums, messages: 0, unpriced_messages: 0, eqv: 0 });
    if (request.method === "status.overview") return { ...overview, now_ms: now + 180_000 };
    return fixture(request);
  });
  await vi.waitFor(() => expect(host.textContent).toContain("Stale 5h sample"));
  expect(host.textContent).toContain("No daily budget configured");
  expect(host.textContent).toContain("No local transcript usage recorded in this range");
  expect(host.querySelector(".dash-dial-reading [aria-label='Unavailable']")).not.toBeNull();
  expect(host.querySelector(".dash-limits")?.textContent).not.toMatch(/% remaining|Limit hold/);
  expect(host.querySelector(".dash-limits")?.textContent).toContain("claudeNo provider limit sample reported");
  expect(host.querySelector(".dash-usage-total")).toBeNull();
});

test("changing filters cancels the previous usage read without re-reading identity-wide sources", async () => {
  let slow: { signal: AbortSignal; resolve: () => void } | undefined;
  const { host, calls, setRoute } = mount({ view: "dashboard", provider: "codex" }, (request, signal) => {
    if (request.method === "tokens.usage" && request.params.provider === "codex") {
      const params = request.params;
      return new Promise((resolve) => { slow = { signal, resolve: () => resolve(usage(params)) }; });
    }
    if (request.method === "tokens.usage") return usage(request.params, { ...sums, messages: 21 });
    return fixture(request);
  });
  await vi.waitFor(() => expect(slow).toBeDefined());
  setRoute({ view: "dashboard", provider: "claude", range: "7d" });
  await vi.waitFor(() => expect(host.textContent).toContain("21 recorded messages"));
  expect(slow?.signal.aborted).toBe(true);
  slow?.resolve();
  await Promise.resolve();
  expect(host.textContent).not.toContain("10 recorded messages");
  expect(calls.filter((request) => request.method === "status.overview" || request.method === "tokens.pace")).toHaveLength(2);
});

test("loads the multi-card Ready estimate on demand and accounts for available parallelism and holds", async () => {
  let paused = false;
  const { host, calls } = mount(undefined, (request) => request.method === "status.overview" ? { ...overview, paused } : fixture(request));
  await vi.waitFor(() => expect(host.querySelector(".dash-counts")?.textContent).toContain("Ready9"));
  expect(calls.some(({ method }) => method === "reflect.get")).toBe(false);
  host.querySelector<HTMLButtonElement>(".dash-estimate-action")!.click();
  await vi.waitFor(() => expect(host.textContent).toContain("About 15m to 27m of processing for 9 Ready cards"));
  expect(document.activeElement?.textContent).toContain("Ready workload estimate and delivery history");
  expect(host.textContent).toContain("even spread across 2 currently available slots");
  expect(host.textContent).toContain("Ready can include inbox, blocked, or held cards");
  paused = true;
  Array.from(host.querySelectorAll("button")).find((button) => button.textContent === "Refresh dashboard")!.click();
  await vi.waitFor(() => expect(host.textContent).toContain("The scheduler is holding Ready work in this scope"));
  expect(host.textContent).not.toContain("15m to 27m");
});

test("shows missing Ready estimate coverage even when there are historical medians", async () => {
  const { host } = mount(undefined, (request) => request.method === "reflect.get" ? delivery(request.params, 3) : fixture(request));
  host.querySelector<HTMLButtonElement>(".dash-estimate-action")!.click();
  await vi.waitFor(() => expect(host.textContent).toContain("Too few verified completions with recorded timings"));
  expect(host.textContent).toContain("3 of 8 measured");
  expect(host.textContent).not.toContain("of processing for 9 Ready cards");
});
