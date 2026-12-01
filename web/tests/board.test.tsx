import { render } from "solid-js/web";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { BoardApp } from "../src/board";
import type { BoardRpc, CardDetail, CardListRow } from "../src/wire";

type Method = "card.list" | "card.show";
type RequestBody = {
  [Name in Method]: { jsonrpc: string; id: number; method: Name; params: BoardRpc[Name]["params"] };
}[Method];

interface Call {
  url: RequestInfo | URL;
  init: RequestInit;
  body: RequestBody;
  respond: (result: CardListRow[] | CardDetail) => void;
  fail: (status: number) => void;
}

let calls: Call[];
let host: HTMLDivElement;
let unmount: () => void;
let token: string;

beforeEach(() => {
  calls = [];
  token = crypto.randomUUID();
  vi.stubGlobal("fetch", (url: RequestInfo | URL, init: RequestInit) => {
    const body: RequestBody = JSON.parse(String(init.body));
    return new Promise<Response>((resolve) => {
      calls.push({
        url,
        init,
        body,
        respond: (result) => resolve(new Response(JSON.stringify({
          jsonrpc: "2.0", id: body.id, result,
        }))),
        fail: (status) => resolve(new Response(null, { status })),
      });
    });
  });
  host = document.createElement("div");
  document.body.append(host);
  unmount = render(() => <BoardApp />, host);
});

afterEach(() => {
  unmount();
  host.remove();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  localStorage.clear();
  sessionStorage.clear();
});

function row(card: number, title: string, column: string, rank: number, repo?: string): CardListRow {
  return { card, title, column, rank, labels: [], repo };
}

function detail(summary: CardListRow, body: string): CardDetail {
  return {
    ...summary, body, blocked_by: [], journal: [], daemon_comments: [], history: [],
    created_ms: 1, updated_ms: 1, revision: 1, origin: "local",
  };
}

function find<Element extends HTMLElement>(selector: string): Element {
  const element = host.querySelector<Element>(selector);
  expect(element, selector).not.toBeNull();
  return element!;
}

function button(label: string): HTMLButtonElement {
  const element = Array.from(host.querySelectorAll("button"))
    .find((candidate) => candidate.textContent === label);
  expect(element, label).toBeDefined();
  return element!;
}

function connect(identity: string, bearer = token) {
  find<HTMLInputElement>("input:not([type])").value = identity;
  find<HTMLInputElement>("input[type=password]").value = bearer;
  find<HTMLFormElement>("form").requestSubmit();
}

function call<Name extends Method>(index: number, method: Name, params: BoardRpc[Name]["params"]): Call {
  const request = calls[index];
  expect(request?.body).toMatchObject({ jsonrpc: "2.0", method, params });
  expect(request.body.params).toEqual(params);
  return request;
}

function settle() {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

test("renders_the_six_kanban_columns", async () => {
  expect(calls).toHaveLength(0);
  expect(find<HTMLInputElement>("input:not([type])").value).toBe("");
  connect("alpha");
  call(0, "card.list", { identity: "alpha" }).respond([
    row(29, "First in the inbox", "Backlog", 2),
    row(4, "Second in the inbox", "Backlog", 5),
    row(12, "In the same rank", "Backlog", 5),
    row(9, "Draft checks", "In progress", 1, "sample"),
    row(17, "Already reviewed", "Done", 1, "sample"),
  ]);
  await settle();

  const columns = Array.from(host.querySelectorAll(".columns section"));
  expect(columns.map((column) => column.querySelector("h2")?.textContent)).toEqual([
    "Backlog", "Ready", "In progress", "Verify", "Done", "Needs you",
  ]);
  expect(columns.map((column) => Array.from(column.querySelectorAll("button"), (card) => card.textContent)))
    .toEqual([
      ["#29 First in the inbox", "#4 Second in the inbox", "#12 In the same rank"],
      [],
      ["#9 Draft checks"],
      [],
      ["#17 Already reviewed"],
      [],
    ]);
});

test("filters_and_opens_cards_without_showing_late_previews", async () => {
  const first = row(51, "Draft outline", "Ready", 3, "sample");
  const second = row(52, "Review outline", "Ready", 4, "sample");
  const other = row(53, "Revise summary", "Verify", 1, "other");
  const issue = new URL("/issues/18", location.href).href;
  connect("alpha");
  call(0, "card.list", { identity: "alpha" }).respond([first, second, other]);
  await settle();

  const filter = find<HTMLSelectElement>("select");
  expect(document.activeElement).toBe(filter);
  expect(Array.from(filter.options, (option) => option.value)).toEqual(["", "other", "sample"]);
  filter.value = "sample";
  filter.dispatchEvent(new Event("change", { bubbles: true }));
  call(1, "card.list", { identity: "alpha", repo: "sample" }).respond([first, second]);
  await settle();
  expect(host.textContent).not.toContain(other.title);
  expect(document.activeElement).toBe(filter);

  button("#51 Draft outline").click();
  const late = call(2, "card.show", { identity: "alpha", card: 51 });
  button("#52 Review outline").click();
  call(3, "card.show", { identity: "alpha", card: 52 }).respond({
    ...detail(second, "Check the examples."),
    blocked_by: [51, 53],
    link: {
      title: "Review examples", role: "refs", state: "open", issue,
      body_off_allowlist: false, comments_cut: 0, comments_off_allowlist: 0,
      fetched_ms: 1, updated_at: "",
    },
  });
  await settle();
  expect(late.init.signal?.aborted).toBe(true);
  late.respond(detail(first, "An obsolete preview"));
  await settle();

  const preview = find(".preview");
  expect(preview.textContent).toContain("#52 Review outline");
  expect(preview.textContent).toContain("Check the examples.");
  expect(preview.textContent).toContain("#51, #53");
  expect(preview.textContent).toContain("Review examples");
  expect(find<HTMLAnchorElement>(".preview a").href).toBe(issue);
  expect(preview.textContent).not.toContain("An obsolete preview");
  expect(document.activeElement).toBe(find("#preview-heading"));
  button("Close detail").click();
  expect(document.activeElement).toBe(button("#52 Review outline"));
});

test("discards_late_lists_and_details_when_the_scope_changes", async () => {
  const old = row(8, "Old identity card", "Backlog", 1, "sample");
  const current = row(8, "Current identity card", "Ready", 1);
  connect("alpha");
  call(0, "card.list", { identity: "alpha" }).respond([old]);
  await settle();
  button("#8 Old identity card").click();
  const oldSelection = call(1, "card.show", { identity: "alpha", card: 8 });

  const filter = find<HTMLSelectElement>("select");
  filter.value = "sample";
  filter.dispatchEvent(new Event("change", { bubbles: true }));
  const oldFilter = call(2, "card.list", { identity: "alpha", repo: "sample" });
  filter.value = "";
  filter.dispatchEvent(new Event("change", { bubbles: true }));
  call(3, "card.list", { identity: "alpha" }).respond([old]);
  await settle();
  oldFilter.respond([row(80, "Obsolete filter result", "Backlog", 1)]);
  await settle();
  expect(host.textContent).not.toContain("Obsolete filter result");

  button("#8 Old identity card").click();
  const oldIdentity = call(4, "card.show", { identity: "alpha", card: 8 });
  button("Change connection").click();
  expect(host.textContent).not.toContain(old.title);
  expect(host.querySelector(".preview")).toBeNull();
  connect("beta");
  call(5, "card.list", { identity: "beta" }).respond([current]);
  await settle();
  expect(Array.from(find<HTMLSelectElement>("select").options, (option) => option.value)).toEqual([""]);
  button("#8 Current identity card").click();
  call(6, "card.show", { identity: "beta", card: 8 }).respond(detail(current, "Current details"));
  await settle();

  oldIdentity.respond(detail(old, "Private old details"));
  oldSelection.fail(401);
  await settle();
  expect(host.textContent).not.toContain("Private old details");
  expect(host.textContent).not.toContain(old.title);
  expect(find(".preview").textContent).toContain("Current details");
});

test("retries_rejected_credentials_and_renders_untrusted_content_as_text", async () => {
  const initialUrl = location.href;
  const replacement = crypto.randomUUID();
  const task = row(2, "Read the issue", "Verify", 1);
  connect("alpha");
  call(0, "card.list", { identity: "alpha" }).fail(401);
  await settle();

  expect(find("[role=alert]").textContent).toContain("token was rejected");
  expect(host.querySelector(".columns")).toBeNull();
  const password = find<HTMLInputElement>("input[type=password]");
  expect(password.value).toBe("");
  expect(document.activeElement).toBe(password);
  password.value = replacement;
  button("Retry").click();
  call(1, "card.list", { identity: "alpha" }).respond([task]);
  await settle();
  button("#2 Read the issue").click();

  const body = "Example <b>markup</b>\nnext line";
  const title = "<img src=missing alt=synthetic>";
  const issue = "javascript:void(0)";
  call(2, "card.show", { identity: "alpha", card: 2 }).respond({
    ...detail(task, body),
    link: {
      title, role: "refs", state: "open", issue,
      body_off_allowlist: true, comments_cut: 0, comments_off_allowlist: 0,
      fetched_ms: 1, updated_at: "",
    },
  });
  await settle();
  const preview = find(".preview");
  expect(preview.textContent).toContain(body);
  expect(preview.textContent).toContain(title);
  expect(preview.textContent).toContain(issue);
  expect(preview.querySelector("b, img, a")).toBeNull();

  for (const [index, request] of calls.entries()) {
    const bearer = index === 0 ? token : replacement;
    expect(request.url).toBe("/rpc");
    expect(request.init).toMatchObject({
      method: "POST", mode: "same-origin", credentials: "omit", redirect: "error", cache: "no-store",
    });
    expect(new Headers(request.init.headers).get("Authorization")).toBe(`Bearer ${bearer}`);
    expect(String(request.init.body)).not.toContain(bearer);
    expect(host.innerHTML).not.toContain(bearer);
  }
  expect(location.href).toBe(initialUrl);
  expect(localStorage.length).toBe(0);
  expect(sessionStorage.length).toBe(0);
  expect(document.cookie).toBe("");

  unmount();
  unmount = render(() => <BoardApp />, host);
  expect(calls).toHaveLength(3);
  expect(find<HTMLInputElement>("input[type=password]").value).toBe("");
  expect(host.querySelector(".columns")).toBeNull();
});

test("refreshes_only_while_visible_and_keeps_the_selected_card", async () => {
  vi.useFakeTimers();
  const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
  const task = row(28, "Review fixtures", "Ready", 1);
  const changeVisibility = (state: DocumentVisibilityState) => {
    visibility.mockReturnValue(state);
    document.dispatchEvent(new Event("visibilitychange"));
  };

  connect("alpha");
  await vi.advanceTimersByTimeAsync(90_000);
  expect(calls).toHaveLength(0);
  changeVisibility("visible");
  call(0, "card.list", { identity: "alpha" }).respond([task]);
  await vi.advanceTimersByTimeAsync(0);
  button("#28 Review fixtures").click();
  call(1, "card.show", { identity: "alpha", card: 28 }).respond(detail(task, "Preview one"));
  await vi.advanceTimersByTimeAsync(0);

  await vi.advanceTimersByTimeAsync(29_999);
  expect(calls).toHaveLength(2);
  await vi.advanceTimersByTimeAsync(1);
  const pendingList = call(2, "card.list", { identity: "alpha" });
  const pendingDetail = call(3, "card.show", { identity: "alpha", card: 28 });
  changeVisibility("hidden");
  expect(pendingList.init.signal?.aborted).toBe(true);
  expect(pendingDetail.init.signal?.aborted).toBe(true);
  await vi.advanceTimersByTimeAsync(90_000);
  expect(calls).toHaveLength(4);

  changeVisibility("visible");
  call(4, "card.list", { identity: "alpha" }).respond([{ ...task }]);
  call(5, "card.show", { identity: "alpha", card: 28 }).respond(detail(task, "Preview two"));
  await vi.advanceTimersByTimeAsync(0);
  expect(find(".preview").textContent).toContain("Preview two");
  expect(button("#28 Review fixtures").getAttribute("aria-pressed")).toBe("true");
  expect(document.activeElement).toBe(find("#preview-heading"));

  pendingDetail.respond(detail(task, "Obsolete background response"));
  await vi.advanceTimersByTimeAsync(0);
  expect(find(".preview").textContent).toContain("Preview two");
});

test("retries_failed_reads_and_rejects_a_timed_out_response", async () => {
  vi.useFakeTimers();
  const task = row(16, "Prepare notes", "Ready", 1);
  connect("alpha");
  const stalled = call(0, "card.list", { identity: "alpha" });
  await vi.advanceTimersByTimeAsync(10_000);
  expect(stalled.init.signal?.aborted).toBe(true);
  expect(find("[role=alert]").textContent).toContain("timed out");
  button("Retry").click();
  call(1, "card.list", { identity: "alpha" }).respond([task]);
  stalled.respond([row(27, "Timed out list", "Done", 1)]);
  await vi.advanceTimersByTimeAsync(0);
  expect(host.textContent).not.toContain("Timed out list");

  button("#16 Prepare notes").click();
  call(2, "card.show", { identity: "alpha", card: 16 }).fail(500);
  await vi.advanceTimersByTimeAsync(0);
  expect(find(".preview [role=alert]").textContent).toContain("Could not read");
  button("Retry").click();
  call(3, "card.show", { identity: "alpha", card: 16 }).respond(detail(task, "Recovered preview"));
  await vi.advanceTimersByTimeAsync(0);
  expect(find(".preview").textContent).toContain("Recovered preview");
});
