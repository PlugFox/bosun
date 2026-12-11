import { render } from "solid-js/web";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { BoardApp } from "../src/board";
import * as dashboardRpc from "../src/rpc";
import type { UsageMethod } from "../src/rpc";
import { NOTIFICATION_HISTORY_LIMIT } from "../src/wire";
import type {
  BoardRpc, CardBlockerNode, CardDetail, CardListRow, CardPageParams, CardPageRow, CardReadyPreview, ChannelStatus, CleanupEntry, IdentityModelDefaultEditParams,
  IdentityModelDefaultPreview, IdentityModelDefaultView, LintFinding, Overview, Pace, ProgressBatchVerification, Reflect,
  NotificationHistoryEntry, RepoOverview, RepoSettingsView, TelegramHealth, UsageReport,
} from "../src/wire";

type TestRpc = BoardRpc & {
  board: { params: Pick<CardPageParams, "identity" | "repo" | "search">; result: CardPageRow[] };
};
type Method = Exclude<keyof TestRpc, "hello">;
type RequestBody = {
  [Name in Method]: { jsonrpc: string; id: number; method: Name; params: TestRpc[Name]["params"] };
}[Method];

interface Call {
  url: RequestInfo | URL;
  init: RequestInit;
  body: RequestBody;
  respond: (result: TestRpc[Method]["result"]) => void;
  refuse: (code: number, data?: LintFinding[]) => void;
  fail: (status: number) => void;
  lose: () => void;
}

interface SessionCall {
  init: RequestInit;
  respond: () => void;
}

let calls: Call[];
let sessions: SessionCall[];
let host: HTMLDivElement;
let unmount: () => void;
let token: string;
let resizeBoard: (wide: boolean) => void;
let rawPages: boolean;
let boardRequests: Call[];
let fixtureRepositories: Map<string, Set<string>>;

// jsdom reflects the open attribute but leaves the native modal methods unimplemented.
HTMLDialogElement.prototype.showModal = function () { this.open = true; };
HTMLDialogElement.prototype.close = function () { this.open = false; };

beforeEach(() => {
  calls = [];
  sessions = [];
  rawPages = false;
  boardRequests = [];
  fixtureRepositories = new Map();
  token = crypto.randomUUID();
  const viewport = Object.assign(new EventTarget(), { matches: true });
  vi.stubGlobal("matchMedia", () => viewport);
  resizeBoard = (wide) => {
    viewport.matches = wide;
    viewport.dispatchEvent(new Event("change"));
  };
  vi.stubGlobal("fetch", (url: RequestInfo | URL, init: RequestInit) => {
    if (url === "/session") {
      return new Promise<Response>((resolve) => {
        sessions.push({ init, respond: () => resolve(new Response(null, { status: 204 })) });
      });
    }
    const body: RequestBody = JSON.parse(String(init.body));
    return new Promise<Response>((resolve, reject) => {
      const call: Call = {
        url,
        init,
        body,
        respond: (result) => resolve(new Response(JSON.stringify({
          jsonrpc: "2.0", id: body.id, result,
        }))),
        refuse: (code, data) => resolve(new Response(JSON.stringify({
          jsonrpc: "2.0", id: body.id, error: { code, data },
        }))),
        fail: (status) => resolve(new Response(null, { status })),
        lose: () => reject(new TypeError("Synthetic network error")),
      };
      if (body.method === "card.page" && !rawPages) recordBoardPage(call, body.params);
      else calls.push(call);
    });
  });
  host = document.createElement("div");
  document.body.append(host);
  window.history.replaceState(null, "", "#board");
  unmount = render(() => <BoardApp />, host);
});

// Existing dialog, write and polling tests drive each first-page refresh as one fixture.
// Paging tests below use the individual RPC requests and supply their own continuations.
function recordBoardPage(request: Call, params: CardPageParams) {
  expect(params.cursor).toBeUndefined();
  if (params.column === "Backlog") {
    const pages: Call[] = [];
    boardRequests = pages;
    const { identity, repo, search } = params;
    calls.push({
      ...request,
      body: { ...request.body, method: "board", params: { identity, repo, search } },
      respond: (result) => {
        const rows = result as CardPageRow[];
        const names = fixtureRepositories.get(identity) ?? new Set<string>();
        for (const row of rows) if (row.repo) names.add(row.repo);
        fixtureRepositories.set(identity, names);
        for (const page of pages) {
          if (page.body.method !== "card.page") throw new Error("Expected a page request");
          const { column, repo, search, limit, include_repositories } = page.body.params;
          const matches = rows.filter((row) => row.column === column && (!repo || row.repo === repo) && matchesSearch(row, search));
          page.respond({
            rows: matches.slice(0, limit), total: matches.length,
            repositories: include_repositories ? [...names].sort() : undefined,
          });
        }
      },
      fail: (status) => pages.forEach((page) => page.fail(status)),
      lose: () => pages.forEach((page) => page.lose()),
    });
  }
  boardRequests.push(request);
}

function matchesSearch(row: CardPageRow, search?: string | null) {
  const term = search?.toLowerCase() ?? "";
  const id = /^(?:c-)?(\d+)$/.exec(term)?.[1];
  return id !== undefined ? row.card === Number(id) : row.title.toLowerCase().includes(term);
}

afterEach(() => {
  unmount();
  host.remove();
  window.history.replaceState(null, "", window.location.pathname);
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
    .find((candidate) => !(candidate.closest("dialog") && candidate.closest("[hidden]"))
      && (candidate.getAttribute("aria-label")
      ?? candidate.querySelector(".card-heading")?.textContent?.trim()
      ?? candidate.textContent?.trim()) === label);
  expect(element, label).toBeDefined();
  return element!;
}

function connect(identity: string, bearer = token) {
  find<HTMLInputElement>("input:not([type])").value = identity;
  find<HTMLInputElement>("input[type=password]").value = bearer;
  find<HTMLFormElement>("form").requestSubmit();
}

function call<Name extends Method>(index: number, method: Name, params: TestRpc[Name]["params"]): Call {
  const request = calls[index];
  expect(request?.body).toMatchObject({ jsonrpc: "2.0", method, params });
  expect(request.body.params).toEqual(params);
  return request;
}

function newCardCall(index: number, params: Omit<BoardRpc["card.new"]["params"], "request_key">) {
  const request = calls[index];
  if (request?.body.method !== "card.new") throw new Error(`Expected card.new at request ${index}`);
  const key = request.body.params.request_key;
  expect(key).toMatch(/^[0-9a-f]{32}$/);
  return { ...call(index, "card.new", { ...params, request_key: key }), key };
}

function settle() {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

function editFields(title: string, body: string) {
  input(".editor input", title);
  input(".editor textarea", body);
}

function input(selector: string, value: string) {
  const field = find<HTMLInputElement | HTMLTextAreaElement>(selector);
  field.value = value;
  field.dispatchEvent(new Event("input", { bubbles: true }));
  return field;
}

function dialog() {
  return find<HTMLDialogElement>("dialog[open]");
}

function press(key: string, shiftKey = false) {
  document.activeElement?.dispatchEvent(new KeyboardEvent("keydown", { key, shiftKey, bubbles: true, cancelable: true }));
}

function tapBackdrop() {
  dialog().dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
  dialog().dispatchEvent(new MouseEvent("click", { bubbles: true, detail: 1 }));
}

function submitEditor() {
  const form = find<HTMLFormElement>(".editor");
  form.dispatchEvent(new SubmitEvent("submit", { bubbles: true, cancelable: true }));
}

test("opens Dashboard first and keeps Kanban as the second navigation link", async () => {
  unmount();
  window.history.replaceState(null, "", window.location.pathname);
  unmount = render(() => <BoardApp />, host);
  connect("alpha");

  const [dashboard, kanban] = host.querySelectorAll<HTMLAnchorElement>(".dashboard-nav > a");
  expect([dashboard?.textContent, kanban?.textContent]).toEqual(["Dashboard", "Kanban"]);
  expect(find("h1").textContent).toBe("Dashboard");
  expect(dashboard.getAttribute("aria-current")).toBe("page");
  expect(location.hash).toBe("");

  kanban.click();
  await settle();
  expect(location.hash).toBe("#board");
  expect(kanban.getAttribute("aria-current")).toBe("page");
  expect(find("h1").textContent).toBe("Kanban");
  expect(document.activeElement).toBe(find("h1"));

  window.history.back();
  await vi.waitFor(() => expect(dashboard.getAttribute("aria-current")).toBe("page"));
  expect(location.hash).toBe("");
  expect(find("h1").textContent).toBe("Dashboard");
});

test("focuses and contains the keyboard in a clean creation dialog", async () => {
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([]);
  await settle();
  const trigger = button("New card");
  const open = () => { trigger.focus(); trigger.click(); };
  open();
  expect(dialog().getAttribute("aria-labelledby")).toBe("card-dialog-heading");
  expect(find("#card-dialog-heading").textContent).toBe("New card");
  const title = find<HTMLInputElement>(".editor input");
  expect(document.activeElement).toBe(title);
  expect(title.labels?.[0]?.textContent).toContain("Title");
  button("Close").focus();
  press("Tab", true);
  expect(document.activeElement).toBe(button("Cancel"));
  press("Tab");
  expect(document.activeElement).toBe(button("Close"));
  press("Escape");
  await settle();
  expect(host.querySelector("dialog")).toBeNull();
  expect(document.activeElement).toBe(trigger);

  open();
  find(".dialog-content").click();
  expect(dialog().open).toBe(true);
  tapBackdrop();
  await settle();
  expect(document.activeElement).toBe(trigger);

  open();
  expect(dialog().dispatchEvent(new Event("cancel", { cancelable: true }))).toBe(false);
  await settle();
  expect(host.querySelector("dialog")).toBeNull();
  expect(document.activeElement).toBe(trigger);
});

test("asks before discarding a dirty dialog and keeps the draft and focus", async () => {
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([]);
  await settle();
  window.history.replaceState(null, "", "#board");
  window.dispatchEvent(new HashChangeEvent("hashchange"));
  button("New card").click();
  editFields("Synthetic draft", "Keep these details");
  const repo = input(".editor input:not([required])", "sample");
  repo.focus();
  const board = find<HTMLAnchorElement>('nav a[href="#board"]');
  const blurAndTapBackdrop = () => { repo.blur(); tapBackdrop(); };
  for (const dismiss of [blurAndTapBackdrop, () => press("Escape"), () => button("Close").click(), () => board.click()]) {
    dismiss();
    expect(dialog().getAttribute("aria-labelledby")).toBe("discard-heading");
    expect(find("#discard-heading").textContent).toBe("Discard unsaved changes?");
    expect(document.activeElement).toBe(button("Keep editing"));
    button("Keep editing").click();
    expect(document.activeElement).toBe(repo);
    expect(find<HTMLInputElement>(".editor input").value).toBe("Synthetic draft");
    expect(find<HTMLTextAreaElement>(".editor textarea").value).toBe("Keep these details");
    expect(repo.value).toBe("sample");
  }

  const usage = find<HTMLAnchorElement>('nav a[href="#usage"]');
  usage.click();
  expect(location.hash).toBe("#board");
  button("Discard changes").click();
  await settle();
  expect(location.hash).toBe("#usage");
  expect(host.querySelector("dialog")).toBeNull();
  expect(document.activeElement).toBe(find("h1"));
  expect(sessions).toHaveLength(0);
});

test("creates and edits a card then refreshes the board and dialog", async () => {
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([]);
  await settle();
  expect(sessions).toHaveLength(0);

  button("New card").click();
  editFields("Synthetic draft", "Plan the checks");
  input(".editor input:not([required])", "sample");
  button("Create in Backlog").click();
  expect(button("Create in Backlog").disabled).toBe(true);
  expect(button("Refresh board").disabled).toBe(true);
  submitEditor();
  expect(sessions).toHaveLength(1);
  expect(calls).toHaveLength(1);
  expect(sessions[0].init).toMatchObject({
    method: "POST", credentials: "same-origin", mode: "same-origin",
    headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
    body: "{}",
  });
  sessions[0].respond();
  await settle();

  const creation = newCardCall(1, {
    identity: "alpha", repo: "sample", title: "Synthetic draft", body: "Plan the checks",
  });
  expect(creation.url).toBe("/rpc");
  expect(creation.init).toMatchObject({
    credentials: "same-origin", headers: { Authorization: `Bearer ${token}` },
  });
  expect(host.textContent).not.toContain("Synthetic draft");
  submitEditor();
  expect(calls).toHaveLength(2);
  creation.respond({ card: 12, warnings: [] });
  await settle();
  expect(host.querySelector("dialog")).toBeNull();
  expect(document.activeElement).toBe(button("New card"));
  const original = row(12, "Synthetic draft", "Backlog", 1, "sample");
  call(2, "board", { identity: "alpha" }).respond([original]);
  await settle();
  button("#12 Synthetic draft").click();
  call(3, "card.show", { identity: "alpha", card: 12 }).respond(detail(original, "Plan the checks"));
  await settle();

  button("Edit card").click();
  expect(find<HTMLInputElement>(".editor input").value).toBe("Synthetic draft");
  expect(find<HTMLTextAreaElement>(".editor textarea").value).toBe("Plan the checks");
  editFields("Edited draft", "Run the checks");
  button("Save changes").click();
  const update = call(4, "card.edit", {
    identity: "alpha", card: 12, title: "Edited draft", body: "Run the checks",
  });
  expect(sessions).toHaveLength(1);
  expect(find(".preview h2").textContent).toContain("Synthetic draft");
  update.respond({ card: 12, edit_pending: false });
  await settle();
  const edited = { ...original, title: "Edited draft" };
  call(5, "board", { identity: "alpha" }).respond([edited]);
  call(6, "card.show", { identity: "alpha", card: 12 }).respond(detail(edited, "Run the checks"));
  await settle();
  expect(columnCards("Backlog")).toEqual(["#12 Edited draft"]);
  expect(find(".preview .card-text").textContent).toBe("Run the checks");
  expect(host.querySelector(".editor")).toBeNull();
  press("Escape");
  expect(host.querySelector("dialog")).toBeNull();
});

test("requires_separate_ready_confirmation_and_keeps_the_card_on_lint_refusal", async () => {
  const original = row(12, "Draft card", "Backlog", 1, "sample");
  window.history.replaceState(null, "", "#card-12");
  window.dispatchEvent(new HashChangeEvent("hashchange"));
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([]);
  call(1, "card.show", { identity: "alpha", card: 12 }).respond(detail(original, "Missing contract"));
  await settle();

  button("Move to Ready").click();
  await settle();
  expect(sessions).toHaveLength(0);
  expect(calls).toHaveLength(2);
  button("Cancel").click();
  expect(host.querySelector("[aria-label='Confirm move to Ready']")).toBeNull();
  expect(calls).toHaveLength(2);
  button("Move to Ready").click();
  button("Confirm move to Ready").click();
  sessions[0].respond();
  await settle();
  call(2, "card.move", { identity: "alpha", card: 12, column: "Ready" })
    .refuse(-32002, [{ severity: "error", message: "Missing contract <example>" }]);
  await settle();
  expect(find("[role=alert]").textContent).toContain("error Missing contract <example>");
  expect(host.querySelector("example")).toBeNull();
  expect(columnCards("Backlog")).toEqual([]);
  expect(columnCards("Ready")).toEqual([]);
  expect(calls).toHaveLength(3);

  button("Move to Ready").click();
  expect(calls).toHaveLength(3);
  button("Confirm move to Ready").click();
  call(3, "card.move", { identity: "alpha", card: 12, column: "Ready" })
    .respond({ card: 12, warnings: [{ severity: "warning", message: "Review the reference" }] });
  await settle();
  const ready = { ...original, column: "Ready" };
  call(4, "board", { identity: "alpha" }).respond([ready]);
  call(5, "card.show", { identity: "alpha", card: 12 }).respond(detail(ready, "Contract"));
  await settle();
  expect(find(".write-feedback[role=status]").textContent).toContain("warning Review the reference");
  expect(columnCards("Ready")).toEqual(["#12 Draft card"]);
});

test("reuses the same creation key after a lost response only on explicit retry", async () => {
  vi.useFakeTimers();
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([]);
  await vi.advanceTimersByTimeAsync(0);
  button("New card").click();
  editFields("Possibly saved", "Synthetic body");
  button("Create in Backlog").click();
  sessions[0].respond();
  await vi.advanceTimersByTimeAsync(0);
  const params = { identity: "alpha", title: "Possibly saved", body: "Synthetic body" };
  const original = newCardCall(1, params);
  original.lose();
  await vi.advanceTimersByTimeAsync(0);
  expect(find("[role=alert]").textContent).toContain("The write outcome is unknown.");
  const title = find<HTMLInputElement>(".editor input");
  expect(title.value).toBe("Possibly saved");
  expect(title.readOnly).toBe(true);
  expect(calls).toHaveLength(2);
  await vi.advanceTimersByTimeAsync(30_000);
  call(2, "board", { identity: "alpha" })
    .respond([row(13, "Possibly saved", "Backlog", 1)]);
  await vi.advanceTimersByTimeAsync(0);
  expect(columnCards("Backlog")).toEqual(["#13 Possibly saved"]);
  expect(calls.filter(({ body }) => body.method === "card.new")).toHaveLength(1);
  button("Create in Backlog").click();
  const retry = newCardCall(3, params);
  expect(retry.key).toBe(original.key);
  retry.respond({ card: 13, warnings: [] });
  await vi.advanceTimersByTimeAsync(0);
  expect(host.querySelector("dialog")).toBeNull();
  expect(sessions).toHaveLength(1);
});

test("an_expired_browser_session_requires_another_user_submission", async () => {
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([]);
  await settle();
  button("New card").click();
  editFields("Synthetic draft", "");
  button("Create in Backlog").click();
  sessions[0].respond();
  await settle();
  const params = { identity: "alpha", title: "Synthetic draft", body: "" };
  const expired = newCardCall(1, params);
  expired.fail(401);
  await settle();
  expect(find("[role=alert]").textContent).toContain("The browser session expired.");
  expect(find<HTMLInputElement>(".editor input").value).toBe("Synthetic draft");
  expect(calls).toHaveLength(2);
  expect(sessions).toHaveLength(1);
  button("Create in Backlog").click();
  expect(sessions).toHaveLength(2);
  sessions[1].respond();
  await settle();
  const refused = newCardCall(2, params);
  expect(refused.key).toBe(expired.key);
  refused.refuse(-32602, []);
  await settle();
  expect(find<HTMLInputElement>(".editor input").value).toBe(params.title);
  input(".editor textarea", "Corrected draft");
  button("Create in Backlog").click();
  const accepted = newCardCall(3, { ...params, body: "Corrected draft" });
  expect(accepted.key).toBe(expired.key);
  accepted.respond({ card: 12, warnings: [] });
  await settle();
  call(4, "board", { identity: "alpha" }).respond([row(12, "Synthetic draft", "Backlog", 1)]);
  await settle();
  expect(columnCards("Backlog")).toEqual(["#12 Synthetic draft"]);
});

test("preserves an edit through validation, an in-flight save and a refused write", async () => {
  const original = row(12, "Original title", "Backlog", 1);
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([original]);
  await settle();
  button("#12 Original title").click();
  call(1, "card.show", { identity: "alpha", card: 12 }).respond(detail(original, "Original body"));
  await settle();
  button("Edit card").click();
  editFields("", "Unsaved body");
  const title = find<HTMLInputElement>(".editor input");
  const body = find<HTMLTextAreaElement>(".editor textarea");
  expect(document.activeElement).toBe(title);
  button("Save changes").click();
  expect(title.validity.valueMissing).toBe(true);
  expect(sessions).toHaveLength(0);
  expect(body.value).toBe("Unsaved body");

  input(".editor input", "Edited title");
  body.focus();
  button("Save changes").click();
  expect(body.readOnly).toBe(true);
  press("Escape");
  tapBackdrop();
  expect(host.querySelector("#discard-heading")).toBeNull();
  expect(document.activeElement).toBe(body);
  sessions[0].respond();
  await settle();
  const update = { identity: "alpha", card: 12, title: "Edited title", body: "Unsaved body" };
  call(2, "card.edit", update).refuse(-32602, []);
  await settle();
  expect(find("dialog [role=alert]").textContent).toContain("refused the board change");
  expect(title.value).toBe("Edited title");
  expect(body.value).toBe("Unsaved body");
  expect(body.readOnly).toBe(false);
  button("Save changes").click();
  call(3, "card.edit", update).respond({ card: 12, edit_pending: false });
  await settle();
  expect(sessions).toHaveLength(1);
  expect(document.activeElement).toBe(button("Edit card"));
  expect(host.querySelector(".editor, .write-feedback")).toBeNull();
  tapBackdrop();
  expect(host.querySelector("dialog")).toBeNull();
});

test("renders_the_six_kanban_columns", async () => {
  expect(calls).toHaveLength(0);
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([
    row(29, "First in the inbox", "Backlog", 2),
    row(4, "Second in the inbox", "Backlog", 5),
    row(12, "In the same rank", "Backlog", 5),
    row(9, "Draft checks", "In progress", 1, "sample"),
    row(17, "Already reviewed", "Done", 1, "sample"),
  ]);
  await settle();

  const columns = Array.from(host.querySelectorAll(".columns section"));
  expect(columns.map((column) => column.querySelector("h2")?.textContent)).toEqual([
    "Backlog", "Ready", "Attention", "Running", "Verify", "Done",
  ]);
  expect(columns.map((column) => Array.from(column.querySelectorAll(".card-heading"), (card) => card.textContent)))
    .toEqual([
      ["#29 First in the inbox", "#4 Second in the inbox", "#12 In the same rank"],
      [],
      [],
      ["#9 Draft checks"],
      [],
      ["#17 Already reviewed"],
    ]);
  expect(columns.map((column) => column.querySelector(".column-count")?.textContent)).toEqual([
    "3 of 3", "0 of 0", "0 of 0", "1 of 1", "0 of 0", "1 of 1",
  ]);
  expect(columns[2].querySelector(".column-empty")?.textContent).toBe("No cards");
});

function columnCards(column: string) {
  const slug = column.toLowerCase().replaceAll(" ", "-");
  return Array.from(host.querySelectorAll(`[aria-labelledby="column-${slug}"] .card-heading`),
    (card) => card.textContent);
}

function answerPages(from: number, rows: CardPageRow[]) {
  for (const request of calls.slice(from)) {
    if (request.body.method === "card.page") request.respond(fixturePage(request.body.params, rows));
  }
}

function fixturePage(params: CardPageParams, rows: CardPageRow[]): BoardRpc["card.page"]["result"] {
  const { archived, column, cursor, include_repositories, label, limit = 50, repo, search } = params;
  const offset = cursor ? Number(cursor.split("-").at(-1)) : 0;
  const matching = rows.filter((row) => !!archived === (row.archived_ms != null)
    && (!column || row.column === column) && (!repo || row.repo === repo)
    && (label == null || row.labels.includes(label)) && matchesSearch(row, search));
  matching.sort((a, b) => {
    if (a.column === "Done" && b.column === "Done") {
      return (b.completed_ms ?? -1) - (a.completed_ms ?? -1) || b.card - a.card;
    }
    if (a.column !== b.column && (a.column === "Done" || b.column === "Done")) return a.column === "Done" ? 1 : -1;
    return a.rank - b.rank || a.card - b.card;
  });
  const end = offset + limit;
  return {
    rows: matching.slice(offset, end), total: matching.length,
    next_cursor: end < matching.length ? `fixture-${end}` : undefined,
    repositories: include_repositories && !cursor ? [...new Set(rows.flatMap((row) => row.repo ? [row.repo] : []))].sort() : undefined,
  };
}

test("coalesces identical dashboard reads without crossing scope", async () => {
  rawPages = true;
  const connection = { identity: "alpha", token };
  const signal = new AbortController().signal;
  const params = { identity: "alpha", repo: "sample", cursor: "fixture-50", limit: 50 };
  const scopes: [dashboardRpc.DashboardConnection, CardPageParams][] = [
    [connection, params],
    [{ ...connection }, params], // Reconnect using the same credentials.
    [{ ...connection, token: "replacement-token" }, params],
    [{ ...connection, identity: "beta" }, { ...params, identity: "beta" }],
    [connection, { ...params, repo: "standby" }],
    [connection, { ...params, cursor: "fixture-100" }],
    [connection, { identity: "alpha", repo: "sample", limit: 50 }],
    [connection, { ...params, cursor: null }],
    [connection, { ...params, label: "run:fixture" }],
    [connection, { ...params, limit: 20 }],
  ];
  const results = scopes.map(([scope, query]) => dashboardRpc.boardRpc(scope, "card.page", query, signal));
  const same = dashboardRpc.boardRpc(connection, "card.page", {
    cursor: params.cursor, limit: 50, identity: "alpha", repo: "sample", search: undefined,
  }, signal);
  const status = dashboardRpc.boardRpc(connection, "status.overview", { identity: "alpha" }, signal);
  const pace = dashboardRpc.boardRpc(connection, "tokens.pace", { identity: "alpha" }, signal);

  expect(calls).toHaveLength(scopes.length + 2);
  const pages = scopes.map(([scope, query], index) => {
    const request = call(index, "card.page", query);
    expect(request.init.headers).toMatchObject({ Authorization: `Bearer ${scope.token}` });
    const page = { rows: [row(index + 1, `Scoped page ${index}`, "Ready", 0, query.repo ?? undefined)], total: 1 };
    request.respond(page);
    return page;
  });
  call(scopes.length, "status.overview", { identity: "alpha" }).respond(USAGE_STATUS);
  call(scopes.length + 1, "tokens.pace", { identity: "alpha" }).respond(USAGE_PACE);
  await expect(Promise.all(results)).resolves.toEqual(pages);
  await expect(same).resolves.toEqual(pages[0]);
  await expect(status).resolves.toEqual(USAGE_STATUS);
  await expect(pace).resolves.toEqual(USAGE_PACE);
});

test("keeps the shared dashboard read alive for its remaining consumer", async () => {
  rawPages = true;
  const connection = { identity: "alpha", token };
  const params = { identity: "alpha", repo: "sample", column: "Ready", limit: 50 };
  const first = new AbortController();
  const second = new AbortController();
  const abandoned = dashboardRpc.boardRpc(connection, "card.page", params, first.signal);
  const kept = dashboardRpc.boardRpc(connection, "card.page", params, second.signal);
  expect(calls).toHaveLength(1);
  first.abort();
  await expect(abandoned).rejects.toBe(first.signal.reason);
  expect(calls[0].init.signal?.aborted).toBe(false);
  const page = { rows: [], total: 0 };
  calls[0].respond(page);
  await expect(kept).resolves.toEqual(page);

  // A settled read gets a new fetch. Both consumers can abandon it without waiting for transport.
  const third = new AbortController();
  const fourth = new AbortController();
  const abandonedAgain = dashboardRpc.boardRpc(connection, "card.page", params, third.signal);
  const last = dashboardRpc.boardRpc(connection, "card.page", params, fourth.signal);
  expect(calls).toHaveLength(2);
  third.abort();
  expect(calls[1].init.signal?.aborted).toBe(false);
  fourth.abort();
  expect(calls[1].init.signal?.aborted).toBe(true);
  await expect(abandonedAgain).rejects.toBe(third.signal.reason);
  await expect(last).rejects.toBe(fourth.signal.reason);

  const failed = dashboardRpc.boardRpc(connection, "card.page", params, second.signal);
  const alsoFailed = dashboardRpc.boardRpc(connection, "card.page", params, second.signal);
  expect(calls).toHaveLength(3);
  calls[1].respond(page); // Even a transport that ignores abort cannot retire its replacement.
  await settle();
  const stillPending = dashboardRpc.boardRpc(connection, "card.page", params, second.signal);
  expect(calls).toHaveLength(3);
  calls[2].fail(503);
  const failures = await Promise.allSettled([failed, alsoFailed, stillPending]);
  expect(failures.map(({ status }) => status)).toEqual(["rejected", "rejected", "rejected"]);
  const retry = dashboardRpc.boardRpc(connection, "card.page", params, second.signal);
  expect(calls).toHaveLength(4);
  calls[3].respond(page);
  await expect(retry).resolves.toEqual(page);
});

test("sends each write and refreshes without joining a pre-write dashboard read", async () => {
  const connection = { identity: "alpha", token };
  const signal = new AbortController().signal;
  const params = { identity: "alpha", card: 1 };
  const before = dashboardRpc.boardRpc(connection, "card.show", params, signal);
  const edit = { ...params, title: "Edited title" };
  const writes = [dashboardRpc.boardWrite(connection, "card.edit", edit, signal),
    dashboardRpc.boardWrite(connection, "card.edit", edit, signal)];
  expect(calls).toHaveLength(3);
  call(1, "card.edit", edit).respond({ card: 1, edit_pending: false });
  call(2, "card.edit", edit).respond({ card: 1, edit_pending: false });
  await Promise.all(writes);

  const after = dashboardRpc.boardRpc(connection, "card.show", params, signal);
  const edited = detail(row(1, edit.title, "Ready", 1), "Synthetic details");
  const original = detail(row(1, "Original title", "Ready", 1), "Synthetic details");
  call(3, "card.show", params).respond(edited);
  await expect(after).resolves.toEqual(edited);
  call(0, "card.show", params).respond(original);
  await expect(before).resolves.toEqual(original);
});

test("caps Done at fifty and finds older and archived cards in paged history", async () => {
  rawPages = true;
  const done = Array.from({ length: 282 }, (_, index) => ({
    ...row(index + 1, `Completion ${index + 1}`, "Done", index, "sample"),
    completed_ms: index + 1, updated_ms: index + 1,
  }));
  const oldest = done[0];
  const archived = { ...row(400, "Archived outline", "Backlog", 1, "retired"), archived_ms: 500 };
  let fixture: CardPageRow[] = [...done, archived];
  const base = { identity: "alpha", limit: 50 };
  connect("alpha");
  expect(find(".board-list [role=status]").textContent).toContain("Loading board");
  answerPages(0, fixture);
  await settle();

  const expected = done.slice(-50).reverse().map((row) => `#${row.card} ${row.title}`);
  expect(columnCards("Done")).toEqual(expected);
  expect(find('[data-column="done"] .column-count').textContent).toBe("50 of 282");
  expect(host.querySelector('[data-column="done"] .page-actions')).toBeNull();
  expect(Array.from(find<HTMLSelectElement>(".board-filters select").options, (option) => option.value))
    .toEqual(["", "retired", "sample"]);

  let next = calls.length;
  button("Refresh board").click();
  fixture = [{ ...oldest, title: "Edited oldest completion", updated_ms: 900 }, ...done.slice(1), archived];
  answerPages(next, fixture);
  await settle();
  expect(columnCards("Done")).toEqual(expected);

  next = calls.length;
  input('input[type="search"]', "C-1");
  answerPages(next, fixture);
  await settle();
  expect(columnCards("Done")).toEqual([]);
  expect(find('[data-column="done"] .column-count').textContent).toBe("0 of 1");

  next = calls.length;
  find<HTMLAnchorElement>('[data-column="done"] a').click();
  const historyParams = { ...base, column: "Done", include_repositories: true };
  call(next, "card.page", historyParams);
  answerPages(next, fixture);
  await settle();
  expect(find("h1").textContent).toBe("Done history");
  expect(find(".done-history .shown-count").textContent).toBe("Showing 50 of 282 cards");
  next = calls.length;
  button("Load more history").click();
  call(next, "card.page", { ...historyParams, cursor: "fixture-50" });
  answerPages(next, fixture);
  await settle();
  expect(find(".done-history .shown-count").textContent).toBe("Showing 100 of 282 cards");

  next = calls.length;
  const historySearch = 'label:not([hidden]) input[type="search"]';
  input(historySearch, "C-1");
  call(next, "card.page", { ...historyParams, search: "C-1" });
  answerPages(next, fixture);
  await settle();
  expect(find(".done-history .shown-count").textContent).toBe("Showing 1 of 1 card");
  expect(sessions).toHaveLength(0);
  const trigger = button("#1 Edited oldest completion");
  trigger.click();
  expect(location.hash).toBe("#history/card-1");
  const reopened = row(1, "Edited oldest completion", "Backlog", 1, "sample");
  call(next + 1, "card.show", { identity: "alpha", card: 1 })
    .respond(detail({ ...reopened, column: "Done" }, "Old completion"));
  await settle();
  expect(find<HTMLAnchorElement>(".card-link").hash).toBe("#history/card-1");
  button("Close").click();
  await settle();
  expect(location.hash).toBe("#history");
  expect(document.activeElement).toBe(trigger);

  next = calls.length;
  trigger.click();
  call(next++, "card.show", { identity: "alpha", card: 1 })
    .respond(detail({ ...reopened, column: "Done" }, "Old completion"));
  await settle();
  button("Move to Backlog").click();
  sessions[0].respond();
  await settle();
  call(next++, "card.move", { identity: "alpha", card: 1, column: "Backlog" }).respond({ card: 1, warnings: [] });
  await settle();
  fixture = [reopened, ...fixture.slice(1)];
  answerPages(next, fixture);
  call(next + 1, "card.show", { identity: "alpha", card: 1 }).respond(detail(reopened, "Reopened completion"));
  await settle();
  expect(dialog().textContent).toContain("Reopened completion");
  button("Close").click();
  await settle();
  expect(document.activeElement).toBe(find(historySearch));
  expect(find(".done-history").textContent).toContain("No matching cards.");
  expect(find<HTMLAnchorElement>(".done-history a").hash).toBe("#board");

  next = calls.length;
  input(historySearch, "400");
  const checkbox = find<HTMLInputElement>(".archive-filter input");
  checkbox.click();
  expect(calls[next].init.signal?.aborted).toBe(true);
  call(next + 1, "card.page", { ...base, archived: true, search: "400", include_repositories: true });
  answerPages(next, fixture);
  await settle();
  button("#400 Archived outline").click();
  call(next + 2, "card.show", { identity: "alpha", card: 400 })
    .respond({ ...detail(archived, "Archived body"), archived_ms: archived.archived_ms });
  await settle();
  expect(dialog().textContent).toContain("Archived body");
  expect(dialog().textContent).toContain("Backlog · Archived");
  expect(location.hash).toBe("#history/card-400?archived=1");
  expect(calls.filter(({ body }) => !["card.page", "card.show"].includes(body.method)).map(({ body }) => body.method))
    .toEqual(["card.move"]);
});

test.each(["success", "conflict"] as const)("refreshes history after a guarded archive (%s)", async (outcome) => {
  rawPages = true;
  resizeBoard(false);
  const done = Array.from({ length: 51 }, (_, index) => ({
    ...row(index + 1, `Completion ${index + 1}`, "Done", index, "sample"),
    completed_ms: index + 100,
  }));
  const oldest = done[0];
  const archivedOldest = { ...oldest, archived_ms: 500 };
  const legacy = { ...row(52, "Completion draft", "Ready", 1, "sample"), archived_ms: 500 };
  const fixture = [...done, legacy];
  connect("alpha");
  answerPages(0, fixture);
  await settle();

  let next = calls.length;
  find<HTMLAnchorElement>('[data-view="history"]').click();
  answerPages(next, fixture);
  await settle();
  next = calls.length;
  const repo = find<HTMLSelectElement>(".board-filters select");
  repo.value = "sample";
  repo.dispatchEvent(new Event("change", { bubbles: true }));
  const search = input('label:not([hidden]) input[type="search"]', "Completion");
  const params = { identity: "alpha", repo: "sample", search: "Completion", limit: 50, include_repositories: true };
  const historyParams = { ...params, column: "Done" };
  call(calls.length - 1, "card.page", historyParams);
  answerPages(next, fixture);
  await settle();
  expect(find(".done-history .shown-count").textContent).toBe("Showing 50 of 51 cards");
  next = calls.length;
  button("Load more history").click();
  call(next, "card.page", { ...historyParams, cursor: "fixture-50" });
  answerPages(next, fixture);
  await settle();

  next = calls.length;
  button("#1 Completion 1").click();
  const observed = { ...detail(oldest, "Completed fixture."), blocked_by: [2], placement_guard: "visible-observation" };
  const detailParams = { identity: "alpha", card: 1 };
  call(next++, "card.show", detailParams).respond(observed);
  await settle();
  const trigger = button("Archive card");
  trigger.click();
  expect(dialog().getAttribute("aria-labelledby")).toBe("history-action-heading");
  expect(dialog().textContent).toContain("#1 Completion 1");
  expect(document.activeElement).toBe(button("Cancel"));
  press("Tab", true);
  expect(document.activeElement).toBe(button("Confirm archive"));
  press("Tab");
  expect(document.activeElement).toBe(button("Cancel"));
  press("Escape");
  await settle();
  expect(document.activeElement).toBe(trigger);
  expect(location.hash).toBe("#history/card-1?repo=sample");
  expect(sessions).toHaveLength(0);
  expect(calls).toHaveLength(next);

  trigger.click();
  button("Confirm archive").click();
  sessions[0].respond();
  await settle();
  const request = call(next++, "card.archive", { ...detailParams, archived: true, guard: "visible-observation" });
  expect(request.init.credentials).toBe("same-origin");
  if (outcome === "conflict") request.refuse(-32007);
  else request.respond({ card: 1 });
  await settle();
  expect(host.querySelector("dialog[open]")).toBeNull();
  expect(location.hash).toBe("#history?repo=sample");
  expect(document.activeElement).toBe(search);
  expect(search.value).toBe("Completion");
  const refreshed = [outcome === "conflict" ? { ...oldest, column: "Backlog" } : archivedOldest, ...fixture.slice(1)];
  expect(calls).toHaveLength(next + 1);
  call(next, "card.page", historyParams);
  answerPages(next, refreshed);
  await settle();
  expect(find(".done-history .shown-count").textContent).toBe("Showing 50 of 50 cards");
  expect(host.querySelector("#history-card-1-heading")).toBeNull();
  expect(document.activeElement).toBe(search);
  if (outcome === "conflict") {
    expect(find(".done-history [role=alert]").textContent).toContain("The card changed");
    expect(calls.filter(({ body }) => body.method === "card.archive")).toHaveLength(1);
    return;
  }

  next = calls.length;
  const archivedParams = { ...params, archived: true };
  find<HTMLInputElement>(".archive-filter input").click();
  call(next, "card.page", archivedParams);
  answerPages(next++, refreshed);
  await settle();
  button("#52 Completion draft").click();
  call(next++, "card.show", { identity: "alpha", card: 52 })
    .respond({ ...detail(legacy, "Legacy fixture."), archived_ms: 500, placement_guard: "legacy-observation" });
  await settle();
  expect(Array.from(dialog().querySelectorAll("button")).map((control) => control.textContent)).not.toContain("Restore card");
  button("Close").click();
  button("#1 Completion 1").click();
  call(next++, "card.show", detailParams)
    .respond({ ...observed, archived_ms: archivedOldest.archived_ms, placement_guard: "archived-observation" });
  await settle();
  expect(dialog().textContent).toContain("#2");
  button("Restore card").click();
  expect(document.activeElement).toBe(button("Cancel"));
  button("Confirm restore").click();
  call(next++, "card.archive", { ...detailParams, archived: false, guard: "archived-observation" }).respond({ card: 1 });
  await settle();
  expect(location.hash).toBe("#history?repo=sample&archived=1");
  expect(document.activeElement).toBe(search);
  call(next, "card.page", archivedParams);
  answerPages(next++, fixture);
  await settle();
  expect(find(".done-history .shown-count").textContent).toBe("Showing 1 of 1 card");
  find<HTMLInputElement>(".archive-filter input").click();
  call(next, "card.page", historyParams);
  answerPages(next++, fixture);
  await settle();
  button("Load more history").click();
  answerPages(next, fixture);
  await settle();
  expect(button("#1 Completion 1")).toBeDefined();
});

test("extends each active column with stable rows, focus and scroll", async () => {
  rawPages = true;
  const columns = [["Backlog", "Backlog"], ["Ready", "Ready"], ["Needs you", "Attention"],
    ["In progress", "Running"], ["Verify", "Verify"]];
  const fixture = columns.flatMap(([column], lane) => Array.from({ length: 51 }, (_, index) =>
    row(lane * 100 + index + 1, `${column} fixture ${index + 1}`, column, index, "sample")));
  connect("alpha");
  answerPages(0, fixture);
  await settle();

  for (const [column, label] of columns) {
    const next = calls.length;
    const section = find(`[data-column="${column.toLowerCase().replaceAll(" ", "-")}"]`);
    const first = section.querySelector(".card");
    const count = section.querySelector(".column-count");
    expect(count?.textContent).toBe("50 of 51");
    const load = button(`Load more ${label}`);
    const list = section.querySelector(".column-cards")!;
    list.scrollTop = 128;
    load.focus();
    load.click();
    load.click();
    expect(calls).toHaveLength(next + 1);
    expect(load.textContent).toBe("Loading…");
    const request = call(next, "card.page", { identity: "alpha", column, limit: 50, cursor: "fixture-50" });
    const rows = fixture.filter((row) => row.column === column);
    request.respond({ rows: rows.slice(-2), total: 51 });
    await settle();
    expect(section.querySelector(".card")).toBe(first);
    expect(columnCards(column)).toHaveLength(51);
    expect(count?.textContent).toBe("51 of 51");
    expect(load.getAttribute("aria-disabled")).toBe("true");
    expect(document.activeElement).toBe(load);
    expect(list.scrollTop).toBe(128);
  }
});

test("ignores a late continuation after repository and search changes", async () => {
  rawPages = true;
  resizeBoard(false);
  const original = Array.from({ length: 54 }, (_, index) =>
    row(index + 1, `Original ${index + 1}`, "Verify", index, "sample"));
  const replacement = Array.from({ length: 52 }, (_, index) =>
    row(index + 100, `Replacement ${index + 1}`, "Verify", index, "other"));
  const fixture = [...original, ...replacement];
  const base = { identity: "alpha", column: "Verify", limit: 50 };
  connect("alpha");
  answerPages(0, fixture);
  await settle();

  let next = calls.length;
  const repo = find<HTMLSelectElement>(".board-filters select");
  const search = 'input[type="search"]';
  const status = find<HTMLSelectElement>(".status-picker select");
  status.value = "Verify";
  status.dispatchEvent(new Event("change", { bubbles: true }));
  repo.value = "sample";
  repo.dispatchEvent(new Event("change", { bubbles: true }));
  input(search, "Original");
  answerPages(next, fixture);
  await settle();
  next = calls.length;
  button("Load more Verify").click();
  const late = call(next, "card.page", { ...base, repo: "sample", search: "Original", cursor: "fixture-50" });

  next = calls.length;
  repo.value = "other";
  repo.dispatchEvent(new Event("change", { bubbles: true }));
  const superseded = call(next + 4, "card.page", { ...base, repo: "other", search: "Original" });
  next = calls.length;
  const inputElement = input(search, "Replacement");
  const current = call(next + 4, "card.page", { ...base, repo: "other", search: "Replacement" });
  expect(late.init.signal?.aborted).toBe(true);
  expect(superseded.init.signal?.aborted).toBe(true);
  answerPages(next, fixture);
  await settle();
  const first = find('[data-column="verify"] .card');
  expect(columnCards("Verify")).toHaveLength(50);
  expect(current.init.signal?.aborted).toBe(false);

  next = calls.length;
  const load = button("Load more Verify");
  load.focus();
  load.click();
  call(next, "card.page", { ...base, repo: "other", search: "Replacement", cursor: "fixture-50" });
  answerPages(next, fixture);
  await settle();
  late.respond({ rows: original.slice(50), total: 54 });
  superseded.respond({ rows: original, total: 54 });
  await settle();
  expect(columnCards("Verify")).toEqual(replacement.map((row) => `#${row.card} ${row.title}`));
  expect(find('[data-column="verify"] .card')).toBe(first);
  expect(find(".shown-count").textContent).toBe("Showing 52 of 52 cards");
  expect(document.activeElement).toBe(load);
  expect(inputElement.value).toBe("Replacement");
  expect(repo.value).toBe("other");
  expect(status.value).toBe("Verify");
});

test("restarts a stale background cursor and keeps the moved card's draft and focus", async () => {
  vi.useFakeTimers();
  rawPages = true;
  const fixture = Array.from({ length: 52 }, (_, index) => row(index + 1, `Fixture ${index + 1}`, "Backlog", index));
  const moving = fixture[50];
  const moved = { ...moving, column: "Ready" };
  const updated = fixture.map((row) => row.card === moved.card ? moved : row);
  const pageParams = { identity: "alpha", column: "Backlog", limit: 50 };
  const detailParams = { identity: "alpha", card: moving.card };
  connect("alpha");
  answerPages(0, fixture);
  await vi.advanceTimersByTimeAsync(0);

  let next = calls.length;
  button("Load more Backlog").click();
  answerPages(next, fixture);
  await vi.advanceTimersByTimeAsync(0);
  next = calls.length;
  button("#51 Fixture 51").click();
  call(next, "card.show", detailParams).respond(detail(moving, "Stored body"));
  await vi.advanceTimersByTimeAsync(0);
  button("Edit card").click();
  const draft = input(".editor textarea", "Unsaved draft");
  draft.focus();

  next = calls.length;
  await vi.advanceTimersByTimeAsync(30_000);
  answerPages(next, updated);
  call(next + 6, "card.show", detailParams).respond(detail(moved, "Stored body"));
  await vi.advanceTimersByTimeAsync(0);
  const stale = call(next + 7, "card.page", { ...pageParams, cursor: "fixture-50" });
  expect(columnCards("Backlog")).toContain("#51 Fixture 51");
  expect(columnCards("Ready")).toEqual([]);
  next = calls.length;
  stale.refuse(-32008);
  await vi.advanceTimersByTimeAsync(0);
  call(next, "card.page", pageParams);
  expect(find(".board-summary").textContent).toContain("Reloading the first pages");
  answerPages(next, updated);
  await vi.advanceTimersByTimeAsync(0);
  expect(columnCards("Backlog")).not.toContain("#51 Fixture 51");
  expect(columnCards("Backlog")).toHaveLength(50);
  expect(columnCards("Ready")).toEqual(["#51 Fixture 51"]);
  expect(find(".board-summary").textContent).toContain("Pagination restarted");
  expect(dialog().open).toBe(true);
  expect(find(".editor textarea")).toBe(draft);
  expect(draft.value).toBe("Unsaved draft");
  expect(document.activeElement).toBe(draft);
  expect(sessions).toHaveLength(0);
});

test("retries a failed extension and reloads when the daemon rejects its cursor", async () => {
  rawPages = true;
  const fixture = Array.from({ length: 52 }, (_, index) => row(index + 1, `Fixture ${index + 1}`, "Backlog", index));
  const params = { identity: "alpha", column: "Backlog", limit: 50 };
  connect("alpha");
  answerPages(0, fixture);
  await settle();

  const load = button("Load more Backlog");
  const first = find('[data-column="backlog"] .card');
  load.focus();
  let next = calls.length;
  load.click();
  call(next++, "card.page", { ...params, cursor: "fixture-50" }).fail(503);
  await settle();
  expect(find(".page-actions [role=alert]").textContent).toContain("Could not read");
  expect(document.activeElement).toBe(load);
  expect(columnCards("Backlog")).toHaveLength(50);

  load.click();
  call(next++, "card.page", { ...params, cursor: "fixture-50" }).refuse(-32602);
  await settle();
  call(next, "card.page", params);
  answerPages(next, fixture);
  await settle();
  expect(find('[data-column="backlog"] .card')).toBe(first);
  expect(document.activeElement).toBe(load);
  expect(find(".board-summary").textContent).toContain("Pagination restarted");
  expect(host.querySelector(".page-actions [role=alert]")).toBeNull();
});

function placementCard(card: number) {
  return find<HTMLButtonElement>(`[data-drop-card="${card}"] > button`);
}

function placementGuard(index: number, row: CardPageRow, state?: string, guard = `guard-${row.card}`) {
  const request = call(index, "card.show", { identity: "alpha", card: row.card });
  request.respond({ ...detail(row, "Synthetic body"), placement_guard: guard, state });
  return request;
}

async function readyPreview(index: number, row: CardPageRow,
  target: BoardRpc["card.ready_preview"]["params"]["target"] = { type: "top" },
  fields: Partial<CardReadyPreview> = {},
) {
  await settle();
  const request = call(index, "card.ready_preview", {
    identity: "alpha", card: row.card, source: "Backlog", source_guard: `guard-${row.card}`, target,
  });
  request.respond({
    card: row.card, repo: row.repo!, title: row.title, guard: "preview-guard",
    provider: "claude", model: "sonnet", findings: [], unresolved_dependencies: [], reasons_truncated: false,
    ...fields,
  });
  await settle();
}

function selectStatus(column: string) {
  const status = find<HTMLSelectElement>(".status-picker select");
  status.value = column;
  status.dispatchEvent(new Event("change", { bubbles: true }));
}

function pointerGesture(pointerType = "mouse") {
  let hit: Element | null = null;
  // jsdom has no layout or hit testing. The fixture supplies the element under the pointer.
  const previous = Object.getOwnPropertyDescriptor(document, "elementFromPoint");
  Object.defineProperty(document, "elementFromPoint", { configurable: true, value: () => hit });
  const restore = () => {
    if (previous) Object.defineProperty(document, "elementFromPoint", previous);
    else Reflect.deleteProperty(document, "elementFromPoint");
  };
  const dispatch = (type: string, target: Element, y: number) => {
    hit = target;
    const event = new PointerEvent(type, {
      bubbles: true, cancelable: true, pointerId: 1, isPrimary: true, pointerType, clientX: 20, clientY: y,
    });
    target.dispatchEvent(event);
    return event;
  };
  return {
    down: (target: Element, y = 0) => dispatch("pointerdown", target, y),
    move: (target: Element, y = 30) => dispatch("pointermove", target, y),
    up: (target: Element, y = 30) => dispatch("pointerup", target, y),
    cancel: (target: Element) => dispatch("pointercancel", target, 30),
    loseCapture: (target: Element) => dispatch("lostpointercapture", target, 30),
    hit: (target: Element) => { hit = target; },
    restore,
  };
}

async function paginatedPlacement() {
  rawPages = true;
  resizeBoard(false);
  const source = row(1, "Fixture draft", "Backlog", 1, "sample");
  const ready = Array.from({ length: 52 }, (_, index) =>
    row(101 + index, `Fixture ${index + 1}`, "Ready", index + 1, "sample"));
  const fixture = [source, ...ready];
  connect("alpha");
  answerPages(0, fixture);
  await settle();
  selectStatus("Backlog");
  const next = calls.length;
  const repo = find<HTMLSelectElement>(".board-filters select");
  repo.value = "sample";
  repo.dispatchEvent(new Event("change", { bubbles: true }));
  const search = input("input[type=search]", "fixture");
  answerPages(next, fixture);
  await settle();
  return { source, ready, fixture, search, repo };
}

const readyPage = { identity: "alpha", column: "Ready", repo: "sample", search: "fixture", limit: 50 };

test.each(["mouse", "keyboard"] as const)("places at the paginated mobile tail with the %s", async (device) => {
  const { source, ready, fixture } = await paginatedPlacement();
  const trigger = placementCard(source.card);
  let next = calls.length;
  if (device === "mouse") {
    const touch = pointerGesture("touch");
    try {
      touch.down(trigger);
      expect(touch.move(trigger).defaultPrevented).toBe(false);
      touch.cancel(trigger);
      expect(calls).toHaveLength(next);
      touch.down(find('[data-drop-card="1"] .drag-grip'));
      touch.move(trigger);
      touch.cancel(trigger);
      expect(placementGuard(next++, source).init.signal?.aborted).toBe(true);
      await settle();
      expect(document.activeElement).toBe(trigger);
    } finally {
      touch.restore();
    }
  }

  const pointer = pointerGesture();
  let frame: FrameRequestCallback | undefined;
  vi.spyOn(window, "requestAnimationFrame").mockImplementation((callback) => { frame = callback; return 1; });
  const scrollBy = vi.spyOn(window, "scrollBy").mockImplementation(() => {});
  const tail = ready.at(-1)!;
  try {
    trigger.focus();
    const bottom = window.innerHeight - 2;
    if (device === "mouse") {
      pointer.down(trigger);
      pointer.move(trigger);
      pointer.move(find('[data-drag-tab="Ready"]'));
      const dock = find(".drag-controls");
      vi.spyOn(dock, "getBoundingClientRect").mockReturnValue(DOMRect.fromRect({ y: 0, height: 120 }));
      const nearTail = placementCard(149);
      pointer.move(nearTail, 130);
      frame?.(0);
      expect(scrollBy.mock.lastCall?.[1]).toBeLessThan(0);
      pointer.move(nearTail, bottom);
      scrollBy.mockImplementationOnce(() => pointer.hit(placementCard(150)));
      frame?.(0);
      expect(scrollBy.mock.lastCall?.[1]).toBeGreaterThan(0);
    } else {
      press(" ");
      press("ArrowRight");
      press("End");
      expect(find(".drag-announcement").textContent).toContain("Press Down to load more.");
    }
    placementGuard(next++, source);
    expect(find(".drag-destination").textContent).toBe("Ready, after #150 Fixture 50.");
    expect(find(".drag-count").textContent).toContain("50 of 52 loaded");
    expect(find(".drop-after").dataset.dropCard).toBe("150");

    if (device === "mouse") pointer.move(button("Load more Ready"), bottom);
    else press("ArrowDown");
    call(next, "card.page", { ...readyPage, cursor: "fixture-50" });
    answerPages(next++, fixture);
    await settle();
    if (device === "mouse") pointer.move(placementCard(tail.card), bottom);
    else press("End");
    expect(find(".drag-destination").textContent).toBe("Ready, after #152 Fixture 52.");
    expect(find(".drag-announcement").textContent).toBe("Ready, after #152 Fixture 52.");
    expect(find(".drop-destination .column-count").textContent).toBe("52 of 52");
    expect(host.querySelector(".drag-count")).toBeNull();
    expect(find(".drop-after").dataset.dropCard).toBe("152");

    if (device === "mouse") pointer.up(placementCard(tail.card), bottom);
    else press("Enter");
    expect(dialog().textContent).toContain("Ready, after #152 Fixture 52.");
    expect(sessions).toHaveLength(0);
    expect(button("Confirm move to Ready").disabled).toBe(true);
    placementGuard(next++, tail);
    const target = { type: "after", anchor: tail.card, guard: "guard-152" } as const;
    await readyPreview(next++, source, target, { preset: "medium", effort: "medium", wall_seconds: "1020", token_eqv: "600000" });
    expect(dialog().textContent).toContain("Primary presetmedium");
    expect(dialog().textContent).toContain("600000 eqv");
    expect(dialog().textContent).toContain("1020 s");
    button("Confirm move to Ready").click();
    sessions[0].respond();
    await settle();
    call(next++, "card.place", {
      identity: "alpha", card: source.card, source: "Backlog", source_guard: "guard-1", column: "Ready",
      target, ready_preview_guard: "preview-guard",
    }).respond({ card: source.card, warnings: [] });
    await settle();
    const placed = [...ready, { ...source, column: "Ready", rank: 53 }];
    const continuation = calls.length;
    answerPages(next, placed);
    await settle();
    answerPages(continuation, placed);
    await settle();
    expect(columnCards("Ready").at(-1)).toBe("#1 Fixture draft");
    expect(document.activeElement).toBe(placementCard(source.card));
  } finally {
    pointer.restore();
  }
});

test("recovers a paginated drop conflict when the source moves out of view", async () => {
  const { source, ready, fixture, search, repo } = await paginatedPlacement();
  const filterHash = location.hash;
  let next = calls.length;
  placementCard(source.card).focus();
  press(" ");
  press("ArrowRight");
  press("End");
  placementGuard(next++, source);
  press("ArrowDown");
  call(next, "card.page", { ...readyPage, cursor: "fixture-50" });
  answerPages(next++, fixture);
  await settle();
  press("End");
  press("Enter");
  placementGuard(next++, ready[51]);
  const target = { type: "after", anchor: 152, guard: "guard-152" } as const;
  await readyPreview(next++, source, target);
  button("Confirm move to Ready").click();
  sessions[0].respond();
  await settle();
  call(next++, "card.place", {
    identity: "alpha", card: source.card, source: "Backlog", source_guard: "guard-1", column: "Ready",
    target, ready_preview_guard: "preview-guard",
  }).refuse(-32007);
  await settle();
  call(next + 1, "card.page", readyPage);
  const relocated = { ...source, column: "Ready", rank: 0 };
  let continuation = calls.length;
  answerPages(next, [relocated, ...ready]);
  await settle();
  call(continuation, "card.page", { ...readyPage, cursor: "fixture-50" });
  answerPages(continuation, [relocated, ...ready]);
  await settle();
  expect(find(".write-feedback[role=alert]").textContent).toContain("start the move again");
  expect(document.activeElement).toBe(find(".status-picker select"));
  expect(find(".drag-announcement").textContent).toContain("Focus is on the Status filter.");
  expect(host.querySelector("dialog, .drag-controls, .drop-after")).toBeNull();
  expect(location.hash).toBe(filterHash);
  expect(repo.value).toBe("sample");
  expect(search.value).toBe("fixture");
  expect(calls.filter(({ body }) => body.method === "card.place")).toHaveLength(1);

  selectStatus("Ready");
  expect(columnCards("Ready")).toHaveLength(53);
  next = calls.length;
  placementCard(source.card).focus();
  press(" ");
  press("ArrowDown");
  press("Enter");
  placementGuard(next++, relocated, undefined, "guard-1-relocated");
  placementGuard(next++, ready[0]);
  await settle();
  call(next++, "card.place", {
    identity: "alpha", card: source.card, source: "Ready", source_guard: "guard-1-relocated", column: "Ready",
    target: { type: "after", anchor: 101, guard: "guard-101" },
  }).respond({ card: source.card, warnings: [] });
  await settle();
  const reordered = [ready[0], { ...relocated, rank: 2 }, ...ready.slice(1).map((card) => ({ ...card, rank: card.rank + 1 }))];
  continuation = calls.length;
  answerPages(next, reordered);
  await settle();
  call(continuation, "card.page", { ...readyPage, cursor: "fixture-50" });
  answerPages(continuation, reordered);
  await settle();
  expect(columnCards("Ready").slice(0, 2)).toEqual(["#101 Fixture 1", "#1 Fixture draft"]);
  expect(document.activeElement).toBe(placementCard(source.card));
  expect(repo.value).toBe("sample");
  expect(search.value).toBe("fixture");
  expect(calls.filter(({ body }) => body.method === "card.place")).toHaveLength(2);
  expect(sessions).toHaveLength(1);
});

test("recovers a paginated drop conflict when its observed anchor disappears before dispatch", async () => {
  const { source, ready, fixture } = await paginatedPlacement();
  placementCard(source.card).focus();
  let next = calls.length;
  press(" ");
  press("ArrowRight");
  press("End");
  placementGuard(next++, source);

  const concurrentRead = calls.length;
  button("Refresh board").click();
  next = calls.length;
  press("Enter");
  placementGuard(next++, ready[49]);
  await readyPreview(next++, source, { type: "after", anchor: 150, guard: "guard-150" });
  button("Confirm move to Ready").click();
  expect(sessions).toHaveLength(1);

  const refreshed = fixture.filter(({ card }) => card !== 150);
  answerPages(concurrentRead, refreshed);
  await settle();
  sessions[0].respond();
  await settle();
  expect(calls.filter(({ body }) => body.method === "card.place")).toHaveLength(0);
  expect(sessions[0].init.signal?.aborted).toBe(true);
  expect(find(".write-feedback[role=alert]").textContent).toContain("The card or anchor changed.");
  call(next + 1, "card.page", readyPage);
  answerPages(next, refreshed);
  await settle();
  expect(document.activeElement).toBe(placementCard(source.card));
  expect(host.querySelector("dialog, .drag-controls, .drop-after")).toBeNull();
});

test("cancels a pointer release when the insertion slot under it changed", async () => {
  const source = row(1, "Draft to place", "Ready", 1, "sample");
  const first = row(2, "First draft", "Backlog", 1, "sample");
  const last = row(3, "Last draft", "Backlog", 2, "sample");
  const pointer = pointerGesture();
  try {
    connect("alpha");
    call(0, "board", { identity: "alpha" }).respond([source, first, last]);
    await settle();
    const trigger = placementCard(source.card);
    pointer.down(trigger);
    pointer.move(placementCard(last.card));
    expect(find(".drop-after").dataset.dropCard).toBe("3");
    pointer.up(placementCard(first.card));
    expect(placementGuard(1, source).init.signal?.aborted).toBe(true);
    await settle();
    expect(document.activeElement).toBe(trigger);
    expect(find(".drag-announcement").textContent).toContain("Move canceled.");
    expect(calls).toHaveLength(2);
    expect(sessions).toHaveLength(0);
  } finally {
    pointer.restore();
  }
});

test.each(["Backlog", "Ready"] as const)("reorders %s with the keyboard and the nearest visible card", async (column) => {
  const first = row(1, "Visible first", column, 1, "sample");
  const hidden = row(2, "Hidden draft", column, 2, "sample");
  const last = row(3, "Visible last", column, 3, "sample");
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([first, hidden, last]);
  await settle();
  resizeBoard(false);
  selectStatus(column);
  input("input[type=search]", "visible");
  const filters = { identity: "alpha", search: "visible" };
  call(1, "board", filters).respond([first, hidden, last]);
  await settle();
  const trigger = placementCard(1);
  trigger.focus();
  press(" ");
  expect(document.activeElement).toBe(find(".drag-controls"));
  expect(find(".drag-announcement").textContent).toBe(`Picked up #1 from ${column}.`);
  placementGuard(2, first);
  press("ArrowDown");
  expect(find(".drag-announcement").textContent).toBe(`${column}, after #3 Visible last.`);
  expect(find(".drop-after").dataset.dropCard).toBe("3");
  press("Enter");
  expect(host.querySelector("dialog")).toBeNull();
  placementGuard(3, last);
  await settle();
  sessions[0].respond();
  await settle();
  call(4, "card.place", {
    identity: "alpha", card: 1, source: column, source_guard: "guard-1", column,
    target: { type: "after", anchor: 3, guard: "guard-3" },
  }).respond({ card: 1, warnings: [] });
  await settle();
  expect(columnCards(column)).toEqual(["#1 Visible first", "#3 Visible last"]);
  call(5, "board", filters).respond([{ ...hidden, rank: 1 }, { ...last, rank: 2 }, { ...first, rank: 3 }]);
  await settle();
  expect(columnCards(column)).toEqual(["#3 Visible last", "#1 Visible first"]);
  expect(document.activeElement).toBe(trigger);
  expect(find(".write-feedback").textContent).toBe(`Placed C-1 in ${column}.`);
  expect(host.querySelector(".rank-actions")).toBeNull();

  press(" ");
  press("ArrowUp");
  expect(find(".drop-before").dataset.dropCard).toBe("3");
  press("Escape");
  expect(placementGuard(6, first).init.signal?.aborted).toBe(true);
  await settle();
  expect(host.querySelector(".drag-controls, .drop-before")).toBeNull();
  expect(find(".drag-announcement").textContent).toBe("Move canceled.");
  expect(document.activeElement).toBe(trigger);
  expect(calls).toHaveLength(7);
});

test("places after the last loaded card using its guard", async () => {
  const backlog = Array.from({ length: 52 }, (_, index) =>
    row(index + 1, `Draft ${index + 1}`, "Backlog", index + 1, "sample"));
  const ready = row(90, "Ready draft", "Ready", 1, "sample");
  const pointer = pointerGesture("pen");
  try {
    connect("alpha");
    call(0, "board", { identity: "alpha" }).respond([...backlog, ready]);
    await settle();
    expect(columnCards("Backlog")).toHaveLength(50);
    const section = find('[data-column="backlog"]');
    expect(section.querySelector(".column-count")?.textContent).toBe("50 of 52");

    pointer.down(placementCard(90));
    pointer.move(section);
    expect(find(".drop-after").dataset.dropCard).toBe("50");
    expect(find(".drag-destination").textContent).toBe("Backlog, after #50 Draft 50.");
    pointer.up(section);
    placementGuard(1, ready);
    placementGuard(2, backlog[49]);
    await settle();
    sessions[0].respond();
    await settle();
    call(3, "card.place", {
      identity: "alpha", card: 90, source: "Ready", source_guard: "guard-90", column: "Backlog",
      target: { type: "after", anchor: 50, guard: "guard-50" },
    }).respond({ card: 90, warnings: [] });
    await settle();
    expect(columnCards("Ready")).toEqual(["#90 Ready draft"]);
    // Loading the next page will reveal the moved card ahead of the two unseen rows.
    call(4, "board", { identity: "alpha" }).respond([
      ...backlog.slice(0, 50), { ...ready, column: "Backlog", rank: 51 }, ...backlog.slice(50),
    ]);
    await settle();
    expect(columnCards("Ready")).toEqual([]);
  } finally {
    pointer.restore();
  }
});

test("confirms pointer entry into Ready and sends no mutation when declined", async () => {
  const source = row(1, "Draft card", "Backlog", 1, "sample");
  const first = row(2, "Ready first", "Ready", 1, "sample");
  const last = row(3, "Ready last", "Ready", 2, "sample");
  const pointer = pointerGesture();
  try {
    connect("alpha");
    call(0, "board", { identity: "alpha" }).respond([source, first, last]);
    await settle();
    const trigger = placementCard(1);
    const anchor = placementCard(3);
    vi.spyOn(anchor.parentElement!, "getBoundingClientRect").mockReturnValue(DOMRect.fromRect({ y: 20, height: 40 }));
    function drop() {
      trigger.focus();
      pointer.down(trigger);
      pointer.move(anchor);
      expect(find(".drop-before").dataset.dropCard).toBe("3");
      pointer.up(anchor);
      expect(dialog().textContent).toContain("Ready, before #3 Ready last.");
      expect(document.activeElement).toBe(button("Cancel"));
    }
    const target = { type: "before", anchor: 3, guard: "guard-3" } as const;
    drop();
    placementGuard(1, source);
    placementGuard(2, last);
    await readyPreview(3, source, target);
    button("Cancel").click();
    await settle();
    expect(document.activeElement).toBe(trigger);
    expect(host.querySelector("dialog, .drop-before")).toBeNull();
    expect(sessions).toHaveLength(0);
    expect(calls).toHaveLength(4);

    drop();
    placementGuard(4, source);
    placementGuard(5, last);
    await readyPreview(6, source, target);
    button("Confirm move to Ready").click();
    sessions[0].respond();
    await settle();
    call(7, "card.place", {
      identity: "alpha", card: 1, source: "Backlog", source_guard: "guard-1", column: "Ready",
      target, ready_preview_guard: "preview-guard",
    }).respond({ card: 1, warnings: [{ severity: "warning", message: "Review the reference" }] });
    await settle();
    call(8, "board", { identity: "alpha" }).respond([first, { ...source, column: "Ready", rank: 2 }, { ...last, rank: 3 }]);
    await settle();
    expect(columnCards("Ready")).toEqual(["#2 Ready first", "#1 Draft card", "#3 Ready last"]);
    expect(find(".write-feedback").textContent).toContain("warning Review the reference");
    expect(document.activeElement).toBe(placementCard(1));
    placementCard(1).click();
    call(9, "card.show", { identity: "alpha", card: 1 }).respond(detail({ ...source, column: "Ready" }, "Card body"));
    await settle();
    expect(dialog().textContent).toContain("Edit card");
    expect(dialog().textContent).not.toContain("Move to Backlog");
  } finally {
    pointer.restore();
  }
});

test("places into an empty column with the keyboard after confirming Ready intent", async () => {
  const source = row(1, "Draft card", "Backlog", 1, "sample");
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([source]);
  await settle();
  resizeBoard(false);
  placementCard(1).focus();
  press(" ");
  press("ArrowRight");
  expect(find(".column.selected-column h2").textContent).toBe("Ready");
  expect(find(".drop-empty").textContent).toBe("No cards");
  expect(find(".drag-announcement").textContent).toBe("Ready, at the top.");
  press(" ");
  expect(dialog().textContent).toContain("Move to Ready?");
  placementGuard(1, source);
  await settle();
  const declined = call(2, "card.ready_preview", {
    identity: "alpha", card: 1, source: "Backlog", source_guard: "guard-1", target: { type: "top" },
  });
  press("Escape");
  await settle();
  expect(declined.init.signal?.aborted).toBe(true);
  expect(document.activeElement).toBe(placementCard(1));
  expect(sessions).toHaveLength(0);

  press(" ");
  press("ArrowRight");
  press("Enter");
  placementGuard(3, source);
  await readyPreview(4, source, { type: "top" }, {
    findings: [{ severity: "warning", message: "Review the reference." }], unresolved_dependencies: [9],
  });
  expect(dialog().textContent).toContain("C-1 Draft card · sample");
  expect(dialog().textContent).toContain("EffortUnavailable");
  expect(dialog().textContent).toContain("Wall capUnavailable");
  expect(dialog().textContent).toContain("Token capUnavailable");
  expect(dialog().textContent).toContain("Warning · Review the reference.");
  expect(dialog().textContent).toContain("Unresolved dependency C-9");
  button("Confirm move to Ready").click();
  sessions[0].respond();
  await settle();
  call(5, "card.place", {
    identity: "alpha", card: 1, source: "Backlog", source_guard: "guard-1", column: "Ready", target: { type: "top" },
    ready_preview_guard: "preview-guard",
  }).respond({ card: 1, warnings: [] });
  await settle();
  call(6, "board", { identity: "alpha" }).respond([{ ...source, column: "Ready" }]);
  await settle();
  expect(find(".column.selected-column h2").textContent).toBe("Ready");
  expect(document.activeElement).toBe(placementCard(1));
});

test("cancels a compact Ready preview by tapping the backdrop and restores the source focus", async () => {
  const source = row(1, "Draft card", "Backlog", 1, "sample");
  const pointer = pointerGesture("touch");
  try {
    connect("alpha");
    call(0, "board", { identity: "alpha" }).respond([source]);
    await settle();
    resizeBoard(false);
    const trigger = placementCard(1);
    const scope = location.hash;
    pointer.down(find('[data-drop-card="1"] .drag-grip'));
    pointer.move(trigger);
    const ready = find('[data-drag-tab="Ready"]');
    pointer.move(ready);
    pointer.up(ready);
    placementGuard(1, source);
    await readyPreview(2, source);
    const backdrop = dialog();
    pointer.down(backdrop);
    pointer.up(backdrop);
    backdrop.dispatchEvent(new MouseEvent("click", { bubbles: true, detail: 1 }));
    await settle();
    expect(host.querySelector("dialog, .drag-controls")).toBeNull();
    expect(location.hash).toBe(scope);
    expect(find(".column.selected-column h2").textContent).toBe("Backlog");
    expect(document.activeElement).toBe(trigger);
    expect(sessions).toHaveLength(0);
    expect(calls).toHaveLength(3);
  } finally {
    pointer.restore();
  }
});

test("preserves touch taps and scrolling and moves an Attention card through compact drop tabs", async () => {
  const inbox = row(1, "Inbox draft", "Backlog", 1);
  const attention = row(2, "Review this draft", "Needs you", 1, "sample");
  const pointer = pointerGesture("touch");
  let frame: FrameRequestCallback | undefined;
  vi.spyOn(window, "requestAnimationFrame").mockImplementation((callback) => { frame = callback; return 1; });
  const scrollBy = vi.spyOn(window, "scrollBy").mockImplementation(() => {});
  try {
    connect("alpha");
    call(0, "board", { identity: "alpha" }).respond([inbox, attention]);
    await settle();
    resizeBoard(false);
    const card = placementCard(1);
    pointer.down(card);
    expect(pointer.move(card).defaultPrevented).toBe(false);
    pointer.cancel(card);
    expect(calls).toHaveLength(1);
    const grip = find('[data-drop-card="1"] .drag-grip');
    pointer.down(grip, 20);
    pointer.move(grip, 21);
    pointer.up(grip, 21);
    grip.dispatchEvent(new MouseEvent("click", { bubbles: true, detail: 1 }));
    call(1, "card.show", { identity: "alpha", card: 1 }).respond(detail(inbox, "Inbox body"));
    await settle();
    expect(dialog().querySelector(".card-text")?.textContent).toBe("Inbox body");
    button("Close").click();
    await settle();

    pointer.down(grip);
    pointer.move(card);
    pointer.loseCapture(grip);
    for (const column of ["Ready", "In progress", "Verify", "Done"]) {
      const tab = find(`[data-drag-tab="${column}"]`);
      expect(tab.getAttribute("aria-disabled")).toBe("true");
      pointer.move(tab);
      expect(tab.classList.contains("drop-hover")).toBe(true);
    }
    pointer.cancel(card);
    expect(placementGuard(2, inbox).init.signal?.aborted).toBe(true);
    await settle();
    expect(host.querySelector(".drag-controls")).toBeNull();
    expect(sessions).toHaveLength(0);

    pointer.down(grip);
    pointer.move(card);
    const denied = find('[data-drag-tab="Done"]');
    pointer.move(denied);
    pointer.up(denied);
    expect(placementGuard(3, inbox).init.signal?.aborted).toBe(true);
    await settle();
    expect(host.querySelector(".drag-controls, dialog")).toBeNull();
    expect(sessions).toHaveLength(0);

    selectStatus("Needs you");
    pointer.down(find('[data-drop-card="2"] .drag-grip'));
    pointer.move(placementCard(2));
    placementGuard(4, attention, "needs_you");
    const backlog = find('[data-drag-tab="Backlog"]');
    expect(backlog.getAttribute("aria-disabled")).toBe("false");
    pointer.move(backlog);
    expect(find(".column.selected-column h2").textContent).toBe("Backlog");
    const end = window.innerHeight - 2;
    pointer.move(card, end);
    frame?.(0);
    expect(scrollBy).toHaveBeenCalledWith(0, expect.any(Number));
    pointer.up(card, end);
    card.dispatchEvent(new MouseEvent("click", { bubbles: true, detail: 1, cancelable: true }));
    expect(host.querySelector("dialog")).toBeNull();
    placementGuard(5, inbox);
    await settle();
    sessions[0].respond();
    await settle();
    call(6, "card.place", {
      identity: "alpha", card: 2, source: "Needs you", source_guard: "guard-2", column: "Backlog",
      target: { type: "after", anchor: 1, guard: "guard-1" },
    }).respond({ card: 2, warnings: [] });
    await settle();
    call(7, "board", { identity: "alpha" }).respond([inbox, { ...attention, column: "Backlog", rank: 2 }]);
    await settle();
    expect(columnCards("Backlog")).toEqual(["#1 Inbox draft", "#2 Review this draft"]);
  } finally {
    pointer.restore();
  }
});

test.each(["conflict", "lost response"] as const)("refreshes after a placement %s without replay", async (failure) => {
  const first = row(1, "First draft", "Backlog", 1, "sample");
  const last = row(2, "Second draft", "Backlog", 2, "sample");
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([first, last]);
  await settle();
  placementCard(1).focus();
  press(" ");
  placementGuard(1, first);
  press("ArrowDown");
  press("Enter");
  placementGuard(2, last);
  await settle();
  sessions[0].respond();
  await settle();
  const request = call(3, "card.place", {
    identity: "alpha", card: 1, source: "Backlog", source_guard: "guard-1", column: "Backlog",
    target: { type: "after", anchor: 2, guard: "guard-2" },
  });
  if (failure === "conflict") request.refuse(-32007);
  else request.lose();
  await settle();
  expect(find(".write-feedback[role=alert]").textContent).toContain(
    failure === "conflict" ? "The card or anchor changed" : "The write outcome is unknown.",
  );
  expect(host.querySelector(".drag-controls, .drop-after")).toBeNull();
  expect(columnCards("Backlog")).toEqual(["#1 First draft", "#2 Second draft"]);
  call(4, "board", { identity: "alpha" }).respond(failure === "conflict"
    ? [first, { ...last, column: "Ready" }]
    : [{ ...last, rank: 1 }, { ...first, rank: 2 }]);
  await settle();
  expect(calls).toHaveLength(5);
  expect(document.activeElement).toBe(placementCard(1));
  expect(columnCards("Backlog")).toEqual(failure === "conflict"
    ? ["#1 First draft"] : ["#2 Second draft", "#1 First draft"]);
});

test.each([
  { inputType: "mouse", status: 403, message: "The daemon refused the board change." },
  { inputType: "touch", status: 401, message: "The browser session expired." },
  { inputType: "keyboard", status: 401, message: "The browser session expired." },
])("keeps Ready placement explicit after a $inputType admission refusal", async ({ inputType, status, message }) => {
  const source = row(1, "Draft to review", "Backlog", 1, "sample");
  const pointer = pointerGesture(inputType);
  try {
    connect("alpha");
    call(0, "board", { identity: "alpha" }).respond([source]);
    await settle();
    resizeBoard(false);
    const trigger = placementCard(1);
    trigger.focus();
    if (inputType === "keyboard") {
      press(" ");
      press("ArrowRight");
      press("Enter");
    } else {
      pointer.down(inputType === "touch" ? find('[data-drop-card="1"] .drag-grip') : trigger);
      pointer.move(trigger);
      const ready = find('[data-drag-tab="Ready"]');
      pointer.move(ready);
      pointer.up(ready);
    }
    expect(dialog().textContent).toContain("Move to Ready?");
    placementGuard(1, source);
    await readyPreview(2, source);
    expect(sessions).toHaveLength(0);
    button("Confirm move to Ready").click();
    sessions[0].respond();
    await settle();
    call(3, "card.place", {
      identity: "alpha", card: 1, source: "Backlog", source_guard: "guard-1", column: "Ready", target: { type: "top" },
      ready_preview_guard: "preview-guard",
    }).fail(status);
    await settle();
    call(4, "board", { identity: "alpha" }).respond([source]);
    await settle();
    expect(find(".write-feedback[role=alert]").textContent).toContain(message);
    expect(host.querySelector("dialog, .drag-controls")).toBeNull();
    selectStatus("Backlog");
    expect(columnCards("Backlog")).toEqual(["#1 Draft to review"]);

    placementCard(1).click();
    call(5, "card.show", { identity: "alpha", card: 1 }).respond(detail(source, "Saved text"));
    await settle();
    button("Edit card").click();
    const body = input(".editor textarea", "Unsaved draft after refusal");
    body.focus();
    press("Escape");
    expect(dialog().textContent).toContain("Discard unsaved changes?");
    button("Keep editing").click();
    expect(body.value).toBe("Unsaved draft after refusal");
    expect(document.activeElement).toBe(body);
    expect(calls).toHaveLength(6);
    expect(sessions).toHaveLength(1);
  } finally {
    pointer.restore();
  }
});

test("discards late placement reads after switching repositories", async () => {
  const source = row(1, "Ready draft", "Ready", 1, "sample");
  const anchor = row(2, "Backlog draft", "Backlog", 1, "sample");
  const other = row(3, "Other draft", "Backlog", 2, "other");
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([source, anchor, other]);
  await settle();
  placementCard(1).focus();
  press(" ");
  press("ArrowLeft");
  press("Enter");
  const filter = find<HTMLSelectElement>(".board-filters select");
  filter.focus();
  filter.value = "other";
  filter.dispatchEvent(new Event("change", { bubbles: true }));
  expect(placementGuard(1, source).init.signal?.aborted).toBe(true);
  expect(placementGuard(2, anchor).init.signal?.aborted).toBe(true);
  call(3, "board", { identity: "alpha", repo: "other" }).respond([other]);
  await settle();
  expect(columnCards("Backlog")).toEqual(["#3 Other draft"]);
  expect(host.querySelector(".drag-controls, .drop-before, dialog")).toBeNull();
  expect(sessions).toHaveLength(0);
  expect(calls).toHaveLength(4);
  expect(document.activeElement).toBe(filter);
});

test("does not send a confirmed Ready drop after its context changes during session setup", async () => {
  const source = row(1, "Draft card", "Backlog", 1, "sample");
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([source]);
  await settle();
  placementCard(1).focus();
  press(" ");
  press("ArrowRight");
  press("Enter");
  placementGuard(1, source);
  await readyPreview(2, source);
  button("Confirm move to Ready").click();
  expect(sessions).toHaveLength(1);
  const search = input("input[type=search]", "other");
  search.focus();
  call(3, "board", { identity: "alpha", search: "other" }).respond([]);
  expect(sessions[0].init.signal?.aborted).toBe(true);
  sessions[0].respond();
  await settle();
  expect(calls).toHaveLength(4);
  expect(host.querySelector(".drag-controls, .drop-empty, dialog, .write-feedback")).toBeNull();
  expect(document.activeElement).toBe(search);
});

test("skips unavailable Ready when moving an inbox Attention card by keyboard", async () => {
  const attention = row(1, "Inbox draft", "Needs you", 1);
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([attention]);
  await settle();
  placementCard(1).focus();
  press(" ");
  placementGuard(1, attention);
  expect(find('[data-column="ready"]').classList.contains("drop-denied")).toBe(true);
  press("ArrowLeft");
  expect(find(".drop-empty").closest("section")?.dataset.column).toBe("backlog");
  press("Enter");
  await settle();
  expect(host.querySelector("dialog")).toBeNull();
  sessions[0].respond();
  await settle();
  call(2, "card.place", {
    identity: "alpha", card: 1, source: "Needs you", source_guard: "guard-1", column: "Backlog", target: { type: "top" },
  }).respond({ card: 1, warnings: [] });
  await settle();
  call(3, "board", { identity: "alpha" }).respond([{ ...attention, column: "Backlog" }]);
  await settle();
  expect(columnCards("Backlog")).toEqual(["#1 Inbox draft"]);
  expect(document.activeElement).toBe(placementCard(1));
});

test("refreshes the current view after a placement reply from an earlier search", async () => {
  const source = row(1, "Original draft", "Ready", 1, "sample");
  const other = row(2, "Other draft", "Backlog", 1, "sample");
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([source, other]);
  await settle();
  placementCard(1).focus();
  press(" ");
  placementGuard(1, source);
  press("ArrowLeft");
  press("Enter");
  placementGuard(2, other);
  await settle();
  sessions[0].respond();
  await settle();
  const write = call(3, "card.place", {
    identity: "alpha", card: 1, source: "Ready", source_guard: "guard-1", column: "Backlog",
    target: { type: "before", anchor: 2, guard: "guard-2" },
  });

  const search = input("input[type=search]", "other");
  search.focus();
  const filters = { identity: "alpha", search: "other" };
  call(4, "board", filters).respond([other]);
  await settle();
  write.respond({ card: 1, warnings: [] });
  await settle();
  call(5, "board", filters).respond([other]);
  await settle();
  expect(columnCards("Backlog")).toEqual(["#2 Other draft"]);
  expect(host.querySelector(".write-feedback, .drag-controls, .drop-before")).toBeNull();
  expect(document.activeElement).toBe(search);
});

test("shows the dashboard column order on desktop and in the status picker", async () => {
  const states = [
    ["Backlog", "Backlog"], ["Ready", "Ready"], ["Needs you", "Attention"],
    ["In progress", "Running"], ["Verify", "Verify"], ["Done", "Done"],
  ];
  const labels = states.map(([, label]) => label);
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond(
    states.map(([state], index) => row(index + 1, `Sample ${state}`, state, 1)),
  );
  await settle();

  const visibleColumns = () => Array.from(host.querySelectorAll(".column:not([hidden]) h2"),
    (heading) => heading.textContent);
  const status = find<HTMLSelectElement>(".status-picker select");
  expect(visibleColumns()).toEqual(labels);
  expect(status.closest("[hidden]")).toBeNull();
  expect(status.selectedOptions[0].textContent).toBe("All columns");

  resizeBoard(false);
  expect(status.closest("[hidden]")).toBeNull();
  expect(Array.from(status.options, (option) => [option.value, option.textContent]))
    .toEqual(states.map(([state, label]) => [state, `${label} (1)`]));
  expect(visibleColumns()).toEqual(["Backlog"]);
  expect(button("New card").closest("[hidden]")).toBeNull();
  for (const [state, label] of states) {
    status.value = state;
    status.dispatchEvent(new Event("change", { bubbles: true }));
    expect(visibleColumns()).toEqual([label]);
    expect(find(".column.selected-column h2").textContent).toBe(label);
    expect(find(".column:not([hidden]) .card-heading").textContent).toContain(`Sample ${state}`);
  }

  status.value = "Needs you";
  status.dispatchEvent(new Event("change", { bubbles: true }));
  status.focus();
  resizeBoard(true);
  expect(document.activeElement).toBe(status);
  expect(visibleColumns()).toEqual(["Attention"]);
  changeSelect(status, "");
  expect(visibleColumns()).toEqual(labels);
  resizeBoard(false);
  expect(status.value).toBe("Backlog");
  expect(visibleColumns()).toEqual(["Backlog"]);
  expect(calls).toHaveLength(1);
});

test("names the refresh icon and retains the active filters on refresh and retry", async () => {
  resizeBoard(false);
  const title = "Review a long synthetic title with details that wrap across several lines";
  const card = { ...row(12, title, "In progress", 1, "sample"), labels: ["frontend", "ready for review"] };
  const excluded = row(13, "Draft notes", "In progress", 2, "sample");
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([card, excluded]);
  await settle();

  const repo = find<HTMLSelectElement>(".toolbar select");
  repo.value = "sample";
  repo.dispatchEvent(new Event("change", { bubbles: true }));
  const params = { identity: "alpha", repo: "sample" };
  call(1, "board", params).respond([card, excluded]);
  await settle();

  const search = find<HTMLInputElement>("input[type=search]");
  search.value = "Review";
  search.dispatchEvent(new Event("input", { bubbles: true }));
  const filtered = { ...params, search: "Review" };
  call(2, "board", filtered).respond([card, excluded]);
  await settle();
  const status = find<HTMLSelectElement>(".status-picker select");
  status.value = "In progress";
  status.dispatchEvent(new Event("change", { bubbles: true }));
  const refresh = find<HTMLButtonElement>(".icon-button");
  expect(refresh.getAttribute("aria-label")).toBe("Refresh board");
  expect(refresh.textContent?.trim()).toBe("");
  expect(find(".refresh-tooltip").textContent).toBe("Refresh board");
  refresh.focus();
  expect(document.activeElement).toBe(refresh);
  refresh.click();
  call(3, "board", filtered).fail(503);
  await settle();
  expect(find(".read-error [role=alert]").textContent).toContain("Showing stale data.");
  button("Retry").click();
  call(4, "board", filtered).respond([card, excluded]);
  await settle();

  expect(repo.value).toBe("sample");
  expect(search.value).toBe("Review");
  expect(status.value).toBe("In progress");
  expect(find(".column.selected-column h2").textContent).toBe("Running");
  const visibleCards = host.querySelectorAll(".column:not([hidden]) .card");
  expect(visibleCards).toHaveLength(1);
  expect(visibleCards[0].querySelector(".card-heading")?.textContent).toBe(`#12 ${title}`);
  expect(visibleCards[0].querySelector(".card-context")?.textContent).toContain("sample");
  expect(Array.from(visibleCards[0].querySelectorAll(".card-label"), (label) => label.textContent)).toEqual(card.labels);
  expect(host.querySelector(".read-error")).toBeNull();
});

test("restores focus when the responsive detail closes", async () => {
  resizeBoard(false);
  const original = row(12, "Synthetic card", "Verify", 1);
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([original]);
  await settle();

  const status = find<HTMLSelectElement>(".status-picker select");
  status.value = "Verify";
  status.dispatchEvent(new Event("change", { bubbles: true }));
  const trigger = button("#12 Synthetic card");
  trigger.focus();
  trigger.click();
  expect(document.activeElement).toBe(find("#card-dialog-heading"));
  expect(dialog().getAttribute("aria-modal")).toBe("true");
  const close = button("Close");
  close.focus();
  close.click();
  await settle();
  expect(host.querySelector(".preview")).toBeNull();
  expect(status.value).toBe("Verify");
  expect(trigger.closest("[hidden]")).toBeNull();
  expect(document.activeElement).toBe(trigger);

  trigger.click();
  call(2, "card.show", { identity: "alpha", card: 12 }).respond(detail(original, "Synthetic body"));
  await settle();
  resizeBoard(true);
  button("Refresh board").click();
  const moved = { ...original, column: "Done" };
  call(3, "board", { identity: "alpha" }).respond([moved]);
  call(4, "card.show", { identity: "alpha", card: 12 }).respond(detail(moved, "Synthetic body"));
  await settle();
  expect(trigger.isConnected).toBe(false);
  resizeBoard(false);
  const back = button("Close");
  back.focus();
  back.click();
  await settle();
  expect(status.value).toBe("Verify");
  expect(status.closest("[hidden]")).toBeNull();
  expect(document.activeElement).toBe(status);
});

test("searches imported cards by title or exact ID in board order", async () => {
  const ranked = [
    row(47, "Draft outline", "Verify", 2, "sample"),
    row(12, "Review outline", "Verify", 5, "sample"),
    row(123, "Publish outline", "Verify", 5, "sample"),
  ];
  const otherStatus = row(48, "Sketch outline", "Backlog", 1, "sample");
  const otherRepo = row(49, "Translate outline", "Verify", 1, "other");
  const imported = Array.from({ length: 480 }, (_, index) =>
    row(index + 200, `Imported card ${index + 1}`, "Verify", index + 6, "sample"));
  const fixture = [otherStatus, otherRepo, ...ranked, ...imported];
  const shownCards = () => Array.from(host.querySelectorAll(".column:not([hidden]) .card-heading"),
    (card) => card.textContent);

  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond(fixture);
  await settle();
  const search = find<HTMLInputElement>("input[type=search]");
  expect(search.labels?.[0]?.textContent).toContain("Search cards");
  search.focus();
  const searchFor = async (value: string) => {
    input("input[type=search]", value);
    calls.at(-1)!.respond(fixture);
    await settle();
  };
  await searchFor("  OuTLiNe  ");
  expect(shownCards()).toEqual([
    "#48 Sketch outline", "#49 Translate outline", "#47 Draft outline", "#12 Review outline", "#123 Publish outline",
  ]);
  expect(document.activeElement).toBe(search);
  expect(calls).toHaveLength(2);

  const repo = find<HTMLSelectElement>(".toolbar select");
  repo.value = "sample";
  repo.dispatchEvent(new Event("change", { bubbles: true }));
  call(2, "board", { identity: "alpha", repo: "sample", search: "OuTLiNe" }).respond(fixture);
  await settle();
  resizeBoard(false);
  const status = find<HTMLSelectElement>(".status-picker select");
  expect(shownCards()).toEqual(["#48 Sketch outline"]);
  status.value = "Verify";
  status.dispatchEvent(new Event("change", { bubbles: true }));
  expect(shownCards()).toEqual(["#47 Draft outline", "#12 Review outline", "#123 Publish outline"]);
  expect(find(".shown-count").textContent).toBe("Showing 3 of 3 cards");
  expect(Array.from(status.options).find((option) => option.value === "Verify")?.textContent).toBe("Verify (3)");

  await searchFor("c-12");
  expect(shownCards()).toEqual(["#12 Review outline"]);
  await searchFor("12");
  expect(shownCards()).toEqual(["#12 Review outline"]);
  await searchFor("C-123");
  expect(shownCards()).toEqual(["#123 Publish outline"]);
  await searchFor("C-9999");
  expect(shownCards()).toEqual([]);
  expect(find(".shown-count").textContent).toBe("Showing 0 of 0 cards");
  button("Clear search").click();
  call(7, "board", { identity: "alpha", repo: "sample" }).respond(fixture);
  await settle();
  expect(document.activeElement).toBe(search);
  expect(search.value).toBe("");
  expect(repo.value).toBe("sample");
  expect(status.value).toBe("Verify");
  expect(shownCards()).toHaveLength(50);
  expect(find(".shown-count").textContent).toBe("Showing 50 of 483 cards");

  status.value = "Done";
  status.dispatchEvent(new Event("change", { bubbles: true }));
  expect(shownCards()).toEqual([]);
  button("Reset filters").click();
  call(8, "board", { identity: "alpha" }).respond(fixture);
  await settle();
  expect(repo.value).toBe("");
  expect(status.value).toBe("Backlog");
  expect(shownCards()).toEqual(["#48 Sketch outline"]);
  expect(document.activeElement).toBe(search);
  expect(location.hash).toBe("#board");
});

test("keeps an exact run label across paged board reads", async () => {
  rawPages = true;
  const label = "run:pilot + review";
  const bookmark = "#board?repo=sample&column=Ready&label=run%3Apilot+%2B+review";
  window.history.replaceState(null, "", `/?token=${token}${bookmark}&identity=alpha&cursor=fixture-50&search=local`);
  window.dispatchEvent(new HashChangeEvent("hashchange"));
  expect(location.hash).toBe(bookmark);
  expect(location.search).toBe("");
  const ready = Array.from({ length: 420 }, (_, index) => {
    const id = index + 1;
    return {
      ...row(id, `${id % 5 ? "Review" : "Draft"} ${id}`, "Ready", id, id % 7 ? "sample" : "other"),
      labels: ["fixture", ["run:other", label, `${label}-next`][index % 3]],
      archived_ms: id % 17 ? undefined : 1,
    };
  });
  const completed = Array.from({ length: 70 }, (_, index) => ({
    ...row(500 + index, `Review completion ${index}`, "Done", index, "sample"),
    labels: [index === 0 ? label : `${label}-next`], completed_ms: index,
  }));
  const fixture = [...ready, ...completed];
  const expected = ready.filter((card) => card.repo === "sample" && !card.archived_ms
    && card.title.startsWith("Review") && card.labels.includes(label));
  expect(expected.length).toBeGreaterThan(50);

  connect("alpha");
  const labelField = find<HTMLInputElement>(".run-label-filter input");
  expect(labelField.labels?.[0]?.textContent?.trim()).toBe("Run label");
  expect(labelField.value).toBe(label);
  const params = { identity: "alpha", repo: "sample", label, limit: 50 };
  expect(calls.filter(({ body }) => body.method === "card.page"
    && body.params.repo === "sample" && body.params.label === label)).toHaveLength(6);
  answerPages(0, fixture);
  await settle();

  let next = calls.length;
  const search = input("input[type=search]", "Review");
  answerPages(next, fixture);
  await settle();
  expect(find(".shown-count").textContent).toBe(`Showing 50 of ${expected.length} cards`);
  expect(columnCards("Done")).toEqual(["#500 Review completion 0"]);

  next = calls.length;
  const load = button("Load more Ready");
  load.focus();
  load.click();
  call(next, "card.page", { ...params, column: "Ready", search: "Review", cursor: "fixture-50" });
  answerPages(next, fixture);
  await settle();
  expect(columnCards("Ready")).toEqual(expected.slice(0, 100).map((card) => `#${card.card} ${card.title}`));
  expect(document.activeElement).toBe(load);
  expect(location.hash).toBe(bookmark);

  next = calls.length;
  input("input[type=search]", "c-2");
  answerPages(next, fixture);
  await settle();
  expect(columnCards("Ready")).toEqual(["#2 Review 2"]);
  expect(search.value).toBe("c-2");
});

test("keeps the board scope and loaded pages when opening a card", async () => {
  const repo = "team/Plan + notes & review";
  const ready = row(12, "Review plan", "Ready", 1, repo);
  const fixture = [ready, row(13, "Next draft", "Backlog", 1, repo), row(14, "Other plan", "Ready", 1, "other")];
  const scope = "repo=team%2FPlan+%2B+notes+%26+review&column=Ready";
  const board = `#board?${scope}`;
  const card = `#card-12?${scope}`;
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond(fixture);
  await settle();
  const picker = changeSelect(find(".board-filters select"), repo);
  call(1, "board", { identity: "alpha", repo }).respond(fixture);
  await settle();
  const status = changeSelect(find(".status-picker select"), "Ready");
  expect(location.hash).toBe(board);
  expect(host.querySelectorAll(".column:not([hidden])")).toHaveLength(1);
  const trigger = button("#12 Review plan");
  trigger.click();
  expect(location.hash).toBe(card);
  call(2, "card.show", { identity: "alpha", card: 12 }).respond(detail(ready, "Review notes."));
  await settle();
  expect(find<HTMLAnchorElement>(".card-link").hash).toBe(card);
  expect(picker.value).toBe(repo);
  expect(status.value).toBe("Ready");

  window.history.back();
  await vi.waitFor(() => expect(host.querySelector("dialog")).toBeNull());
  expect(location.hash).toBe(board);
  expect(button("#12 Review plan")).toBe(trigger);
  expect(document.activeElement).toBe(trigger);
  window.history.forward();
  await vi.waitFor(() => expect(dialog().open).toBe(true));
  expect(location.hash).toBe(card);
  expect(calls.filter(({ body }) => body.method === "board")).toHaveLength(2);
  expect(button("#12 Review plan")).toBe(trigger);
});

test("restores an archived history bookmark across paging and browser navigation", async () => {
  rawPages = true;
  resizeBoard(false);
  const repo = "sample + archive";
  const historyHash = "#history?repo=sample+%2B+archive&archived=1";
  window.history.replaceState(null, "", `${historyHash}&column=Done&range=7d`);
  window.dispatchEvent(new HashChangeEvent("hashchange"));
  expect(location.hash).toBe(historyHash);
  connect("alpha");
  const archived = { ...row(11, "Archived card", "Backlog", 1, repo), archived_ms: 1 };
  const other = { ...row(12, "Other archive", "Done", 1, "other"), archived_ms: 1 };
  const params = { identity: "alpha", archived: true, limit: 50, include_repositories: true };
  call(0, "card.page", params).respond({ rows: [archived, other], total: 2, repositories: [repo, "other"] });
  await settle();
  const scoped = { ...params, repo };
  call(1, "card.page", scoped).respond({ rows: [archived], total: 2, next_cursor: "fixture-50", repositories: [repo, "other"] });
  await settle();
  expect(find<HTMLInputElement>(".archive-filter input").checked).toBe(true);
  expect(find<HTMLSelectElement>(".board-filters select").value).toBe(repo);
  button("Load more history").click();
  call(2, "card.page", { ...scoped, cursor: "fixture-50" }).respond({ rows: [], total: 2 });
  await settle();
  expect(location.hash).toBe(historyHash);
  button("#11 Archived card").click();
  call(3, "card.show", { identity: "alpha", card: 11 }).respond(detail(archived, "Archived fixture"));
  await settle();
  expect(find<HTMLAnchorElement>(".card-link").hash).toBe("#history/card-11?repo=sample+%2B+archive&archived=1");
  window.history.back();
  await vi.waitFor(() => expect(location.hash).toBe(historyHash));
  expect(calls).toHaveLength(4);
  button("Reset history filters").click();
  const cleared = { identity: "alpha", column: "Done", limit: 50, include_repositories: true };
  const late = call(4, "card.page", cleared);
  await vi.waitFor(() => expect(location.hash).toBe("#history"));
  window.history.back();
  await vi.waitFor(() => expect(location.hash).toBe(historyHash));
  expect(late.init.signal?.aborted).toBe(true);
  late.respond({ rows: [], total: 0, repositories: ["other"] });
  call(5, "card.page", scoped).respond({ rows: [archived], total: 1, repositories: [repo, "other"] });
  await settle();
  expect(find<HTMLSelectElement>(".board-filters select").value).toBe(repo);
  expect(location.hash).toBe(historyHash);
});

test("restores run label history with current totals and keeps the filter focused", async () => {
  rawPages = true;
  const scope = "#history?repo=sample&archived=1";
  const bookmark = `${scope}&label=run%3Afirst`;
  window.history.replaceState(null, "", bookmark);
  window.dispatchEvent(new HashChangeEvent("hashchange"));
  const first = Array.from({ length: 53 }, (_, index) => ({
    ...row(index + 1, `Review ${index + 1}`, "Done", index, "sample"),
    labels: ["run:first"], archived_ms: 1, completed_ms: index,
  }));
  const second = { ...row(60, "Review other run", "Backlog", 1, "sample"), labels: ["run:second"], archived_ms: 1 };
  const fixture = [...first, second,
    { ...second, card: 61, title: "Draft other run" },
    { ...second, card: 62, repo: "other" },
    { ...second, card: 63, archived_ms: undefined },
  ];
  const params = { identity: "alpha", repo: "sample", archived: true, limit: 50, include_repositories: true };
  connect("alpha");
  call(0, "card.page", { ...params, label: "run:first" });
  answerPages(0, fixture);
  await settle();
  expect(find<HTMLInputElement>(".archive-filter input").checked).toBe(true);
  expect(find<HTMLSelectElement>(".board-filters select").value).toBe("sample");

  let next = calls.length;
  const search = input(".board-filters label:not([hidden]) input[type=search]", "Review");
  const scoped = { ...params, search: "Review" };
  call(next, "card.page", { ...scoped, label: "run:first" });
  answerPages(next, fixture);
  await settle();
  const summary = () => find(".done-history .shown-count").textContent;
  expect(summary()).toBe("Showing 50 of 53 cards");
  next = calls.length;
  button("Load more history").click();
  const continuation = call(next, "card.page", { ...scoped, label: "run:first", cursor: "fixture-50" });

  function applyLabel(label: string) {
    const field = input(".run-label-filter input", label) as HTMLInputElement;
    field.focus();
    field.form!.requestSubmit();
    return field;
  }
  next = calls.length;
  const field = applyLabel("run:second");
  const superseded = call(next, "card.page", { ...scoped, label: "run:second" });
  next = calls.length;
  applyLabel("run:missing");
  call(next, "card.page", { ...scoped, label: "run:missing" });
  expect(continuation.init.signal?.aborted).toBe(true);
  expect(superseded.init.signal?.aborted).toBe(true);
  answerPages(next, fixture);
  await settle();
  continuation.respond({ rows: first.slice(0, 3), total: 53 });
  superseded.respond({ rows: [second], total: 1 });
  await settle();
  expect(summary()).toBe("Showing 0 of 0 cards");
  expect(find(".done-history .empty-results").textContent).toContain("No matching cards.");
  expect(document.activeElement).toBe(field);

  async function traverse(direction: "back" | "forward", label: string) {
    const next = calls.length;
    window.history[direction]();
    await vi.waitFor(() => expect(location.hash).toBe(`${scope}&label=run%3A${label}`));
    call(next, "card.page", { ...scoped, label: `run:${label}` });
    answerPages(next, fixture);
    await settle();
    expect(field.value).toBe(`run:${label}`);
  }
  await traverse("back", "second");
  expect(summary()).toBe("Showing 1 of 1 card");
  expect(document.activeElement).toBe(field);
  await traverse("forward", "missing");
  expect(summary()).toBe("Showing 0 of 0 cards");
  expect(document.activeElement).toBe(field);
  await traverse("back", "second");

  next = calls.length;
  button("#60 Review other run").click();
  call(next, "card.show", { identity: "alpha", card: 60 }).respond(detail(second, "Synthetic body"));
  await settle();
  expect(find<HTMLAnchorElement>(".card-link").hash).toBe("#history/card-60?repo=sample&archived=1&label=run%3Asecond");
  button("Edit card").click();
  input(".editor textarea", "Draft edit");
  window.history.back();
  await vi.waitFor(() => expect(dialog().getAttribute("aria-labelledby")).toBe("discard-heading"));
  button("Discard changes").click();
  await vi.waitFor(() => expect(host.querySelector("dialog")).toBeNull());

  next = calls.length;
  button("Clear label").click();
  call(next, "card.page", scoped);
  answerPages(next, fixture);
  await settle();
  expect(location.hash).toBe(scope);
  expect(summary()).toBe("Showing 50 of 54 cards");
  expect(search.value).toBe("Review");
  expect(field.value).toBe("");
  expect(document.activeElement).toBe(field);
  await traverse("back", "second");
  expect(host.querySelector("dialog")).toBeNull();
});

test("ignores invalid columns and drops removed repositories after reading the board catalog", async () => {
  resizeBoard(false);
  window.history.replaceState(null, "", "#board?repo=C%3A%5Cfixture%5Cprivate&column=Removed");
  window.dispatchEvent(new HashChangeEvent("hashchange"));
  expect(location.hash).toBe("#board");
  window.history.replaceState(null, "", "#board?repo=retired&column=Removed&range=7d");
  window.dispatchEvent(new HashChangeEvent("hashchange"));
  expect(location.hash).toBe("#board?repo=retired");
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([row(4, "Current card", "Backlog", 1, "sample")]);
  await settle();
  expect(location.hash).toBe("#board");
  expect(find<HTMLSelectElement>(".status-picker select").value).toBe("Backlog");
  expect(find<HTMLSelectElement>(".board-filters select").value).toBe("");
  expect(calls).toHaveLength(1);
});

test("preserves both directions of browser history when keeping a dirty new or edited card", async () => {
  window.history.replaceState(null, "", "#board");
  window.dispatchEvent(new HashChangeEvent("hashchange"));
  connect("alpha");
  const fixture = row(12, "Ready plan", "Ready", 1, "sample");
  call(0, "board", { identity: "alpha" }).respond([fixture]);
  await settle();
  const status = find<HTMLSelectElement>(".status-picker select");
  changeSelect(status, "Ready");
  changeSelect(status, "Verify");
  window.history.back();
  await vi.waitFor(() => expect(location.hash).toBe("#board?column=Ready"));
  button("New card").click();
  const title = input(".editor input", "Local draft");
  title.focus();
  window.history.forward();
  await vi.waitFor(() => expect(dialog().getAttribute("aria-labelledby")).toBe("discard-heading"));
  expect(location.hash).toBe("#board?column=Ready");
  button("Keep editing").click();
  expect(document.activeElement).toBe(title);
  expect(title.value).toBe("Local draft");
  window.history.forward();
  await vi.waitFor(() => expect(dialog().getAttribute("aria-labelledby")).toBe("discard-heading"));
  button("Discard changes").click();
  await vi.waitFor(() => expect(location.hash).toBe("#board?column=Verify"));
  expect(status.value).toBe("Verify");
  window.history.back();
  await vi.waitFor(() => expect(location.hash).toBe("#board?column=Ready"));

  button("#12 Ready plan").click();
  call(1, "card.show", { identity: "alpha", card: 12 }).respond(detail(fixture, "Fixture text"));
  await settle();
  button("Edit card").click();
  const body = input(".editor textarea", "Local edit");
  body.focus();
  window.history.back();
  await vi.waitFor(() => expect(dialog().getAttribute("aria-labelledby")).toBe("discard-heading"));
  expect(location.hash).toBe("#card-12?column=Ready");
  button("Keep editing").click();
  expect(body.value).toBe("Local edit");
  expect(document.activeElement).toBe(body);
  window.history.back();
  await vi.waitFor(() => expect(dialog().getAttribute("aria-labelledby")).toBe("discard-heading"));
  button("Discard changes").click();
  await vi.waitFor(() => expect(host.querySelector("dialog")).toBeNull());
  expect(location.hash).toBe("#board?column=Ready");
  window.history.forward();
  await vi.waitFor(() => expect(dialog().open).toBe(true));
  expect(location.hash).toBe("#card-12?column=Ready");
  expect(host.querySelector(".editor")).toBeNull();

  call(2, "card.show", { identity: "alpha", card: 12 }).respond(detail(fixture, "Fixture text"));
  await settle();
  button("Edit card").click();
  const edit = input(".editor textarea", "Keep this edit");
  window.location.hash = "#history?repo=sample&search=fixture";
  await vi.waitFor(() => expect(dialog().getAttribute("aria-labelledby")).toBe("discard-heading"));
  expect(location.hash).toBe("#card-12?column=Ready");
  button("Keep editing").click();
  expect(edit.value).toBe("Keep this edit");
  window.history.back();
  await vi.waitFor(() => expect(dialog().getAttribute("aria-labelledby")).toBe("discard-heading"));
  button("Discard changes").click();
  await vi.waitFor(() => expect(location.hash).toBe("#board?column=Ready"));
  window.history.forward();
  await vi.waitFor(() => expect(location.hash).toBe("#card-12?column=Ready"));
  window.history.forward();
  await vi.waitFor(() => expect(location.hash).toBe("#history?repo=sample"));
  expect(find("h1").textContent).toBe("Done history");
});

test("copies only shareable scope into the card URL", async () => {
  resizeBoard(false);
  const card = row(18, "Draft notes", "In progress", 1, "sample");
  const localSearch = "Draft notes";
  const scope = "repo=sample&column=In+progress";
  const unknown = `chat_id=demo-chat&search=remote-text&cursor=fixture-50&identity=alpha&efforts=unused`;
  window.history.replaceState(null, "", `/?token=${token}#board?${scope}&${unknown}`);
  window.dispatchEvent(new HashChangeEvent("hashchange"));
  expect(location.search).toBe("");
  expect(location.hash).toBe(`#board?${scope}`);
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([card]);
  await settle();
  call(1, "board", { identity: "alpha", repo: "sample" }).respond([card]);
  await settle();
  expect(find<HTMLInputElement>(".board-filters input").value).toBe("");
  expect(find<HTMLSelectElement>(".status-picker select").value).toBe("In progress");
  input(".board-filters input", localSearch);
  call(2, "board", { identity: "alpha", repo: "sample", search: localSearch }).respond([card]);
  await settle();
  expect(location.hash).toBe(`#board?${scope}`);
  button("#18 Draft notes").click();
  call(3, "card.show", { identity: "alpha", card: 18 }).respond(detail(card, "Fixture content."));
  await settle();
  const copied = find<HTMLAnchorElement>(".card-link").href;
  expect(copied).toBe(new URL(`/#card-18?${scope}`, location.origin).href);
  expect(location.href).toBe(copied);
  button("Close").click();
  expect(location.hash).toBe(`#board?${scope}`);
  expect(find<HTMLInputElement>(".board-filters input").value).toBe(localSearch);

  unmount();
  window.history.replaceState(null, "", copied);
  unmount = render(() => <BoardApp />, host);
  expect(find<HTMLInputElement>(".board-filters input").value).toBe("");
  expect(dialog().open).toBe(true);
  button("Close").click();
  expect(location.hash).toBe(`#board?${scope}`);
});

test("opens a dependency outside the current filter", async () => {
  resizeBoard(false);
  const blocked = row(12, "Blocked outline", "Verify", 1, "sample");
  const dependency = row(123, "Prepare notes", "Ready", 1, "other");
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([dependency, blocked]);
  await settle();
  const repo = find<HTMLSelectElement>(".toolbar select");
  repo.value = "sample";
  repo.dispatchEvent(new Event("change", { bubbles: true }));
  call(1, "board", { identity: "alpha", repo: "sample" }).respond([blocked]);
  await settle();
  const status = find<HTMLSelectElement>(".status-picker select");
  status.value = "Verify";
  status.dispatchEvent(new Event("change", { bubbles: true }));
  const search = find<HTMLInputElement>("input[type=search]");
  search.value = "blocked";
  search.dispatchEvent(new Event("input", { bubbles: true }));
  call(2, "board", { identity: "alpha", repo: "sample", search: "blocked" }).respond([blocked, dependency]);
  await settle();
  const cardButton = button("#12 Blocked outline");
  cardButton.focus();
  cardButton.click();
  call(3, "card.show", { identity: "alpha", card: 12 }).respond({
    ...detail(blocked, "A blocked card."), blocked_by: [123],
  });
  await settle();

  const dependencyButton = button("#123 Prepare notes · Ready");
  button("Edit card").click();
  const body = input(".editor textarea", "Still editing the blocked card");
  body.focus();
  dependencyButton.click();
  expect(location.hash).toBe("#card-12?repo=sample&column=Verify");
  expect(calls).toHaveLength(4);
  button("Keep editing").click();
  expect(document.activeElement).toBe(body);
  expect(body.value).toBe("Still editing the blocked card");
  dependencyButton.focus();
  dependencyButton.click();
  button("Discard changes").click();
  expect(document.activeElement).toBe(find("#card-dialog-heading"));
  expect(find("#card-dialog-heading").textContent?.trim()).toBe("#123");
  expect(location.hash).toBe("#card-123?repo=sample&column=Verify");
  call(4, "card.show", { identity: "alpha", card: 123 }).respond(detail(dependency, "A prerequisite."));
  await settle();
  expect(find(".preview:not([hidden]) .card-meta").textContent).toBe("other · Ready");

  button("Edit card").click();
  input(".editor input", "Unsaved dependency title");
  button("Back to previous card").click();
  expect(location.hash).toBe("#card-123?repo=sample&column=Verify");
  button("Discard changes").click();
  await settle();
  expect(find("#card-dialog-heading").textContent).toContain("#12 Blocked outline");
  expect(location.hash).toBe("#card-12?repo=sample&column=Verify");
  expect(document.activeElement).toBe(dependencyButton);
  button("Close").click();
  await settle();
  expect(document.activeElement).toBe(cardButton);
  expect(repo.value).toBe("sample");
  expect(status.value).toBe("Verify");
  expect(search.value).toBe("blocked");
  expect(host.querySelectorAll(".column:not([hidden]) .card")).toHaveLength(1);
  expect(calls.filter(({ body }) => body.method === "board")).toHaveLength(3);
  expect(location.hash).toBe("#board?repo=sample&column=Verify");
});

test("opens a bounded blocking chain without losing the board", async () => {
  rawPages = true;
  const label = "run:synthetic + review";
  const scope = "?repo=sample&column=Ready&label=run%3Asynthetic+%2B+review";
  window.history.replaceState(null, "", `#board${scope}`);
  window.dispatchEvent(new HashChangeEvent("hashchange"));
  const blocked = { ...row(12, "Review plan", "Ready", 1, "sample"), labels: [label] };
  const direct = row(15, "Prepare notes", "Ready", 2, "sample");
  const deeper = row(21, "Check references", "Backlog", 3, "sample");
  connect("alpha");
  answerPages(0, [blocked, direct, deeper]);
  await settle();
  expect(columnCards("Ready")).toEqual(["#12 Review plan"]);
  expect(columnCards("Backlog")).toEqual([]);
  const trigger = button("#12 Review plan");
  trigger.focus();
  trigger.click();
  call(6, "card.show", { identity: "alpha", card: 12 }).respond({
    ...detail(blocked, "Synthetic blocked card."), blocked_by: [15, 21, 30, 31, 32],
  });
  await settle();
  const disclosure = button("Blocking chain");
  expect(disclosure.getAttribute("aria-expanded")).toBe("false");
  expect(calls).toHaveLength(7);
  disclosure.focus();
  disclosure.click();
  expect(disclosure.getAttribute("aria-expanded")).toBe("true");
  expect(find(".blocker-chain [role=status]").textContent).toContain("Loading");
  const shared: CardBlockerNode = {
    card: 21, status: "local", target: { title: deeper.title, column: deeper.column }, blockers: [],
  };
  call(7, "card.blocker_chain", { identity: "alpha", card: 12, repo: "sample" }).respond({
    identity: "alpha", card: 12, repo: "sample",
    blockers: [
      {
        card: 15, status: "local", target: { title: direct.title, column: direct.column, wait: "dependencies" },
        blockers: [{ ...shared, blockers: [{
          card: 12, status: "local", target: { title: blocked.title, column: blocked.column },
          revisit: "cycle", blockers: [],
        }] }],
      },
      { ...shared, revisit: "repeated" },
      { card: 30, status: "archived", target: { title: "Old fixture", column: "Done" }, blockers: [] },
      { card: 31, status: "missing", blockers: [] },
      { card: 32, status: "cross_repository", blockers: [] },
    ],
    truncated: true,
  });
  await settle();
  const chain = find(".blocker-chain");
  expect(chain.textContent).toContain("Waiting on dependencies");
  expect(chain.textContent).toContain("Review plan · Ready · Cycle");
  expect(chain.textContent).toContain("Check references · Backlog · Repeated");
  expect(chain.textContent).toContain("Old fixture · Done · Archived");
  expect(chain.textContent).toContain("#31 · Missing");
  expect(chain.textContent).toContain("#32 · Cross-repository");
  expect(chain.textContent).toContain("More dependencies beyond the display limit.");
  expect(chain.querySelectorAll("a")).toHaveLength(5);

  const link = find<HTMLAnchorElement>('.blocker-chain ul ul a[href*="card-21"]');
  expect(link.hash).toBe(`#card-21${scope}`);
  link.focus();
  // jsdom does not synthesize native link activation from Enter.
  link.click();
  expect(location.hash).toBe(`#card-21${scope}`);
  call(8, "card.show", { identity: "alpha", card: 21 }).respond(detail(deeper, "A deeper prerequisite."));
  await settle();
  expect(document.activeElement).toBe(find("#card-dialog-heading"));
  expect(document.activeElement?.textContent).toContain("Check references");

  button("Back to previous card").click();
  await settle();
  expect(location.hash).toBe(`#card-12${scope}`);
  expect(disclosure.getAttribute("aria-expanded")).toBe("true");
  expect(document.activeElement).toBe(link);
  button("Close").click();
  await settle();
  expect(location.hash).toBe(`#board${scope}`);
  expect(document.activeElement).toBe(trigger);
  expect(find<HTMLInputElement>(".run-label-filter input").value).toBe(label);
  expect(calls.filter(({ body }) => body.method === "card.page")).toHaveLength(6);
  expect(sessions).toHaveLength(0);
});

test("ignores late blocking chains after a repository change and dismissal", async () => {
  const old = row(12, "Old repo card", "Ready", 1, "sample");
  const current = row(22, "New repo card", "Ready", 1, "other");
  const fixture = [old, current];
  const obsolete = {
    identity: "alpha",
    blockers: [{
      card: 99, status: "local" as const, target: { title: "Obsolete dependency", column: "Ready" }, blockers: [],
    }],
    truncated: false,
  };
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond(fixture);
  await settle();
  button("#12 Old repo card").click();
  call(1, "card.show", { identity: "alpha", card: 12 })
    .respond({ ...detail(old, "Old fixture"), blocked_by: [99] });
  await settle();
  button("Blocking chain").click();
  const pending = call(2, "card.blocker_chain", { identity: "alpha", card: 12, repo: "sample" });

  const repo = find<HTMLSelectElement>(".board-filters select");
  repo.value = "other";
  repo.dispatchEvent(new Event("change", { bubbles: true }));
  expect(pending.init.signal?.aborted).toBe(true);
  call(3, "board", { identity: "alpha", repo: "other" }).respond(fixture);
  await settle();
  button("#22 New repo card").click();
  const shown = { ...detail(current, "New fixture"), blocked_by: [100] };
  call(4, "card.show", { identity: "alpha", card: 22 }).respond(shown);
  await settle();
  button("Blocking chain").click();
  const dismissed = call(5, "card.blocker_chain", { identity: "alpha", card: 22, repo: "other" });
  pending.respond({ ...obsolete, card: 12, repo: "sample" });
  await settle();
  expect(find(".blocker-chain [role=status]").textContent).toContain("Loading");
  expect(host.textContent).not.toContain("Obsolete dependency");

  button("Close").click();
  expect(dismissed.init.signal?.aborted).toBe(true);
  button("#22 New repo card").click();
  call(6, "card.show", { identity: "alpha", card: 22 }).respond(shown);
  dismissed.respond({ ...obsolete, card: 22, repo: "other" });
  await settle();
  expect(button("Blocking chain").getAttribute("aria-expanded")).toBe("false");
  expect(host.textContent).not.toContain("Obsolete dependency");
  expect(calls).toHaveLength(7);
});

test("opens unlisted dependencies and reports missing and archived cards", async () => {
  const blocked = row(12, "Blocked outline", "Backlog", 1);
  const archived = row(21, "Prior notes", "Done", 1);
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([blocked]);
  await settle();
  button("#12 Blocked outline").click();
  call(1, "card.show", { identity: "alpha", card: 12 }).respond({
    ...detail(blocked, "A blocked card."), blocked_by: [99, 21],
  });
  await settle();

  const missing = button("#99 · Status unavailable");
  missing.click();
  call(2, "card.show", { identity: "alpha", card: 99 }).refuse(-32005, []);
  await settle();
  expect(find(".preview:not([hidden]) [role=alert]").textContent).toBe("The requested card could not be found.");
  expect(button("Retry").closest("[hidden]")).toBeNull();
  button("Back to previous card").click();
  await settle();
  expect(document.activeElement).toBe(missing);

  button("#21 · Status unavailable").click();
  call(4, "card.show", { identity: "alpha", card: 21 }).respond({ ...detail(archived, "Prior work."), archived_ms: 1 });
  await settle();
  expect(find(".preview:not([hidden]) .card-meta").textContent).toBe("Inbox · Done · Archived");
});

test("preserves unsaved editor text through background reads and viewport changes", async () => {
  vi.useFakeTimers();
  const original = row(12, "Synthetic card", "Verify", 1);
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([original]);
  await vi.advanceTimersByTimeAsync(0);
  button("#12 Synthetic card").click();
  call(1, "card.show", { identity: "alpha", card: 12 }).respond(detail(original, "Original body"));
  await vi.advanceTimersByTimeAsync(0);
  button("Edit card").click();
  editFields("Unsaved title", "Unsaved body");
  const title = find<HTMLInputElement>(".editor input");
  const body = find<HTMLTextAreaElement>(".editor textarea");
  body.focus();

  resizeBoard(false);
  expect(button("Close")).toBeDefined();
  await vi.advanceTimersByTimeAsync(30_000);
  const refreshed = { ...original, title: "Changed on the server" };
  call(2, "board", { identity: "alpha" }).respond([refreshed]);
  call(3, "card.show", { identity: "alpha", card: 12 }).respond(detail(refreshed, "New body from server"));
  await vi.advanceTimersByTimeAsync(0);
  expect(find(".preview h2").textContent).toContain("Changed on the server");
  resizeBoard(true);
  expect(find(".editor input")).toBe(title);
  expect(find(".editor textarea")).toBe(body);
  expect(document.activeElement).toBe(body);
  expect(title.value).toBe("Unsaved title");
  expect(body.value).toBe("Unsaved body");
  expect(sessions).toHaveLength(0);
});

test("filters_and_opens_cards_without_showing_late_previews", async () => {
  const first = row(51, "Draft outline", "Ready", 3, "sample");
  const second = row(52, "Review outline", "Ready", 4, "sample");
  const other = row(53, "Revise summary", "Verify", 1, "other");
  const issue = new URL("/issues/18", location.href).href;
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([first, second, other]);
  await settle();

  const filter = find<HTMLSelectElement>("select");
  expect(document.activeElement).toBe(filter);
  expect(Array.from(filter.options, (option) => option.value)).toEqual(["", "other", "sample"]);
  filter.value = "sample";
  filter.dispatchEvent(new Event("change", { bubbles: true }));
  call(1, "board", { identity: "alpha", repo: "sample" }).respond([first, second]);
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
  expect(button("#51 Draft outline · Ready")).toBeDefined();
  expect(button("#53 Revise summary · Verify")).toBeDefined();
  expect(preview.textContent).toContain("Review examples");
  expect(find<HTMLAnchorElement>(".preview a:not(.card-link)").href).toBe(issue);
  expect(preview.textContent).not.toContain("An obsolete preview");
  expect(document.activeElement).toBe(find("#card-dialog-heading"));
  button("Close").click();
  await settle();
  expect(document.activeElement).toBe(button("#52 Review outline"));
});

test("discards_late_lists_and_details_when_the_scope_changes", async () => {
  vi.useFakeTimers();
  const old = row(8, "Old identity card", "Backlog", 1, "sample");
  const current = row(8, "Current identity card", "Ready", 1);
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([old]);
  await vi.advanceTimersByTimeAsync(0);
  button("#8 Old identity card").click();
  const oldSelection = call(1, "card.show", { identity: "alpha", card: 8 });

  const filter = find<HTMLSelectElement>("select");
  filter.value = "sample";
  filter.dispatchEvent(new Event("change", { bubbles: true }));
  const oldFilter = call(2, "board", { identity: "alpha", repo: "sample" });
  expect(host.textContent).not.toContain(old.title);
  expect(host.querySelector("time")).toBeNull();
  filter.value = "";
  filter.dispatchEvent(new Event("change", { bubbles: true }));
  call(3, "board", { identity: "alpha" }).respond([old]);
  await vi.advanceTimersByTimeAsync(0);
  expect(oldFilter.init.signal?.aborted).toBe(true);
  oldFilter.respond([row(80, "Obsolete filter result", "Backlog", 1)]);
  await vi.advanceTimersByTimeAsync(0);
  expect(host.textContent).not.toContain("Obsolete filter result");
  expect(host.textContent).toContain(old.title);

  button("#8 Old identity card").click();
  const oldIdentity = call(4, "card.show", { identity: "alpha", card: 8 });
  button("Change connection").click();
  expect(host.textContent).not.toContain(old.title);
  expect(host.querySelector(".preview")).toBeNull();
  connect("beta");
  call(5, "board", { identity: "beta" }).respond([current]);
  await vi.advanceTimersByTimeAsync(0);
  expect(Array.from(find<HTMLSelectElement>("select").options, (option) => option.value)).toEqual([""]);
  button("#8 Current identity card").click();
  call(6, "card.show", { identity: "beta", card: 8 }).respond(detail(current, "Current details"));
  await vi.advanceTimersByTimeAsync(0);

  oldIdentity.respond(detail(old, "Private old details"));
  oldSelection.fail(401);
  await vi.advanceTimersByTimeAsync(0);
  expect(host.textContent).not.toContain("Private old details");
  expect(host.textContent).not.toContain(old.title);
  expect(find(".preview").textContent).toContain("Current details");
});

test("prefills_personal_and_focuses_the_token_on_first_connect", () => {
  const identity = find<HTMLInputElement>("input:not([type])");
  const password = find<HTMLInputElement>("input[type=password]");
  expect(identity.value).toBe("personal");
  expect(document.activeElement).toBe(password);
  password.value = token;
  button("Connect").click();
  call(0, "board", { identity: "personal" });
});

test("opens a direct card link and keeps its hash when declining navigation", async () => {
  window.history.replaceState(null, "", "#card-82");
  window.dispatchEvent(new HashChangeEvent("hashchange"));
  expect(calls).toHaveLength(0);
  const linked = row(82, "A linked card", "Done", 1);
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([]);
  expect(dialog().getAttribute("aria-labelledby")).toBe("card-dialog-heading");
  call(1, "card.show", { identity: "alpha", card: 82 }).respond({
    ...detail(linked, "A card body."),
    item: "sample#82", migrated_from: "sample#41",
    run: { attempt: 2, last_verdict: { attempt: 1, result: "fail" }, needs_you_reason: "config_changed" },
    history: [{ id: 1, actor: "user", kind: "moved", at_ms: 1, detail_json: '{"to":"Done"}' }],
  });
  await settle();
  expect(find(".preview h2").textContent).toBe("#82 A linked card");
  expect(find<HTMLAnchorElement>(".card-link").hash).toBe("#card-82");
  expect(find(".run-facts").textContent).toContain("fail (attempt 1)");
  expect(find(".run-facts").textContent).toContain("config changed");
  expect(dialog().textContent).toContain("sample#41");
  expect(find(".card-history").textContent).toContain('{"to":"Done"}');

  button("Edit card").click();
  const body = input(".editor textarea", "Unsaved body");
  body.focus();
  window.history.pushState(null, "", "#card-91");
  window.dispatchEvent(new HashChangeEvent("hashchange"));
  expect(location.hash).toBe("#card-82");
  expect(calls).toHaveLength(2);
  button("Keep editing").click();
  expect(document.activeElement).toBe(body);
  expect(body.value).toBe("Unsaved body");

  window.history.back();
  await vi.waitFor(() => expect(find("#discard-heading")).toBeDefined());
  expect(location.hash).toBe("#card-82");
  button("Discard changes").click();
  await vi.waitFor(() => expect(location.hash).toBe("#card-91"));
  const next = row(91, "Another linked card", "Done", 1);
  call(2, "card.show", { identity: "alpha", card: 91 }).respond(detail(next, "A second body"));
  await settle();
  expect(find("#card-dialog-heading").textContent).toBe("#91 Another linked card");
  expect(host.querySelector(".editor")).toBeNull();
  button("Close").click();
  await settle();
  expect(host.querySelector(".preview")).toBeNull();
  expect(location.hash).toBe("#board");
  expect(document.activeElement).toBe(find("#column-backlog"));
});

function cleanupCall<Name extends "cleanup.inventory" | "cleanup.apply">(method: Name, params: BoardRpc[Name]["params"]) {
  return call(calls.map((request) => request.body.method).lastIndexOf(method), method, params);
}

function cleanupRequests() {
  return calls.filter((request) => request.body.method.startsWith("cleanup."));
}

function answerRepositoryOverview() {
  lastUsageCall("status.overview", { identity: "alpha" }).respond({
    ...USAGE_STATUS,
    repos: ["sample", "standby"].map((repo) => ({ repo, path: "/fixture/private-checkout", queue: "none", state: "idle", waiting: [] })),
  });
}

const cleanupId = "0123456789abcdef0123456789abcdef.0123456789abcdef0123456789abcdef";
const quarantine: CleanupEntry = {
  repo: "sample", path: "sample/quarantine", kind: "quarantined_directory", age_ms: 172_800_000,
  bytes: 512, protected: false, reason: "empty_quarantine", candidate_id: cleanupId,
};

async function openCleanup(hash = "#cleanup", entries: CleanupEntry[] = [quarantine], apply_supported = true) {
  window.history.replaceState(null, "", hash);
  window.dispatchEvent(new HashChangeEvent("hashchange"));
  connect("alpha");
  answerRepositoryOverview();
  await settle();
  cleanupCall("cleanup.inventory", { identity: "alpha", repo: "sample" }).respond({ identity: "alpha", apply_supported, entries });
  await settle();
}

function cleanupSummary(selector = ".cleanup-plan-sizes") {
  return Object.fromEntries([...host.querySelectorAll(`${selector} > div`)].map((item) => [
    item.querySelector("dt")?.textContent, item.querySelector("dd")?.textContent,
  ]));
}

function planCheckbox(path: string) {
  return find<HTMLInputElement>(`input[type=checkbox][aria-label="Include ${path} in cleanup plan"]`);
}

test("cleanup shows protected and unsupported entries but only offers eligible plan selections", async () => {
  await openCleanup("#cleanup", [
    { repo: "sample", path: "sample/active", kind: "worktree", age_ms: 2, bytes: 4096, protected: true, reason: "active", candidate_id: cleanupId },
    { repo: "sample", path: "sample/clean", kind: "worktree", age_ms: 3_600_000, bytes: 1024, protected: false, reason: "clean_merged", candidate_id: cleanupId },
    { ...quarantine, path: "sample/dirty-a", protected: true, reason: "dirty", bytes: 2048, age_ms: null },
    { ...quarantine, path: "sample/dirty-b", protected: true, reason: "dirty", bytes: 256, age_ms: null },
    quarantine,
    { ...quarantine, path: "sample/retained", protected: true, reason: "retained", bytes: 128, age_ms: null },
    { ...quarantine, path: "sample/unsafe", protected: true, reason: "outside_root", bytes: 64, age_ms: null },
    { repo: "sample", path: "sample/unknown", kind: "git_admin", age_ms: null, bytes: null, protected: false, reason: "stale_admin" },
    { ...quarantine, path: "sample/unmeasured", bytes: null, age_ms: 60_000, candidate_id: `a${cleanupId.slice(1)}` },
  ]);
  expect(cleanupSummary()).toEqual({
    "Selected eligible entries": "0 of 2",
    "Known reclaimable bytes (recorded)": "0 B",
    "Selected entries with unknown size": "0",
  });
  expect([...host.querySelectorAll(".cleanup-exclusion summary")].map((item) => item.textContent)).toEqual([
    "Active work (1)", "Clean and merged (1)", "Local changes or extra files (2)",
    "Retained work (1)", "Outside the workspace boundary (1)", "Stale Git admin entry (1)",
  ]);
  const dirty = [...host.querySelectorAll(".cleanup-exclusion")].find((item) => item.textContent?.includes("Local changes"))!;
  expect([...dirty.querySelectorAll("li")].map((item) => item.textContent)).toEqual(["sample/dirty-a", "sample/dirty-b"]);
  expect(find(".cleanup-entries").textContent).toContain("Protected · Active work");
  expect(find(".cleanup-entries").textContent).toContain("Read-only · Stale Git admin entry");
  expect(host.querySelectorAll(".cleanup-entries button")).toHaveLength(2);
  expect([...host.querySelectorAll(".cleanup-entries input")].map((item) => item.getAttribute("aria-label"))).toEqual([
    "Include sample/quarantine in cleanup plan", "Include sample/unmeasured in cleanup plan",
  ]);
  const paths = () => [...host.querySelectorAll(".cleanup-entry-path")].map((value) => value.textContent?.trim());
  expect(paths()).toHaveLength(9);
  planCheckbox("sample/quarantine").focus();
  expect(document.activeElement).toBe(planCheckbox("sample/quarantine"));
  planCheckbox("sample/quarantine").labels![0].click();
  changeSelect(find(".cleanup-sort"), "age");
  expect(paths().slice(0, 4)).toEqual(["sample/quarantine", "sample/clean", "sample/unmeasured", "sample/active"]);
  changeSelect(find(".cleanup-sort"), "size");
  expect(paths().slice(0, 3)).toEqual(["sample/active", "sample/dirty-a", "sample/clean"]);
  expect(planCheckbox("sample/quarantine").checked).toBe(true);
  expect(cleanupRequests()).toHaveLength(1);
});

test("cleanup shows repository reclaimable bytes and unknown sizes outside the inventory table", async () => {
  const protectedPath = `sample/${"retained".repeat(16)}`;
  await openCleanup("#cleanup/sample", [
    quarantine,
    { ...quarantine, path: "sample/zero", bytes: 0, candidate_id: `a${cleanupId.slice(1)}` },
    { ...quarantine, path: "sample/unmeasured", bytes: null, candidate_id: `b${cleanupId.slice(1)}` },
    { ...quarantine, path: "sample/omitted", bytes: undefined, candidate_id: `c${cleanupId.slice(1)}` },
    { ...quarantine, path: protectedPath, bytes: 4096, protected: true, reason: "retained" },
    { ...quarantine, path: "sample/active", bytes: null, protected: true, reason: "active" },
  ]);
  const totals = {
    "Known reclaimable bytes (recorded)": "512 B",
    "Eligible entries with unknown size": "2",
  };
  expect(cleanupSummary(".cleanup-repo-sizes")).toEqual(totals);
  expect(find(".cleanup-repo-sizes").closest("table")).toBeNull();
  expect(find(".cleanup-entries").closest(".usage-scroll")).toBeNull();
  const entries = [...host.querySelectorAll(".cleanup-entries tbody tr")];
  const entry = (path: string) => entries.find((item) => item.querySelector(".cleanup-entry-path")?.textContent === path);
  expect(entry("sample/zero")?.querySelector("td:nth-child(3) > :last-child")?.textContent).toBe("0 B");
  expect(entry("sample/unmeasured")?.querySelector("td:nth-child(3) > :last-child")?.textContent).toBe("Unknown");
  expect(entry(protectedPath)?.textContent).toContain("Protected · Retained work");
  expect(entry(protectedPath)?.querySelector("button, input")).toBeNull();
  planCheckbox("sample/zero").click();
  expect(cleanupSummary(".cleanup-repo-sizes")).toEqual(totals);
  expect(cleanupRequests()).toHaveLength(1);
});

test("cleanup totals only selected known bytes and counts unknown sizes separately", async () => {
  await openCleanup("#cleanup/sample", [
    quarantine,
    { ...quarantine, path: "sample/unmeasured", bytes: null, candidate_id: `a${cleanupId.slice(1)}` },
    { ...quarantine, path: "sample/omitted", bytes: undefined, candidate_id: `b${cleanupId.slice(1)}` },
    { ...quarantine, path: "sample/zero", bytes: 0, candidate_id: `c${cleanupId.slice(1)}` },
    { ...quarantine, path: "sample/other", bytes: 2048, candidate_id: `d${cleanupId.slice(1)}` },
  ]);
  for (const path of ["sample/quarantine", "sample/unmeasured", "sample/omitted", "sample/zero"]) planCheckbox(path).click();
  expect(cleanupSummary()).toEqual({
    "Selected eligible entries": "4 of 5",
    "Known reclaimable bytes (recorded)": "512 B",
    "Selected entries with unknown size": "2",
  });
  planCheckbox("sample/quarantine").click();
  expect(cleanupSummary()).toEqual({
    "Selected eligible entries": "3 of 5",
    "Known reclaimable bytes (recorded)": "0 B",
    "Selected entries with unknown size": "2",
  });
  expect(cleanupRequests()).toHaveLength(1);
});

test("cleanup previews and copies a read-only plan without creating a write session", async () => {
  const writeText = vi.fn().mockRejectedValueOnce(new Error("clipboard denied")).mockResolvedValue(undefined);
  vi.stubGlobal("navigator", { clipboard: { writeText }, onLine: true });
  await openCleanup("#cleanup/sample", [
    quarantine, { ...quarantine, path: "sample/retained", protected: true, reason: "retained" },
  ]);
  const refreshedAt = find<HTMLTimeElement>(".cleanup .read-updated time").dateTime;
  expect(find(".cleanup .read-updated").textContent).toContain("Last refreshed");
  expect(button("View plan preview").disabled).toBe(true);
  planCheckbox("sample/quarantine").click();
  const view = button("View plan preview");
  view.click();
  expect(view.getAttribute("aria-expanded")).toBe("true");
  const preview = find<HTMLTextAreaElement>("#cleanup-plan-text");
  expect(preview.readOnly).toBe(true);
  expect(preview.value).toContain("Cleanup plan for sample (alpha)");
  expect(preview.value).toContain(`Last refreshed ${refreshedAt}`);
  expect(preview.value).toContain("sample/quarantine (512 B)");
  expect(preview.value).toContain("Retained work: 1");
  expect(preview.value).not.toContain(cleanupId);
  button("Copy plan").click();
  await settle();
  expect(find(".cleanup-plan-preview [role=status]").textContent).toContain("copy it manually");
  button("Copy plan").click();
  await settle();
  expect(writeText).toHaveBeenLastCalledWith(preview.value);
  expect(find(".cleanup-plan-preview [role=status]").textContent).toBe("Cleanup plan copied.");
  planCheckbox("sample/quarantine").click();
  expect(host.querySelector("#cleanup-plan-text")).toBeNull();
  expect(button("View plan preview").disabled).toBe(true);
  expect(sessions).toHaveLength(0);
  expect(cleanupRequests()).toHaveLength(1);
});

test("cleanup on an unsupported daemon gives the platform reason and has no removal action", async () => {
  await openCleanup("#cleanup/sample", [{ ...quarantine, bytes: null }], false);
  expect(find(".cleanup").textContent).toContain("requires a Windows daemon");
  expect(cleanupSummary()["Selected eligible entries"]).toBe("0 of 0");
  expect(find(".cleanup-exclusion summary").textContent).toBe("Removal unavailable on this daemon (1)");
  expect(host.querySelector(".cleanup-entries input")).toBeNull();
  expect(host.querySelector(".cleanup-entries button")).toBeNull();
});

test("cleanup shows zero totals and disables review for an empty inventory", async () => {
  await openCleanup("#cleanup/sample", []);
  expect(cleanupSummary()).toEqual({
    "Selected eligible entries": "0 of 0",
    "Known reclaimable bytes (recorded)": "0 B",
    "Selected entries with unknown size": "0",
  });
  expect(find(".cleanup").textContent).toContain("No workspace leftovers found.");
  expect(find(".cleanup").textContent).toContain("No entries excluded.");
  expect(button("View plan preview").disabled).toBe(true);
  expect(host.querySelector(".cleanup input")).toBeNull();
  expect(host.querySelector("#cleanup-plan-text")).toBeNull();
  expect(sessions).toHaveLength(0);
});

test("repository cleanup links and the picker scope reads and ignore a superseded repository reply", async () => {
  const sampleSettings = await openRepositories();
  sampleSettings.respond(repoSettings("sample"));
  await settle();
  button("standby").click();
  const link = find<HTMLAnchorElement>(".repositories a[href^='#cleanup/']");
  expect(link.hash).toBe("#cleanup/standby");
  link.click();
  answerRepositoryOverview();
  await settle();
  expect(location.hash).toBe("#cleanup/standby");
  const standby = cleanupCall("cleanup.inventory", { identity: "alpha", repo: "standby" });
  const picker = find<HTMLSelectElement>(".cleanup-repository");
  expect(picker.value).toBe("standby");
  changeSelect(picker, "sample");
  expect(location.hash).toBe("#cleanup/sample");
  expect(standby.init.signal?.aborted).toBe(true);
  cleanupCall("cleanup.inventory", { identity: "alpha", repo: "sample" }).respond({
    identity: "alpha", apply_supported: true, entries: [quarantine],
  });
  standby.respond({ identity: "alpha", apply_supported: true, entries: [{ ...quarantine, repo: "standby", path: "standby/other" }] });
  await settle();
  expect(find(".cleanup-entries").textContent).toContain("sample/quarantine");
  expect(find(".cleanup").textContent).not.toContain("standby/other");
  expect(cleanupRequests()).toHaveLength(2);

  planCheckbox("sample/quarantine").click();
  button("View plan preview").click();
  button("Refresh inventory").click();
  expect(planCheckbox("sample/quarantine").disabled).toBe(true);
  cleanupCall("cleanup.inventory", { identity: "alpha", repo: "sample" }).respond({
    identity: "alpha", apply_supported: true, entries: [{ ...quarantine, repo: "standby", path: "standby/other" }],
  });
  await settle();
  expect(find(".cleanup [role=alert]").textContent).toContain("outside the selected repository");
  expect(find(".cleanup").textContent).not.toContain("standby/other");
  expect(find(".cleanup").textContent).toContain("Plan expired");
  expect(host.querySelector("#cleanup-plan-text")).toBeNull();
  expect(planCheckbox("sample/quarantine").checked).toBe(false);
  expect(button("Preview removal of sample/quarantine").disabled).toBe(true);
  button("Refresh inventory").click();
  cleanupCall("cleanup.inventory", { identity: "alpha", repo: "sample" }).respond({
    identity: "alpha", apply_supported: true, entries: [quarantine],
  });
  await settle();
  expect(planCheckbox("sample/quarantine").checked).toBe(false);
  expect(button("View plan preview").disabled).toBe(true);
  expect(sessions).toHaveLength(0);
});

test("cleanup expires changed candidate IDs before sending removal after a refresh", async () => {
  await openCleanup("#cleanup/sample");
  planCheckbox("sample/quarantine").click();
  button("Refresh inventory").click();
  cleanupCall("cleanup.inventory", { identity: "alpha", repo: "sample" }).respond({
    identity: "alpha", apply_supported: true, entries: [{ ...quarantine }],
  });
  await settle();
  expect(planCheckbox("sample/quarantine").checked).toBe(true);
  button("View plan preview").click();
  button("Preview removal of sample/quarantine").click();
  const confirm = button("Confirm removal");
  confirm.click();
  expect(sessions).toHaveLength(1);

  const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
  document.dispatchEvent(new Event("visibilitychange"));
  visibility.mockReturnValue("visible");
  document.dispatchEvent(new Event("visibilitychange"));
  const changed = { ...quarantine, candidate_id: `a${cleanupId.slice(1)}` };
  cleanupCall("cleanup.inventory", { identity: "alpha", repo: "sample" }).respond({
    identity: "alpha", apply_supported: true, entries: [changed],
  });
  await settle();
  expect(find("dialog [role=alert]").textContent).toContain("preview has expired");
  expect(find(".cleanup").textContent).toContain("Plan expired");
  expect(host.querySelector("#cleanup-plan-text")).toBeNull();
  expect(planCheckbox("sample/quarantine").checked).toBe(false);
  sessions[0].respond();
  await settle();
  expect(confirm.disabled).toBe(true);
  expect(confirm.hidden).toBe(true);
  expect(document.activeElement).toBe(button("Refresh this repository"));
  expect(cleanupRequests().every(({ body }) => body.method === "cleanup.inventory")).toBe(true);
  button("Close preview").click();
  await settle();
  expect(document.activeElement).toBe(button("Refresh inventory"));
  expect(find(".cleanup-outcome[role=status]").textContent).toContain("open a new removal preview");
  planCheckbox("sample/quarantine").click();
  expect(find(".cleanup").textContent).not.toContain("Plan expired");
});

test("cleanup clears the plan and aborts pending confirmation when switching repositories", async () => {
  await openCleanup("#cleanup/sample");
  planCheckbox("sample/quarantine").click();
  button("View plan preview").click();
  button("Preview removal of sample/quarantine").click();
  button("Confirm removal").click();
  expect(sessions).toHaveLength(1);

  window.history.replaceState(null, "", "#cleanup/standby");
  window.dispatchEvent(new HashChangeEvent("hashchange"));
  expect(sessions[0].init.signal?.aborted).toBe(true);
  sessions[0].respond();
  cleanupCall("cleanup.inventory", { identity: "alpha", repo: "standby" }).respond({
    identity: "alpha", apply_supported: true, entries: [{ ...quarantine, repo: "standby", path: "standby/quarantine", bytes: null }],
  });
  await settle();
  expect(planCheckbox("standby/quarantine").checked).toBe(false);
  expect(cleanupSummary(".cleanup-repo-sizes")).toEqual({
    "Known reclaimable bytes (recorded)": "0 B", "Eligible entries with unknown size": "1",
  });
  expect(button("View plan preview").disabled).toBe(true);
  expect(host.querySelector("#cleanup-plan-text")).toBeNull();
  expect(host.querySelector("dialog[open]")).toBeNull();
  expect(find(".cleanup").textContent).not.toContain("sample/quarantine");
  expect(cleanupRequests().map(({ body }) => body.method)).toEqual(["cleanup.inventory", "cleanup.inventory"]);
});

test.each([
  { recorded: true, outcome: "Removed sample/quarantine." },
  { recorded: false, outcome: "Removed sample/quarantine. The daemon could not update the cleanup ledger." },
])("cleanup previews one candidate, cancels before sending, and reports removal with recorded=$recorded",
async ({ recorded, outcome }) => {
  await openCleanup("#cleanup/sample");
  const trigger = button("Preview removal of sample/quarantine");
  trigger.focus();
  trigger.click();
  expect(dialog().textContent).toContain("sample/quarantine");
  expect(dialog().textContent).toContain("2 d");
  expect(dialog().textContent).toContain("512 B");
  expect(dialog().textContent).not.toContain(cleanupId);
  expect(document.activeElement).toBe(button("Cancel"));
  expect(sessions).toHaveLength(0);
  expect(cleanupRequests()).toHaveLength(1);
  press("Escape");
  await settle();
  expect(host.querySelector("dialog[open]")).toBeNull();
  expect(document.activeElement).toBe(trigger);
  expect(sessions).toHaveLength(0);
  expect(cleanupRequests()).toHaveLength(1);

  trigger.click();
  button("Confirm removal").click();
  expect(sessions).toHaveLength(1);
  expect(sessions[0].init.credentials).toBe("same-origin");
  expect(cleanupRequests()).toHaveLength(1);
  sessions[0].respond();
  await settle();
  const apply = cleanupCall("cleanup.apply", { identity: "alpha", repo: "sample", candidate_id: cleanupId, confirm: true });
  expect(apply.init).toMatchObject({ credentials: "same-origin", mode: "same-origin" });
  expect(new Headers(apply.init.headers).get("Authorization")).toBe(`Bearer ${token}`);
  const before = calls.length;
  apply.respond({ type: "removed", recorded });
  await settle();
  expect(calls).toHaveLength(before + 1);
  expect(host.querySelector("dialog[open]")).toBeNull();
  const status = find(".cleanup-outcome[role=status]");
  expect(status.textContent).toBe(outcome);
  expect(document.activeElement).toBe(status);
  cleanupCall("cleanup.inventory", { identity: "alpha", repo: "sample" }).respond({
    identity: "alpha", apply_supported: true, entries: [],
  });
  await settle();
  expect(find(".cleanup").textContent).toContain("No workspace leftovers found.");
});

test.each([
  { type: "unavailable", message: "The daemon could not remove this candidate." },
  { type: "candidate_changed", message: "This candidate changed or is no longer available." },
] as const)("refreshes cleanup after a refused removal ($type) and requires a new preview", async ({ type, message }) => {
  await openCleanup("#cleanup/sample");
  planCheckbox("sample/quarantine").click();
  button("View plan preview").click();
  const trigger = button("Preview removal of sample/quarantine");
  trigger.click();
  const confirm = button("Confirm removal");
  confirm.click();
  sessions[0].respond();
  await settle();
  cleanupCall("cleanup.apply", { identity: "alpha", repo: "sample", candidate_id: cleanupId, confirm: true }).respond({
    type: "refused", reason: { type },
  });
  await settle();
  expect(dialog().textContent).toContain("sample/quarantine");
  expect(find("dialog [role=alert]").textContent).toBe(message);
  expect(confirm.disabled).toBe(true);
  expect(confirm.hidden).toBe(true);
  confirm.click();
  expect(cleanupRequests()).toHaveLength(2);
  expect(location.hash).toBe("#cleanup/sample");
  expect(planCheckbox("sample/quarantine").checked).toBe(false);
  expect(host.querySelector("#cleanup-plan-text")).toBeNull();
  const reinspect = button("Refresh this repository");
  expect(document.activeElement).toBe(reinspect);
  expect(find("#cleanup-preview-description").textContent).toContain("Refresh the inventory for sample");
  reinspect.click();
  const refresh = cleanupCall("cleanup.inventory", { identity: "alpha", repo: "sample" });
  await settle();
  const refreshButton = button("Refresh inventory");
  expect(document.activeElement).toBe(refreshButton);
  expect(refreshButton.getAttribute("aria-disabled")).toBe("true");
  refreshButton.click();
  expect(cleanupRequests()).toHaveLength(3);
  expect(host.querySelector("dialog[open]")).toBeNull();
  expect(find(".cleanup-outcome[role=status]").textContent).toContain(message);
  expect(trigger.disabled).toBe(true);

  refresh.respond({ identity: "alpha", apply_supported: true, entries: [{ ...quarantine }] });
  await settle();
  expect(location.hash).toBe("#cleanup/sample");
  expect(document.activeElement).toBe(refreshButton);
  expect(refreshButton.getAttribute("aria-disabled")).toBe("false");
  expect(planCheckbox("sample/quarantine").checked).toBe(false);
  button("Preview removal of sample/quarantine").click();
  expect(button("Confirm removal").disabled).toBe(false);
  expect(document.activeElement).toBe(button("Cancel"));
  expect(cleanupRequests()).toHaveLength(3);
});

test("retries_rejected_credentials_and_renders_untrusted_content_as_text", async () => {
  const initialUrl = location.href;
  const replacement = crypto.randomUUID();
  const task = row(2, "Read the issue", "Verify", 1);
  connect("alpha");
  call(0, "board", { identity: "alpha" }).fail(401);
  await settle();

  expect(find("[role=alert]").textContent).toContain("token was rejected");
  expect(host.querySelector(".columns")).toBeNull();
  const password = find<HTMLInputElement>("input[type=password]");
  expect(find<HTMLInputElement>("input:not([type])").value).toBe("alpha");
  expect(password.value).toBe("");
  expect(document.activeElement).toBe(password);
  password.value = replacement;
  button("Retry").click();
  call(1, "board", { identity: "alpha" }).respond([task]);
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
  expect(preview.querySelector("b, img, a:not(.card-link)")).toBeNull();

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
  expect(location.href).toBe(new URL("#card-2", initialUrl).href);
  expect(sessionStorage.length).toBe(0);
  expect(document.cookie).toBe("");
});

test("remembers_only_a_valid_connection_and_forgets_it_on_disconnect_or_rejection", async () => {
  connect("alpha");
  expect(localStorage.length).toBe(0);
  call(0, "board", { identity: "alpha" }).respond([]);
  await settle();
  unmount();
  unmount = render(() => <BoardApp />, host);
  const restored = call(1, "board", { identity: "alpha" });
  expect(new Headers(restored.init.headers).get("Authorization")).toBe(`Bearer ${token}`);
  restored.fail(401);
  await settle();
  expect(localStorage.length).toBe(0);
  expect(find<HTMLInputElement>("input[type=password]").value).toBe("");

  find<HTMLInputElement>("input[type=password]").value = token;
  button("Retry").click();
  call(2, "board", { identity: "alpha" }).respond([]);
  await settle();
  expect(localStorage.length).toBe(1);
  button("Change connection").click();
  expect(localStorage.length).toBe(0);
  unmount();
  unmount = render(() => <BoardApp />, host);
  expect(calls).toHaveLength(3);
  expect(find<HTMLInputElement>("input[type=password]").value).toBe("");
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
  call(0, "board", { identity: "alpha" }).respond([task]);
  await vi.advanceTimersByTimeAsync(0);
  button("#28 Review fixtures").click();
  call(1, "card.show", { identity: "alpha", card: 28 }).respond(detail(task, "Preview one"));
  await vi.advanceTimersByTimeAsync(0);

  await vi.advanceTimersByTimeAsync(29_999);
  expect(calls).toHaveLength(2);
  await vi.advanceTimersByTimeAsync(1);
  const pendingList = call(2, "board", { identity: "alpha" });
  const pendingDetail = call(3, "card.show", { identity: "alpha", card: 28 });
  changeVisibility("hidden");
  expect(pendingList.init.signal?.aborted).toBe(true);
  expect(pendingDetail.init.signal?.aborted).toBe(true);
  await vi.advanceTimersByTimeAsync(90_000);
  expect(calls).toHaveLength(4);

  changeVisibility("visible");
  call(4, "board", { identity: "alpha" }).respond([{ ...task }]);
  call(5, "card.show", { identity: "alpha", card: 28 }).respond(detail(task, "Preview two"));
  await vi.advanceTimersByTimeAsync(0);
  expect(find(".preview").textContent).toContain("Preview two");
  expect(button("#28 Review fixtures").getAttribute("aria-pressed")).toBe("true");
  expect(document.activeElement).toBe(find("#card-dialog-heading"));

  pendingDetail.respond(detail(task, "Obsolete background response"));
  await vi.advanceTimersByTimeAsync(0);
  expect(find(".preview").textContent).toContain("Preview two");
});

test("retries_failed_reads_and_rejects_a_timed_out_response", async () => {
  vi.useFakeTimers();
  const task = row(16, "Prepare notes", "Ready", 1);
  connect("alpha");
  const stalled = call(0, "board", { identity: "alpha" });
  await vi.advanceTimersByTimeAsync(10_000);
  expect(stalled.init.signal?.aborted).toBe(true);
  expect(find("[role=alert]").textContent).toContain("timed out");
  button("Retry").click();
  call(1, "board", { identity: "alpha" }).respond([task]);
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

test("recovers automatically after a failed board read", async () => {
  vi.useFakeTimers();
  const task = row(16, "Prepare notes", "Ready", 1);
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([task]);
  await vi.advanceTimersByTimeAsync(0);
  const firstUpdate = new Date().toISOString();

  await vi.advanceTimersByTimeAsync(30_000);
  call(1, "board", { identity: "alpha" }).lose();
  await vi.advanceTimersByTimeAsync(0);
  expect(host.textContent).toContain("Prepare notes");
  expect(find("[role=alert]").textContent).toContain("stale");
  expect(find<HTMLTimeElement>("time").dateTime).toBe(firstUpdate);
  expect(find("time").parentElement?.textContent).toContain("Last updated");

  await vi.advanceTimersByTimeAsync(4_999);
  expect(calls).toHaveLength(2);
  await vi.advanceTimersByTimeAsync(1);
  call(2, "board", { identity: "alpha" }).respond([{ ...task, title: "Review notes" }]);
  await vi.advanceTimersByTimeAsync(0);
  expect(host.textContent).toContain("Review notes");
  expect(host.textContent).not.toContain("Prepare notes");
  expect(host.querySelector("[role=alert]")).toBeNull();
  expect(find<HTMLTimeElement>("time").dateTime).toBe(new Date().toISOString());
});

test("recovers automatically after a board read times out", async () => {
  vi.useFakeTimers();
  const task = row(16, "Prepare notes", "Ready", 1);
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([task]);
  await vi.advanceTimersByTimeAsync(0);
  const firstUpdate = new Date().toISOString();

  await vi.advanceTimersByTimeAsync(30_000);
  const stalled = call(1, "board", { identity: "alpha" });
  await vi.advanceTimersByTimeAsync(9_999);
  expect(stalled.init.signal?.aborted).toBe(false);
  expect(calls).toHaveLength(2);
  await vi.advanceTimersByTimeAsync(1);
  expect(stalled.init.signal?.aborted).toBe(true);
  expect(host.textContent).toContain("Prepare notes");
  expect(find("[role=alert]").textContent).toContain("timed out");
  expect(find("[role=alert]").textContent).toContain("stale");
  expect(find<HTMLTimeElement>("time").dateTime).toBe(firstUpdate);

  await vi.advanceTimersByTimeAsync(5_000);
  const recovery = call(2, "board", { identity: "alpha" });
  stalled.fail(401);
  await vi.advanceTimersByTimeAsync(0);
  expect(find("[role=alert]").textContent).toContain("timed out");
  expect(recovery.init.signal?.aborted).toBe(false);
  recovery.respond([{ ...task, title: "Review notes" }]);
  await vi.advanceTimersByTimeAsync(0);
  expect(host.textContent).toContain("Review notes");
  expect(host.querySelector("[role=alert]")).toBeNull();
  expect(find<HTMLTimeElement>("time").dateTime).toBe(new Date().toISOString());
});

test("caps the retry delay and resets it after manual refresh and recovery", async () => {
  vi.useFakeTimers();
  connect("alpha");
  const query = { identity: "alpha" };
  call(0, "board", query).fail(503);
  await vi.advanceTimersByTimeAsync(0);

  let next = 1;
  for (const delay of [5_000, 10_000, 20_000, 40_000, 60_000, 60_000]) {
    await vi.advanceTimersByTimeAsync(delay - 1);
    expect(calls).toHaveLength(next);
    await vi.advanceTimersByTimeAsync(1);
    call(next++, "board", query).fail(503);
    await vi.advanceTimersByTimeAsync(0);
  }

  button("Refresh board").click();
  const replaced = call(next++, "board", query);
  button("Refresh board").click();
  expect(replaced.init.signal?.aborted).toBe(true);
  call(next++, "board", query).fail(503);
  replaced.fail(401);
  await vi.advanceTimersByTimeAsync(0);

  await vi.advanceTimersByTimeAsync(4_999);
  expect(calls).toHaveLength(next);
  await vi.advanceTimersByTimeAsync(1);
  call(next++, "board", query).fail(503);
  await vi.advanceTimersByTimeAsync(0);
  await vi.advanceTimersByTimeAsync(10_000);
  call(next++, "board", query).respond([]);
  await vi.advanceTimersByTimeAsync(0);

  await vi.advanceTimersByTimeAsync(29_999);
  expect(calls).toHaveLength(next);
  await vi.advanceTimersByTimeAsync(1);
  call(next++, "board", query).fail(503);
  await vi.advanceTimersByTimeAsync(0);
  await vi.advanceTimersByTimeAsync(5_000);
  call(next++, "board", query).respond([]);
  await vi.advanceTimersByTimeAsync(10_000);
  expect(calls).toHaveLength(next);
  expect(host.querySelector("[role=alert]")).toBeNull();
});

test("cancels scheduled retries when hidden or when a query is removed", async () => {
  vi.useFakeTimers();
  const visibility = vi.spyOn(document, "visibilityState", "get");
  const task = row(16, "Prepare notes", "Ready", 1, "sample");
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([task]);
  await vi.advanceTimersByTimeAsync(0);
  button("#16 Prepare notes").click();
  call(1, "card.show", { identity: "alpha", card: 16 }).respond(detail(task, "Keep these details"));
  await vi.advanceTimersByTimeAsync(0);

  await vi.advanceTimersByTimeAsync(30_000);
  call(2, "board", { identity: "alpha" }).fail(503);
  call(3, "card.show", { identity: "alpha", card: 16 }).fail(503);
  await vi.advanceTimersByTimeAsync(0);
  expect(find(".preview").textContent).toContain("Keep these details");
  expect(find(".preview [role=alert]").textContent).toContain("stale");

  visibility.mockReturnValue("hidden");
  document.dispatchEvent(new Event("visibilitychange"));
  await vi.advanceTimersByTimeAsync(120_000);
  expect(calls).toHaveLength(4);
  visibility.mockReturnValue("visible");
  document.dispatchEvent(new Event("visibilitychange"));
  call(4, "board", { identity: "alpha" }).fail(503);
  call(5, "card.show", { identity: "alpha", card: 16 }).fail(503);
  await vi.advanceTimersByTimeAsync(0);

  button("Close").click();
  const filter = find<HTMLSelectElement>("select");
  filter.value = "sample";
  filter.dispatchEvent(new Event("change", { bubbles: true }));
  const filtered = call(6, "board", { identity: "alpha", repo: "sample" });
  expect(host.textContent).not.toContain(task.title);
  expect(host.querySelector("[role=alert], time, .preview")).toBeNull();
  await vi.advanceTimersByTimeAsync(5_000);
  expect(calls).toHaveLength(7);
  filtered.respond([task]);
  await vi.advanceTimersByTimeAsync(0);
  expect(host.textContent).toContain(task.title);
});

test("ends the connection and cancels other retries when a current read is unauthorized", async () => {
  vi.useFakeTimers();
  const task = row(16, "Prepare notes", "Ready", 1);
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([task]);
  await vi.advanceTimersByTimeAsync(0);

  await vi.advanceTimersByTimeAsync(30_000);
  call(1, "board", { identity: "alpha" }).fail(503);
  await vi.advanceTimersByTimeAsync(0);
  button("#16 Prepare notes").click();
  call(2, "card.show", { identity: "alpha", card: 16 }).fail(401);
  await vi.advanceTimersByTimeAsync(0);
  expect(find("[role=alert]").textContent).toContain("token was rejected");
  expect(host.querySelector(".columns, .preview, time")).toBeNull();
  await vi.advanceTimersByTimeAsync(120_000);
  expect(calls).toHaveLength(3);
});

test("discards a late dashboard result after another read rejects authentication", async () => {
  vi.useFakeTimers();
  const task = row(16, "Prepare notes", "Ready", 1);
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([task]);
  await vi.advanceTimersByTimeAsync(30_000);
  const polling = call(1, "board", { identity: "alpha" });
  button("#16 Prepare notes").click();
  const late = call(2, "card.show", { identity: "alpha", card: 16 });
  polling.fail(401);
  await vi.advanceTimersByTimeAsync(0);
  expect(late.init.signal?.aborted).toBe(true);
  expect(find("[role=alert]").textContent).toContain("token was rejected");
  late.respond(detail(task, "Superseded private notes"));
  await vi.advanceTimersByTimeAsync(0);
  expect(host.querySelector(".columns, .preview, time")).toBeNull();
  expect(host.textContent).not.toContain("Superseded private notes");
});

test("keeps an open draft available when a background read rejects the connection", async () => {
  vi.useFakeTimers();
  connect("alpha");
  call(0, "board", { identity: "alpha" }).respond([]);
  await vi.advanceTimersByTimeAsync(0);
  button("New card").click();
  editFields("Synthetic draft", "Unsaved text");
  await vi.advanceTimersByTimeAsync(30_000);
  call(1, "board", { identity: "alpha" }).fail(401);
  await vi.advanceTimersByTimeAsync(0);
  expect(find("dialog [role=alert]").textContent).toContain("token was rejected");
  expect(find<HTMLTextAreaElement>(".editor textarea").value).toBe("Unsaved text");
  expect(button("Create in Backlog").disabled).toBe(true);
  expect(localStorage.length).toBe(0);

  button("Close").click();
  button("Discard changes").click();
  expect(host.querySelector("dialog")).toBeNull();
  expect(document.activeElement).toBe(find("input[type=password]"));
});

const USAGE_NOW = Date.UTC(2026, 0, 10, 12, 0, 0);
const DAY_MS = 86_400_000;
const USAGE: UsageReport = {
  summary: {
    identity: "alpha", from_ms: USAGE_NOW - DAY_MS, to_ms: USAGE_NOW,
    reference_model: "sample-ref", unpriced: [{ model: "sample-fast", messages: 1 }],
    total: {
      messages: 5, input: 140, output: 44, cache_read: 115, cache_write_5m: 11, cache_write_1h: 9,
      eqv: 273.75, cost: "273750", unpriced_messages: 1,
    },
  },
  rows: [],
  provider_rows: [
    { provider: "claude", model: "sample-ref", sums: {
      messages: 2, input: 100, output: 24, cache_read: 75, cache_write_5m: 11, cache_write_1h: 9,
      eqv: 206.25, cost: "206250", unpriced_messages: 0,
    } },
    { provider: "codex", model: "sample-fast", sums: {
      messages: 3, input: 40, output: 20, cache_read: 40, cache_write_5m: 0, cache_write_1h: 0,
      eqv: 67.5, cost: "67500", unpriced_messages: 1,
    } },
  ],
  transcript_providers: ["claude", "codex", "agy"],
  repositories: ["sample", "standby"],
  buckets: [],
};
USAGE.rows = USAGE.provider_rows!.map(({ model, sums }) => ({ model, sums }))
  .sort((a, b) => a.model.localeCompare(b.model));

const USAGE_PACE: Pace = {
  identity: "alpha", now_ms: USAGE_NOW, reference_model: "sample-ref", bucket_ms: 60_000,
  day_start_ms: USAGE_NOW - DAY_MS / 2, reset_ms: USAGE_NOW + DAY_MS / 2,
  today_eqv: 220.25, run_start_ms: USAGE_NOW - DAY_MS, run_eqv: 273.75,
  buckets: [50, 1, 2, 3, 4, 5],
  reference: {
    type: "configured", daily_eqv: "1000", reserve_eqv: "100", cap_eqv: "900", eqv_per_minute: 0.94,
  },
};

const USAGE_STATUS: Overview = {
  identity: "alpha", daemon_version: "synthetic", started_ms: USAGE_NOW - DAY_MS, now_ms: USAGE_NOW,
  killed: false, paused: false, repos: [], events: { epoch: "synthetic", head: 0, subscribers: 0 },
  accounts: [
    { provider: "claude", windows: [
      { kind: "five_hour", source: "reported", start_ms: USAGE_NOW - 300_000, reset_ms: USAGE_NOW + 60_000 },
    ] },
    { provider: "codex", reserve: {
      share_pct: 10, used_eqv: "0", limit_eqv: "0", held: false,
      reported: { window_minutes: 300, used_pct: 42.5, limit_pct: 90, observed_ms: USAGE_NOW - 1000 },
    } },
    { provider: "agy", reserve: { share_pct: 10, used_eqv: "0", limit_eqv: "0", held: false } },
    { provider: "expired-provider", reserve: {
      share_pct: 5, used_eqv: "0", limit_eqv: "0", held: false,
      reported: { window_minutes: 300, used_pct: 98, limit_pct: 95, observed_ms: USAGE_NOW - 2000, reset_ms: USAGE_NOW },
    } },
  ],
};

async function navigate(route: "board" | "usage" | "run-analysis" | "repositories") {
  const link = find<HTMLAnchorElement>(`nav a[data-view="${route}"], nav a[href="#${route}"]`);
  link.focus();
  link.click();
  await vi.waitFor(() => expect(link.getAttribute("aria-current")).toBe("page"));
}

function lastUsageCall<Name extends UsageMethod>(method: Name, params: BoardRpc[Name]["params"]) {
  const index = calls.map((request) => request.body.method).lastIndexOf(method);
  return call(index, method, params);
}

async function openUsage() {
  vi.spyOn(Date, "now").mockReturnValue(USAGE_NOW);
  resizeBoard(false);
  connect("alpha");
  const board = call(0, "board", { identity: "alpha" });
  await navigate("usage");
  expect(board.init.signal?.aborted).toBe(true);
  expect(find(".board-layout").closest("[hidden]")).not.toBeNull();
  return {
    usage: lastUsageCall("tokens.usage", { identity: "alpha", from_ms: USAGE_NOW - DAY_MS, to_ms: USAGE_NOW }),
    pace: lastUsageCall("tokens.pace", { identity: "alpha" }),
    status: lastUsageCall("status.overview", { identity: "alpha" }),
  };
}

async function showUsageFixture() {
  const requests = await openUsage();
  requests.usage.respond(USAGE);
  requests.pace.respond(USAGE_PACE);
  requests.status.respond(USAGE_STATUS);
  await settle();
}

test("shows the typed usage totals in the chart and accessible tables", async () => {
  await showUsageFixture();
  const chart = find(".usage-chart");
  expect(chart.textContent).toContain("Total 273.75 eqv");
  const bars = Array.from(chart.querySelectorAll("meter"));
  expect(bars.map((bar) => [bar.getAttribute("aria-label"), bar.value, bar.max, bar.getAttribute("aria-valuetext")])).toEqual([
    ["claude / sample-ref, weighted usage", 206.25, 206.25, "206.25 eqv"],
    ["codex / sample-fast, weighted usage", 67.5, 206.25, "67.5 eqv"],
  ]);
  const region = find('[aria-label="Transcript usage table"]');
  region.focus();
  expect(document.activeElement).toBe(region);
  const table = find<HTMLTableElement>("#usage-breakdown ~ .usage-scroll table");
  const cells = (row: HTMLTableRowElement) => Array.from(row.cells, (cell) => cell.textContent);
  expect(cells(table.tBodies[0].rows[0])).toEqual(["claude", "sample-ref", "2", "100", "24", "75", "11", "9", "206.25", "0"]);
  expect(cells(table.tBodies[0].rows[1])).toEqual(["codex", "sample-fast", "3", "40", "20", "40", "0", "0", "67.5", "1"]);
  expect(cells(table.tFoot!.rows[0])).toEqual(["Total recorded", "5", "140", "44", "115", "11", "9", "273.75", "1"]);
  expect(find(".usage-panel").textContent).toContain("input-equivalent tokens of sample-ref");
  expect(find(".usage-stats").textContent).toContain("220.25 eqv");
  expect(find(".usage-stats").textContent).toContain("3 eqv/min");
  expect(find(".usage-panel[aria-labelledby=usage-pace]").textContent).toContain("Configured daily budget 1,000 eqv");
  const details = find<HTMLDetailsElement>(".usage-panel[aria-labelledby=usage-pace] details");
  details.querySelector("summary")!.click();
  expect(details.open).toBe(true);
  const recent = details.querySelector("tbody")!;
  expect(Array.from(recent.rows, (row) => row.cells[2].textContent)).toEqual(["50", "1", "2", "3", "4", "5"]);
  expect(recent.rows[5].querySelector<HTMLTimeElement>("td time")?.dateTime).toBe(new Date(USAGE_NOW + 1).toISOString());
});

test("shows missing provider usage and limits without numeric zeros", async () => {
  await showUsageFixture();
  const rows = Array.from(find(".usage table tbody").querySelectorAll("tr"));
  const missing = rows.find((row) => row.cells[0].textContent === "agy");
  expect(Array.from(missing!.cells, (cell) => cell.textContent)).toEqual([
    "agy", "No local transcript usage recorded in this range.",
  ]);
  expect(find(".usage-chart").textContent).not.toContain("agy");
  const limits = Array.from(find(".provider-limits").querySelectorAll("section"));
  const provider = (name: string) => limits.find((limit) => limit.querySelector("h3")?.textContent === name)!;
  expect(Array.from(provider("agy").querySelectorAll("p"), (line) => line.textContent)).toEqual([
    "No provider limit sample reported.", "Configured reserve 10%.",
  ]);
  expect(provider("codex").textContent).toContain("Reported use 42.5% of the 300-minute window.");
  expect(provider("claude").textContent).toContain("Reported at limit");
  expect(provider("expired-provider").textContent).toContain("Stale 300-minute limit sample");
  expect(provider("expired-provider").textContent).not.toContain("98%");
});

test("cancels stale usage reads when range or route changes and retains the connection", async () => {
  const first = await openUsage();
  const range = find<HTMLSelectElement>(".usage select");
  range.focus();
  range.value = "7d";
  range.dispatchEvent(new Event("change", { bubbles: true }));
  const week = { identity: "alpha", from_ms: USAGE_NOW - 7 * DAY_MS, to_ms: USAGE_NOW };
  const pending = lastUsageCall("tokens.usage", week);
  expect(first.usage.init.signal?.aborted).toBe(true);
  expect(first.pace.init.signal?.aborted).toBe(false);
  expect(first.status.init.signal?.aborted).toBe(false);
  first.usage.respond(USAGE);
  await settle();
  expect(host.querySelector(".usage-chart")).toBeNull();

  await navigate("board");
  expect(pending.init.signal?.aborted).toBe(true);
  expect(first.pace.init.signal?.aborted).toBe(true);
  expect(first.status.init.signal?.aborted).toBe(true);
  expect(host.querySelector(".usage")).toBeNull();
  call(calls.length - 1, "board", { identity: "alpha" }).respond([]);
  pending.fail(401);
  await settle();
  expect(host.querySelector(".connection")).toBeNull();

  await navigate("usage");
  expect(find<HTMLSelectElement>(".usage select").value).toBe("7d");
  const next = lastUsageCall("tokens.usage", week);
  expect(next.init.credentials).toBe("omit");
  expect(new Headers(next.init.headers).get("Authorization")).toBe(`Bearer ${token}`);
  expect(sessions).toHaveLength(0);
  next.respond(USAGE);
  await settle();
  expect(find(".usage [role=alert]").textContent).toContain("different time range");
  expect(host.querySelector(".usage-chart")).toBeNull();
  button("Retry").click();
  lastUsageCall("tokens.usage", week).respond({ ...USAGE, summary: { ...USAGE.summary, from_ms: week.from_ms } });
  await settle();
  expect(find(".usage-chart").textContent).toContain("273.75 eqv");
});

test("refuses usage results for a different identity", async () => {
  const requests = await openUsage();
  requests.usage.respond({ ...USAGE, summary: { ...USAGE.summary, identity: "other" } });
  requests.pace.respond({ ...USAGE_PACE, identity: "other" });
  requests.status.respond({ ...USAGE_STATUS, identity: "other" });
  await settle();
  const alerts = host.querySelectorAll(".usage [role=alert]");
  expect(alerts).toHaveLength(3);
  expect(Array.from(alerts).every((alert) => alert.textContent?.includes("different identity"))).toBe(true);
  expect(host.querySelector(".usage-chart, .usage-stats, .provider-limits")).toBeNull();
});

function trend(title: string) {
  return Array.from(host.querySelectorAll<HTMLElement>("figure.trend-chart"))
    .find((figure) => figure.querySelector("figcaption")?.textContent?.startsWith(title))!;
}

test("exposes raw cache and weighted usage bins and their message coverage", async () => {
  const { usage } = await openUsage();
  const midnight = USAGE_NOW - DAY_MS / 2;
  const claude = USAGE.provider_rows![0].sums;
  const unpriced = { ...USAGE.provider_rows![1].sums, eqv: 0, unpriced_messages: 3 };
  usage.respond({ ...USAGE, buckets: [
    { from_ms: midnight - 3_600_000, to_ms: midnight, sums: claude },
    { from_ms: midnight, to_ms: midnight + 3_600_000, sums: unpriced },
  ] });
  await settle();

  const raw = trend("Raw tokens over time");
  const [before, after] = raw.querySelectorAll("button");
  before.dispatchEvent(new MouseEvent("mouseenter"));
  const tooltip = () => raw.querySelector('[role="tooltip"]');
  expect(tooltip()?.textContent).toContain("Cache read · 75 raw tokens · 2 messages");
  expect(tooltip()?.textContent).toContain("Cache write (5m) · 11 raw tokens · 2 messages");
  expect(tooltip()?.querySelector("time")?.dateTime).toBe(new Date(midnight - 3_600_000).toISOString());
  raw.dispatchEvent(new MouseEvent("mouseleave"));
  expect(tooltip()).toBeNull();

  after.click();
  expect(after.getAttribute("aria-pressed")).toBe("true");
  expect(tooltip()?.textContent).toContain("Cache write (5m) · 0 raw tokens · 3 messages");
  after.click();
  expect(tooltip()).toBeNull();

  const weighted = trend("Weighted usage over time");
  const exact = weighted.querySelector("details")!;
  exact.querySelector("summary")!.click();
  expect(exact.open).toBe(true);
  expect(exact.querySelector("tbody tr:first-child td")?.textContent).toBe("206.25 eqv · 2 of 2 messages");
  expect(exact.querySelector("tbody tr:last-child td")?.textContent).toBe("Unavailable · 0 of 3 messages");
  const model = find<HTMLButtonElement>('.usage-chart button[aria-label="claude / sample-ref, weighted usage"]');
  model.focus();
  expect(find('.usage-chart [role="tooltip"]').textContent).toContain("206.25 eqv · 2 of 2 messages");
});

test("shares the date and repository scope and ignores superseded usage filters", async () => {
  (await openUsage()).usage.respond(USAGE);
  await settle();
  const [range, repo, provider] = host.querySelectorAll<HTMLSelectElement>(".usage select");
  const change = (select: HTMLSelectElement, value: string) => {
    select.value = value;
    select.dispatchEvent(new Event("change", { bubbles: true }));
  };
  change(range, "7d");
  change(repo, "standby");
  const scope = { identity: "alpha", repo: "standby", from_ms: USAGE_NOW - 7 * DAY_MS, to_ms: USAGE_NOW };
  const previous = lastUsageCall("tokens.usage", scope);
  change(provider, "codex");
  const current = lastUsageCall("tokens.usage", { ...scope, provider: "codex" });
  expect(previous.init.signal?.aborted).toBe(true);
  const result = { ...USAGE, repo: "standby", summary: { ...USAGE.summary, from_ms: scope.from_ms } };
  previous.respond(result);
  await settle();
  expect(host.querySelector(".usage-chart")).toBeNull();
  current.respond({ ...result, provider: "codex" });
  await settle();
  expect(find(".usage [role=alert]").textContent).toContain("different provider");
  await navigate("run-analysis");
  lastReflectCall(scope.from_ms, scope.repo).respond({
    ...RUN_REPORT, from_ms: scope.from_ms, repo: { name: "standby", path: "/fixture/standby" }, groups: [],
  });
  await settle();
  await navigate("usage");
  expect(Array.from(host.querySelectorAll<HTMLSelectElement>(".usage select"), (select) => select.value))
    .toEqual(["7d", "standby", "codex"]);
  lastUsageCall("tokens.usage", { ...scope, provider: "codex" }).respond({
    ...result, provider: "codex", rows: [], provider_rows: [],
  });
  await settle();
  expect(trend("Raw tokens over time").textContent).toContain("No local transcript messages in this range.");
});

test("restores a usage bookmark and ignores replies from the previous browser entry", async () => {
  vi.spyOn(Date, "now").mockReturnValue(USAGE_NOW);
  resizeBoard(false);
  const bookmark = "#usage?repo=standby&range=7d&provider=codex";
  window.history.replaceState(null, "", `${bookmark}&column=Ready&search=fixture`);
  window.dispatchEvent(new HashChangeEvent("hashchange"));
  expect(location.hash).toBe(bookmark);
  connect("alpha");
  const week = { identity: "alpha", from_ms: USAGE_NOW - 7 * DAY_MS, to_ms: USAGE_NOW };
  const day = { ...week, from_ms: USAGE_NOW - DAY_MS };
  const scoped = { ...week, repo: "standby", provider: "codex" };
  const usage = { ...USAGE, summary: { ...USAGE.summary, from_ms: week.from_ms } };
  lastUsageCall("tokens.usage", week).respond(usage);
  await settle();
  const previous = lastUsageCall("tokens.usage", scoped);
  const fields = () => [...host.querySelectorAll<HTMLSelectElement>(".usage select")].map((select) => select.value);
  expect(fields()).toEqual(["7d", "standby", "codex"]);
  button("Reset report filters").click();
  expect(location.hash).toBe("#usage");
  lastUsageCall("tokens.usage", day).respond(USAGE);
  expect(previous.init.signal?.aborted).toBe(true);
  previous.fail(401);
  await settle();
  expect(find(".usage-chart").isConnected).toBe(true);

  window.history.back();
  await vi.waitFor(() => expect(location.hash).toBe(bookmark));
  expect(fields()).toEqual(["7d", "standby", "codex"]);
  const pending = lastUsageCall("tokens.usage", scoped);
  window.history.forward();
  await vi.waitFor(() => expect(location.hash).toBe("#usage"));
  expect(pending.init.signal?.aborted).toBe(true);
  pending.respond({ ...usage, repo: scoped.repo, provider: scoped.provider, provider_rows: [] });
  expect(fields()).toEqual(["24h", "", ""]);
  lastUsageCall("tokens.usage", day).respond(USAGE);
  await settle();
  expect(find(".usage-chart").isConnected).toBe(true);
});

const RUN_REPORT: Reflect = {
  identity: "alpha", from_ms: USAGE_NOW - DAY_MS, to_ms: USAGE_NOW, repo: null,
  repositories: ["sample", "standby"],
  groups: [
    {
      repo: { name: "sample", path: "/fixture/sample" }, provider: "claude", items: 2, attempts: 3,
      timed_attempts: 2, wall_ms: 2350, parked_ms: 500, other_ms: 550,
      steps: [
        { step: "session", attempts: 2, total_ms: 1400, median_ms: 400, p90_ms: 1000 },
        { step: "verdict", attempts: 2, total_ms: 400, median_ms: 100, p90_ms: 300 },
      ],
      session: { tools_ms: 200, model_ms: 1200, subagent_ms: 40, untimed_calls: 1 }, session_reason: null,
      tokens: { eqv_per_attempt_median: 100 },
      slowest: [
        { item: "sample#1", attempt: 2, wall_ms: 1500, session_ms: 1000, verdict_ms: 300, eqv: 100 },
        { item: "sample#2", attempt: 1, wall_ms: 850, session_ms: 400, verdict_ms: 100, eqv: 200 },
      ],
    },
    {
      repo: { name: "sample", path: "/fixture/sample" }, provider: "codex", items: 1, attempts: 1,
      timed_attempts: 0, wall_ms: 0, parked_ms: 0, other_ms: 0, steps: [], slowest: [],
      session: null, session_reason: "this provider's parser stores no tool figures", tokens: null,
    },
  ],
};

const ABSENT_PHASE = { median: null, samples: 0 };
const EMPTY_DELIVERY = {
  completed: 0, retried: 0, queue_ms: ABSENT_PHASE, agent_ms: ABSENT_PHASE, checks_ms: ABSENT_PHASE, tokens: ABSENT_PHASE,
};
const RUN_PROFILES: NonNullable<Reflect["delivery_groups"]> = [
  {
    repo: { name: "sample", path: "/fixture/sample" },
    profile: { type: "run", provider: "claude", model: "fixture-model", effort: "low", preset: "economy" },
    first_verdicts: { passed: 1, total: 2 }, completed: 1,
    eqv_per_completed_card: { median: 100, total: 100, samples: 1 },
  },
  {
    repo: { name: "sample", path: "/fixture/sample" }, profile: { type: "mixed" },
    first_verdicts: { passed: 0, total: 0 }, completed: 1,
    eqv_per_completed_card: { median: null, total: null, samples: 0 },
  },
  {
    repo: { name: "standby", path: "/fixture/standby" }, profile: { type: "run" },
    first_verdicts: { passed: 0, total: 0 }, completed: 1,
    eqv_per_completed_card: { median: null, total: null, samples: 0 },
  },
];

function lastReflectCall(from_ms: number, repo?: string) {
  const index = calls.map((request) => request.body.method).lastIndexOf("reflect.get");
  return call(index, "reflect.get", { identity: "alpha", from_ms, to_ms: USAGE_NOW, ...(repo ? { repo } : {}) });
}

async function openRunAnalysis() {
  vi.spyOn(Date, "now").mockReturnValue(USAGE_NOW);
  resizeBoard(false);
  connect("alpha");
  const board = call(0, "board", { identity: "alpha" });
  await navigate("run-analysis");
  expect(board.init.signal?.aborted).toBe(true);
  expect(find(".board-layout").closest("[hidden]")).not.toBeNull();
  return lastReflectCall(USAGE_NOW - DAY_MS);
}

test("restores a run analysis bookmark and recovers when its repository is removed", async () => {
  vi.spyOn(Date, "now").mockReturnValue(USAGE_NOW);
  const repo = "team / review + notes";
  const hash = "#run-analysis?repo=team+%2F+review+%2B+notes";
  window.history.replaceState(null, "", `${hash}&range=removed&path=%2Ffixture%2Fprivate`);
  window.dispatchEvent(new HashChangeEvent("hashchange"));
  expect(location.hash).toBe(hash);
  connect("alpha");
  const day = USAGE_NOW - DAY_MS;
  lastReflectCall(day).respond({ ...RUN_REPORT, repositories: [repo, "sample"] });
  await settle();
  lastReflectCall(day, repo).respond({ ...RUN_REPORT, repo: { name: repo, path: "/fixture/private" }, repositories: [repo, "sample"] });
  await settle();
  const [range, picker] = host.querySelectorAll<HTMLSelectElement>(".run-analysis select");
  expect(range.value).toBe("24h");
  expect(picker.value).toBe(repo);
  expect(location.hash).toBe(hash);
  button("Refresh run analysis").click();
  lastReflectCall(day, repo).refuse(-32602);
  await settle();
  expect(location.hash).toBe("#run-analysis");
  expect(picker.value).toBe("");
  lastReflectCall(day).respond({ ...RUN_REPORT, repositories: ["sample"] });
  await settle();
  expect(host.querySelector(".run-analysis [role=alert]")).toBeNull();
});

test("shows measured zero, missing phases and retry coverage for the same completion bin", async () => {
  const reflection = await openRunAnalysis();
  const midnight = USAGE_NOW - DAY_MS / 2;
  const delivery = {
    ...EMPTY_DELIVERY,
    completed: 53, retried: 1, queue_ms: { median: 0, samples: 1 }, checks_ms: { median: 12, samples: 2 },
    eqv_per_acceptance_item: { median: 800, samples: 1 },
  };
  reflection.respond({ ...RUN_REPORT, delivery, delivery_buckets: [
    { from_ms: midnight - 3_600_000, to_ms: midnight, delivery },
    { from_ms: midnight, to_ms: midnight + 3_600_000, delivery: EMPTY_DELIVERY },
  ] });
  await settle();
  const cost = Array.from(find(".run-analysis .usage-stats").children)
    .find((metric) => metric.querySelector("dt")?.textContent === "Eqv tokens per acceptance item");
  expect(cost?.querySelector("dd")?.textContent).toBe("800");
  expect(cost?.querySelector("small")?.textContent).toBe("1 / 53 cards");
  const phase = trend("Median phase duration");
  const bin = phase.querySelector("button")!;
  bin.focus();
  const tooltip = phase.querySelector('[role="tooltip"]')!;
  expect(bin.getAttribute("aria-describedby")).toBe(tooltip.id);
  expect(tooltip.textContent).toContain("Queue · 0 ms · 1 of 53 completed cards");
  expect(tooltip.textContent).toContain("Agent · Unavailable · 0 of 53 completed cards");
  expect(tooltip.textContent).toContain("Checks · 12 ms · 2 of 53 completed cards");
  expect(bin.querySelectorAll(".trend-zero")).toHaveLength(1);
  bin.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  expect(phase.querySelector('[role="tooltip"]')).toBeNull();
  expect(trend("Completed cards over time").querySelector("tbody td")?.textContent).toBe("53 cards · 53 samples");
  const retry = trend("Retry rate over time");
  expect(retry.querySelector("tbody tr:first-child td")?.textContent).toContain("1 of 53 completed cards");
  expect(retry.querySelector("tbody tr:last-child td")?.textContent).toBe("Unavailable · 0 of 0 completed cards");
});

test("displays profile verdict and cost coverage in the keyboard-focusable table", async () => {
  const reflection = await openRunAnalysis();
  reflection.respond({ ...RUN_REPORT, delivery_groups: [...RUN_PROFILES, {
    repo: { name: "standby", path: "/fixture/standby" },
    profile: { type: "run", provider: "codex", model: "fixture-model" },
    first_verdicts: { passed: 0, total: 1 }, completed: 1,
    eqv_per_completed_card: { median: 0, total: 0, samples: 1 },
  }] });
  await settle();

  const region = find('[aria-label="Execution profiles table"]');
  expect(region.tabIndex).toBe(0);
  region.focus();
  expect(document.activeElement).toBe(region);
  const table = region.querySelector("table")!;
  const description = document.getElementById(table.getAttribute("aria-describedby")!);
  expect(description?.textContent).toContain("earliest recorded verdict. Verified Done and cost use the completion time");
  const rows = Array.from(table.tBodies[0].rows);
  expect(rows.map((row) => row.querySelector('th[scope="row"] span')?.textContent)).toEqual([
    "claude / fixture-model · low effort · economy preset", "Mixed profiles", "Unknown profile",
    "codex / fixture-model · Unknown effort · Unknown preset",
  ]);
  const values = (row: HTMLTableRowElement) => Array.from(row.querySelectorAll("td"), (cell) => cell.textContent?.trim());
  expect(values(rows[0])).toEqual(["1 / 2", "1", "1 / 1", "100"]);
  expect(values(rows[1])).toEqual(["0 / 0", "1", "0 / 1", "Unavailable"]);
  expect(values(rows[2])).toEqual(["0 / 0", "1", "0 / 1", "Unavailable"]);
  expect(values(rows[3])).toEqual(["0 / 1", "1", "1 / 1", "0"]);
  const verdictMeter = (row: HTMLTableRowElement) => row.cells[1].querySelector("meter");
  expect(verdictMeter(rows[0])).toMatchObject({ value: 1, max: 2 });
  expect(verdictMeter(rows[1])).toBeNull();
  expect(verdictMeter(rows[3])).toMatchObject({ value: 0, max: 1 });
});

test("shows reflected coverage, step percentiles and selectable attempt details", async () => {
  const reflection = await openRunAnalysis();
  expect(reflection.init).toMatchObject({ credentials: "omit", headers: { Authorization: `Bearer ${token}` } });
  reflection.respond(RUN_REPORT);
  await settle();

  const groupRegion = find('[aria-label="Attempt groups table"]');
  expect(groupRegion.tabIndex).toBe(0);
  const rows = Array.from(groupRegion.querySelectorAll("tbody tr"));
  const values = (row: Element) => Array.from(row.children, (cell) => cell.textContent?.trim());
  expect(values(rows[0])).toEqual(["sample / claude", "2", "3", "2 / 3", "1", "2,350 ms"]);
  expect(values(rows[1])).toEqual(["sample / codex", "1", "1", "0 / 1", "1", "Unavailable"]);
  expect(rows[0].querySelector("meter")?.value).toBe(2350);
  expect(find(".run-analysis").textContent).toContain("Items attempted are distinct within each group.");
  const split = find('[aria-label="Attempt time split table"]');
  expect(split.tabIndex).toBe(0);
  expect(Array.from(split.querySelectorAll("tbody tr"), values)).toEqual([
    ["session", "1,400 ms", "2", "400 ms", "1,000 ms"],
    ["verdict", "400 ms", "2", "100 ms", "300 ms"],
    ["Outside steps", "550 ms", "—"],
  ]);
  expect(find("#run-group-detail").textContent).toContain("Parked time outside wall time500 ms");
  expect(find("#run-group-detail").textContent).toContain("Median eqv per attempt with stored messages100 eqv");

  const slowest = find('[aria-label="Slowest attempts table"]');
  expect(slowest.tabIndex).toBe(0);
  expect(Array.from(slowest.querySelectorAll("tbody tr"), values)).toEqual([
    ["sample#1", "2", "1,500 ms"], ["sample#2", "1", "850 ms"],
  ]);
  const attempt = find<HTMLButtonElement>('button[aria-label="sample#1, attempt 2"]');
  attempt.focus();
  expect(document.activeElement).toBe(attempt);
  attempt.click();
  expect(attempt.getAttribute("aria-expanded")).toBe("true");
  expect(find("#run-attempt-heading").textContent).toBe("sample#1 · Attempt 2");
  expect(find("#run-attempt-detail").textContent).toContain("Verdict time300 ms");
  expect(find("#run-attempt-detail").textContent).toContain("Attempt eqv100 eqv");

  button("sample / codex").click();
  expect(button("sample / codex").getAttribute("aria-pressed")).toBe("true");
  expect(find("#run-group-heading").textContent).toBe("sample / codex");
  expect(find("#run-group-detail").textContent).toContain("No stored attempt timings in this group.");
  expect(find("#run-group-detail").textContent).toContain("Unavailable · this provider's parser stores no tool figures");
  expect(host.querySelector("#run-attempt-heading")).toBeNull();
});

test("clears run analysis and its selection on range or repository changes", async () => {
  const withDelivery = (from_ms: number) => ({
    ...RUN_REPORT, from_ms, delivery: EMPTY_DELIVERY, delivery_groups: RUN_PROFILES,
    delivery_buckets: [{ from_ms, to_ms: USAGE_NOW, delivery: EMPTY_DELIVERY }],
  });
  (await openRunAnalysis()).respond(withDelivery(USAGE_NOW - DAY_MS));
  await settle();
  expect(trend("Completed cards over time").textContent).toContain("No successful completions in this range.");
  expect(find(".profile-table").textContent).toContain("economy preset");
  find<HTMLButtonElement>('button[aria-label="sample#1, attempt 2"]').click();
  button("Refresh run analysis").click();
  const first = lastReflectCall(USAGE_NOW - DAY_MS);
  const [range, repo] = host.querySelectorAll<HTMLSelectElement>(".run-analysis select");
  range.value = "7d";
  range.dispatchEvent(new Event("change", { bubbles: true }));
  expect(first.init.signal?.aborted).toBe(true);
  expect(host.querySelector("#run-group-detail")).toBeNull();
  expect(host.querySelector(".profile-table")).toBeNull();
  const week = lastReflectCall(USAGE_NOW - 7 * DAY_MS);

  repo.value = "standby";
  repo.dispatchEvent(new Event("change", { bubbles: true }));
  expect(week.init.signal?.aborted).toBe(true);
  const current = lastReflectCall(USAGE_NOW - 7 * DAY_MS, "standby");
  first.respond(withDelivery(USAGE_NOW - DAY_MS));
  week.respond(withDelivery(USAGE_NOW - 7 * DAY_MS));
  await settle();
  expect(find('.run-analysis [role="status"]').textContent).toContain("Loading run analysis");
  expect(host.querySelector("#run-group-detail")).toBeNull();
  expect(host.querySelector(".trend-chart")).toBeNull();
  expect(host.querySelector(".profile-table")).toBeNull();

  current.respond({ ...RUN_REPORT, from_ms: USAGE_NOW - 7 * DAY_MS });
  await settle();
  expect(find('.run-analysis [role="alert"]').textContent).toContain("different repository");
  expect(host.querySelector("#run-group-detail")).toBeNull();
  button("Refresh run analysis").click();
  lastReflectCall(USAGE_NOW - 7 * DAY_MS, "standby").respond({
    ...RUN_REPORT, repo: { name: "standby", path: "/fixture/standby" }, from_ms: USAGE_NOW - 7 * DAY_MS, groups: [],
    delivery_groups: [RUN_PROFILES[2]],
  });
  await settle();
  expect(find(".run-analysis").textContent).toContain("No attempts with a recorded run started in this range.");
  expect(find(".profile-table").textContent).toContain("Unknown profile");
  expect(find(".profile-table").textContent).not.toContain("economy preset");
  expect(repo.value).toBe("standby");
});

const MEDIUM = { preset: "medium", provider: "codex", model: "fixture-primary", effort: "medium" };
const QUICK = { preset: "quick", provider: "claude", model: "fixture-quick", effort: "low" };
const DEEP = { preset: "deep", provider: "codex", model: "fixture-deep", effort: "high" };
const RESERVE = { preset: "reserve", provider: "claude", model: "fixture-reserve" };

function repoSettings(repo: string): RepoSettingsView {
  const standby = repo === "standby";
  const presetSource = "`identity.alpha.preset.medium`";
  const source = "the default";
  return {
    identity: "alpha", repo, revision: `revision-${repo}`, reload: { type: "effective" }, restart_pending: false,
    configured: standby ? { fallback: [] } : {}, presets: [MEDIUM, QUICK, DEEP, RESERVE],
    identity_default: { value: "medium", source: `${presetSource} (no preset label)` },
    effective: {
      preset: { source: presetSource, value: "medium" }, provider: { source: presetSource, value: MEDIUM.provider },
      model: { source: presetSource, value: standby ? "fixture-standby" : MEDIUM.model },
      effort: { source: presetSource, value: "medium" },
      fallback: standby ? { source: "`repo.standby.fallback`", value: [] }
        : { source: `${presetSource}.fallback`, value: [QUICK, DEEP, RESERVE] },
      priority: { source, value: 0 }, auto_pause: { source, value: true }, budget_eqv: { source, value: null },
      budget_wall_s: { source, value: "60" }, verdict_timeout_s: { source, value: "1800" },
    },
    landing: { type: standby ? "pr" : "local" }, worktree_enabled: standby, notification_channels_configured: true,
    post_batch: { configured: false, active: false },
  };
}

function lastRepoCall<Name extends "repo.settings.get" | "repo.settings.preview" | "repo.settings.apply">(
  method: Name, params: BoardRpc[Name]["params"],
) {
  return call(calls.map((request) => request.body.method).lastIndexOf(method), method, params);
}

async function openRepositories() {
  window.history.replaceState(null, "", "#board");
  window.dispatchEvent(new HashChangeEvent("hashchange"));
  connect("alpha");
  await navigate("repositories");
  answerRepositoryOverview();
  await settle();
  return lastRepoCall("repo.settings.get", { identity: "alpha", repo: "sample" });
}

function changeSelect(field: HTMLSelectElement, value: string) {
  field.value = value;
  field.dispatchEvent(new Event("change", { bubbles: true }));
  return field;
}

function repoField(label: string) {
  const field = [...host.querySelectorAll<HTMLSelectElement>(".repo-form select")]
    .find((select) => select.labels?.[0].firstChild?.textContent?.trim() === label);
  expect(field, label).toBeDefined();
  return field!;
}

const LEGACY_MEDIUM = { value: "medium", source: "`identity.alpha.preset.medium` (no preset label)" };

function sharedPreset(value: string) {
  return { value, source: "`identity.alpha.preset." + value + "` (`identity.alpha.default_preset`)" };
}

function modelDefaults(overrides: Partial<IdentityModelDefaultView> = {}): IdentityModelDefaultView {
  return {
    identity: "alpha", revision: "default-1", config_valid: true, effective: LEGACY_MEDIUM,
    reload: { type: "effective" }, restart_pending: false,
    presets: [MEDIUM, QUICK, DEEP, RESERVE], fallbacks: { medium: [QUICK, DEEP], deep: [RESERVE, QUICK] },
    ...overrides,
  };
}

function lastModelCall<Name extends "identity.model_default.get" | "identity.model_default.preview" | "identity.model_default.apply">(
  method: Name, params: BoardRpc[Name]["params"],
) {
  return call(calls.map((request) => request.body.method).lastIndexOf(method), method, params);
}

function modelSelection(preset: string, revision = "default-1"): IdentityModelDefaultEditParams {
  return { identity: "alpha", revision, default_preset: { type: "set", value: preset } };
}

function modelReview(candidate = DEEP, revision = "default-1"): IdentityModelDefaultPreview {
  return {
    identity: "alpha", revision, configured: candidate.preset, effective: sharedPreset(candidate.preset),
    candidate, fallbacks: [RESERVE, QUICK], affected_repositories: ["sample"], restart_pending: false,
  };
}

async function openModelDefaults(view = modelDefaults()) {
  window.history.replaceState(null, "", "#repositories/model-defaults");
  window.dispatchEvent(new HashChangeEvent("hashchange"));
  connect(view.identity);
  lastModelCall("identity.model_default.get", { identity: view.identity }).respond(view);
  await settle();
}

function sharedPresetField() {
  const field = find<HTMLSelectElement>('[aria-labelledby="edit-model-default"] select');
  expect(field.labels?.[0].firstChild?.textContent?.trim()).toBe("Shared preset");
  return field;
}

async function previewDefault(request: IdentityModelDefaultEditParams) {
  const preview = button("Preview model default");
  preview.focus();
  preview.form!.requestSubmit(preview);
  await settle();
  if (sessions.length === 1 && !calls.some(({ body }) => body.method === "identity.model_default.preview")) {
    expect(sessions[0].init.credentials).toBe("same-origin");
    sessions[0].respond();
    await settle();
  }
  return lastModelCall("identity.model_default.preview", request);
}

test("shows explicit repository model and preset alongside inherited claim values", async () => {
  const pending = await openRepositories();
  const inherited = repoSettings("sample");
  const source = sharedPreset("quick").source;
  pending.respond({
    ...inherited, identity_default: sharedPreset("quick"),
    effective: { ...inherited.effective, preset: sharedPreset("quick"),
      provider: { value: QUICK.provider, source }, model: { value: QUICK.model, source }, effort: { value: QUICK.effort, source } },
  });
  await settle();
  const policy = () => find('[aria-labelledby="current-repo-policy"]');
  const fact = (term: string) => [...policy().querySelectorAll("dt")]
    .find((element) => element.textContent === term)?.nextElementSibling?.textContent;
  expect(fact("Model policy")).toContain("Configured · Inherited");
  expect(fact("Model policy")).toContain("Shared preset (quick)");
  expect(fact("Provider")).toContain("claude");
  expect(fact("Model")).toContain("fixture-quick");
  expect(fact("Model")).toContain("identity.alpha.default_preset");
  expect(fact("Effort")).toContain("low");
  expect(repoField("Primary preset").selectedOptions[0].textContent).toBe("Inherit · Shared preset (quick)");

  const picker = find<HTMLSelectElement>(".repo-picker-narrow select");
  picker.focus();
  changeSelect(picker, "standby");
  const raw = repoSettings("standby");
  const fixtureWithPrivateData = {
    ...raw, configured: { model: "fixture-local", effort: "high" }, identity_default: sharedPreset("quick"),
    effective: {
      ...raw.effective, preset: { source: "the default" },
      model: { value: "fixture-local", source: "`repo.standby.model`" },
      provider: { value: "claude", source: "the default" }, effort: { value: "high", source: "`repo.standby.effort`" },
    },
    path: "/fixture/private-checkout", credential: "synthetic-repo-credential",
  };
  lastRepoCall("repo.settings.get", { identity: "alpha", repo: "standby" }).respond(fixtureWithPrivateData);
  await settle();
  expect(fact("Model policy")).toContain("Configured · Explicit repository model (fixture-local)");
  expect(fact("Model")).toContain("repo.standby.model");
  expect(fact("Effort")).toContain("repo.standby.effort");
  expect(repoField("Primary preset").selectedOptions[0].textContent).toBe("Inherit · Repository model");
  expect(document.activeElement).toBe(picker);
  expect(policy().textContent).toContain("overrides apply per claim");
  expect(find(".repositories").outerHTML).not.toMatch(/private-checkout|synthetic-repo-credential/);

  changeSelect(picker, "sample");
  const pinned = "`identity.alpha.preset.deep` (`repo.sample.preset`)";
  lastRepoCall("repo.settings.get", { identity: "alpha", repo: "sample" }).respond({
    ...inherited, configured: { preset: "deep" }, identity_default: sharedPreset("quick"),
    effective: {
      ...inherited.effective, preset: { value: "deep", source: pinned }, provider: { value: "codex", source: pinned },
      model: { value: "fixture-deep", source: pinned }, effort: { value: "high", source: pinned },
    },
  });
  await settle();
  expect(fact("Model policy")).toContain("Configured · Explicit repository preset (deep)");
  expect(fact("Provider")).toContain("codex");
  expect(fact("Model")).toContain("fixture-deep");
  expect(fact("Effort")).toContain("high");
  expect(fact("Primary preset")).toContain("repo.sample.preset");
  const link = find<HTMLAnchorElement>('[aria-labelledby="current-repo-policy"] a[href="#repositories/model-defaults"]');
  expect(link.textContent).toBe("Shared model defaults");
  link.focus();
  link.click();
  await settle();
  expect(document.activeElement).toBe(find("h1"));
  expect(find("h1").textContent).toBe("Model defaults");
  lastModelCall("identity.model_default.get", { identity: "alpha" }).respond(modelDefaults());
  await settle();
  expect(find('[aria-labelledby="model-defaults-active"]').textContent).toContain("Legacy automatic preset (medium)");
});

test("previews a scoped shared default before saving it", async () => {
  const projected = {
    ...modelDefaults(),
    presets: [{ ...DEEP, credential: "synthetic-provider-credential" }, MEDIUM, QUICK, RESERVE],
    config_path: "/fixture/private-settings", github_login: "unrelated-fixture-account",
  };
  await openModelDefaults(projected);
  const catalog = find('[aria-labelledby="model-preset-catalog"]');
  expect([...catalog.querySelectorAll("dt")].map((term) => term.textContent)).toEqual(["deep", "medium", "quick", "reserve"]);
  const deep = catalog.querySelector("dd")!;
  expect(deep.textContent).toContain("codex / fixture-deep / high");
  expect([...deep.querySelectorAll("ol li")].map((item) => item.textContent?.trim())).toEqual([
    "reserve claude / fixture-reserve / provider default effort", "quick claude / fixture-quick / low",
  ]);
  const html = find(".repositories").outerHTML;
  expect(html).not.toMatch(/synthetic-provider-credential|private-settings|unrelated-fixture-account/);
  expect(html).not.toContain(token);
  const field = sharedPresetField();
  field.focus();
  changeSelect(field, "deep");
  expect(document.activeElement).toBe(field);
  button("Save model default").click();
  sessions[0]?.respond();
  await settle();
  expect(calls.some(({ body }) => body.method === "identity.model_default.apply")).toBe(false);
  expect(sessions).toHaveLength(0);
  expect(button("Save model default").disabled).toBe(true);
  const request = modelSelection("deep");
  const preview = await previewDefault(request);
  expect(preview.init.credentials).toBe("same-origin");
  expect(preview.init.headers).toMatchObject({ Authorization: `Bearer ${token}` });
  expect(button("Save model default").disabled).toBe(true);
  preview.respond(modelReview());
  await settle();
  expect(document.activeElement).toBe(find("#model-default-preview"));
  const review = find('[aria-labelledby="model-default-preview"]');
  expect(review.textContent).toContain("Shared preset (deep)");
  expect(review.textContent).toContain("codex / fixture-deep / high");
  expect([...review.querySelectorAll("ul li")].map((item) => item.textContent)).toEqual(["sample"]);
  expect(find('[aria-labelledby="model-defaults-active"]').textContent).toContain("Legacy automatic preset (medium)");

  changeSelect(field, "quick");
  expect(button("Save model default").disabled).toBe(true);
  expect(host.querySelector("#model-default-preview")).toBeNull();
  changeSelect(field, "deep");
  (await previewDefault(request)).respond(modelReview());
  await settle();
  button("Save model default").focus();
  button("Save model default").click();
  await settle();
  const save = lastModelCall("identity.model_default.apply", request);
  expect(save.init.credentials).toBe("same-origin");
  save.respond({ identity: "alpha", revision: "default-2", reload: { type: "effective" }, restart_pending: false });
  await settle();
  lastModelCall("identity.model_default.get", { identity: "alpha" }).respond(modelDefaults({
    configured: "deep", effective: sharedPreset("deep"), revision: "default-2",
  }));
  await settle();
  expect(find('[aria-labelledby="model-defaults-active"]').textContent).toContain("Shared preset (deep)");
  expect(field.value).toBe("deep");
  expect(find('[aria-labelledby="edit-model-default"]').textContent).not.toContain("Unsaved changes");
});

test("keeps a shared choice during validation, save conflicts and reload lag", async () => {
  const noDefault = { value: null, source: "the default" };
  await openModelDefaults(modelDefaults({ effective: noDefault, presets: [QUICK, DEEP, RESERVE] }));
  const active = find('[aria-labelledby="model-defaults-active"]');
  expect(active.textContent).toContain("No shared default configured");
  expect(active.textContent).not.toContain("Legacy automatic");
  const field = changeSelect(sharedPresetField(), "deep");
  const request = modelSelection("deep");
  (await previewDefault(request)).refuse(-32602);
  await settle();
  expect(find('.model-defaults [role="alert"]').textContent).toContain("rejected these settings");
  expect(field.value).toBe("deep");
  expect(button("Save model default").disabled).toBe(true);

  (await previewDefault(request)).respond(modelReview());
  await settle();
  button("Save model default").click();
  await settle();
  lastModelCall("identity.model_default.apply", request).refuse(-32009);
  await settle();
  expect(find('.model-defaults [role="alert"]').textContent).toContain("configuration changed");
  expect(active.textContent).toContain("No shared default configured");
  expect(field.value).toBe("deep");
  expect(button("Preview model default").disabled).toBe(true);
  button("Refresh model defaults").click();
  lastModelCall("identity.model_default.get", { identity: "alpha" }).respond(modelDefaults({
    config_valid: false, revision: "default-2", effective: noDefault, reload: { type: "refused" },
  }));
  await settle();
  expect(active.textContent).toContain("no valid settings");
  expect(field.value).toBe("deep");
  expect(button("Preview model default").disabled).toBe(true);

  button("Refresh model defaults").click();
  lastModelCall("identity.model_default.get", { identity: "alpha" }).respond(modelDefaults({
    revision: "default-3", effective: noDefault,
  }));
  await settle();
  const rebased = modelSelection("deep", "default-3");
  (await previewDefault(rebased)).respond(modelReview(DEEP, "default-3"));
  await settle();
  button("Save model default").click();
  await settle();
  lastModelCall("identity.model_default.apply", rebased).respond({
    identity: "alpha", revision: "default-4", reload: { type: "pending" }, restart_pending: false,
  });
  await settle();
  const pending = modelDefaults({ revision: "default-4", configured: "deep", effective: noDefault, reload: { type: "pending" } });
  lastModelCall("identity.model_default.get", { identity: "alpha" }).respond(pending);
  await settle();
  expect(active.textContent).toContain("Daemon reload pending.");
  expect(active.textContent).toContain("No shared default configured");
  expect(field.value).toBe("deep");
  expect(button("Save model default").disabled).toBe(true);
  button("Refresh model defaults").click();
  lastModelCall("identity.model_default.get", { identity: "alpha" }).respond({ ...pending, reload: { type: "refused" } });
  await settle();
  expect(active.textContent).toContain("kept its previous policy");
  expect(active.textContent).not.toContain("Shared preset (deep)");
  expect(field.value).toBe("deep");
});

test("guards model defaults navigation and connection changes with an unreviewed choice", async () => {
  await openModelDefaults();
  const field = changeSelect(sharedPresetField(), "deep");
  const preview = await previewDefault(modelSelection("deep"));
  find<HTMLAnchorElement>('.toolbar a[href="#repositories"]').click();
  expect(dialog().textContent).toContain("Discard");
  expect(document.activeElement).toBe(button("Keep editing"));
  button("Keep editing").click();
  await settle();
  expect(document.activeElement).toBe(field);
  expect(window.location.hash).toBe("#repositories/model-defaults");
  expect(field.value).toBe("deep");
  expect(preview.init.signal?.aborted).toBe(false);
  find<HTMLButtonElement>(".repositories .toolbar button").click();
  button("Discard changes").click();
  expect(preview.init.signal?.aborted).toBe(true);
  connect("beta");
  const fresh = modelDefaults({
    identity: "beta", effective: { value: null, source: "the default" }, presets: [], fallbacks: {},
  });
  lastModelCall("identity.model_default.get", { identity: "beta" }).respond(fresh);
  preview.respond(modelReview());
  await settle();
  expect(find('[aria-labelledby="model-preset-catalog"]').textContent).toContain("No presets are available");
  expect(host.querySelector("#model-default-preview")).toBeNull();
  expect(find(".repositories").textContent).not.toContain("fixture-deep");
});

test("keeps settings and preview scoped to the selected repository", async () => {
  const late = await openRepositories();
  const picker = find<HTMLSelectElement>(".repo-picker-narrow select");
  expect(picker.value).toBe("sample");
  changeSelect(picker, "standby");
  expect(late.init.signal?.aborted).toBe(true);
  const standby = repoSettings("standby");
  lastRepoCall("repo.settings.get", { identity: "alpha", repo: "standby" }).respond(standby);
  await settle();
  late.respond(repoSettings("sample"));
  await settle();
  expect(find("#repository-heading").textContent).toBe("standby");
  expect(find('[aria-labelledby="current-repo-policy"]').textContent).toContain("fixture-standby");
  expect(find('[aria-labelledby="current-repo-policy"]').textContent).toContain("None (explicit)");
  expect(find('[aria-labelledby="current-repo-policy"]').textContent).toContain("repo.standby.fallback");
  expect(find(".repositories").textContent).not.toContain("/fixture/private-checkout");

  changeSelect(repoField("Effort"), "high");
  changeSelect(repoField("Fallback policy"), "inherit");
  button("Preview changes").click();
  const preview = lastRepoCall("repo.settings.preview", {
    identity: "alpha", repo: "standby", revision: standby.revision,
    edits: { effort: { type: "set", value: "high" }, fallback: { type: "inherit" } },
  });
  button("sample").click();
  button("Discard changes").click();
  expect(preview.init.signal?.aborted).toBe(true);
  const sample = repoSettings("sample");
  lastRepoCall("repo.settings.get", { identity: "alpha", repo: "sample" }).respond(sample);
  preview.respond({ ...standby, configured: { fallback: [], effort: "high" } });
  await settle();
  expect(find('[aria-labelledby="current-repo-policy"]').textContent).toContain("fixture-primary");
  expect(find('[aria-labelledby="current-repo-policy"]').textContent).toContain("Configured · Inherited");
  expect(host.querySelector(".repo-preview")).toBeNull();
  expect(repoField("Effort").value).toBe("");
  expect(button("Save changes").disabled).toBe(true);
});

test("shows post-batch file settings and daemon state separately on the narrow repository view", async () => {
  resizeBoard(false);
  const sample = repoSettings("sample");
  const at = Date.UTC(2026, 4, 6, 12);
  const recipe = { configured: true, configured_timeout_s: "120", active: true, active_timeout_s: "420", last_successful_reload_ms: at };
  (await openRepositories()).respond({ ...sample, reload: { type: "pending" }, post_batch: recipe });
  await settle();

  const panel = () => find('[aria-labelledby="post-batch-settings"]');
  const fields = () => [...panel().querySelectorAll(".repo-policy > div")].map((row) =>
    [row.querySelector("dt")?.textContent, row.querySelector("dd")?.textContent?.trim()]);
  expect(fields().slice(0, 2)).toEqual([
    ["Configuration file", "Configured · 120 s timeout"], ["Daemon snapshot", "Active · 420 s timeout"],
  ]);
  expect(panel().querySelector('[role="status"]')?.textContent).toContain("reload pending");
  expect(panel().querySelector("time")?.dateTime).toBe(new Date(at).toISOString());

  button("Refresh settings").click();
  lastRepoCall("repo.settings.get", { identity: "alpha", repo: "sample" }).respond({
    ...sample, configured: null, reload: { type: "refused" },
    post_batch: { ...recipe, configured: null, configured_timeout_s: null },
  });
  await settle();
  expect(fields().slice(0, 2)).toEqual([
    ["Configuration file", "Unavailable"], ["Daemon snapshot", "Active · 420 s timeout"],
  ]);
  expect(panel().querySelector('[role="status"]')?.textContent).toContain("rejecting the reload");

  changeSelect(find(".repo-picker-narrow select"), "standby");
  lastRepoCall("repo.settings.get", { identity: "alpha", repo: "standby" }).respond(repoSettings("standby"));
  await settle();
  expect(fields().slice(0, 2)).toEqual([
    ["Configuration file", "Not configured"], ["Daemon snapshot", "Inactive"],
  ]);
  const link = panel().querySelector("a")!;
  expect(link.hash).toBe("#progress/standby");
  link.click();
  await settle();
  expect(location.hash).toBe("#progress/standby");
  progressCall("standby");
});

function fallbackOrder() {
  return [...host.querySelectorAll<HTMLElement>("[data-fallback-preset]")].map((row) => row.dataset.fallbackPreset);
}

test("saves the fallback order reviewed after keyboard and pointer sorting", async () => {
  const sample = repoSettings("sample");
  (await openRepositories()).respond(sample);
  await settle();
  changeSelect(repoField("Fallback policy"), "custom");
  expect(fallbackOrder()).toEqual(["quick", "deep", "reserve"]);
  expect(button("Save changes").disabled).toBe(true);
  const grip = button("Reorder quick");
  grip.focus();
  press(" ");
  press("ArrowDown");
  expect(find('[data-fallback-preset="deep"]').dataset.dropEdge).toBe("after");
  press("Escape");
  await settle();
  expect(document.activeElement).toBe(grip);
  expect(fallbackOrder()).toEqual(["quick", "deep", "reserve"]);
  press(" ");
  press("ArrowDown");
  press("Enter");
  await settle();
  expect(document.activeElement).toBe(grip);
  expect(fallbackOrder()).toEqual(["deep", "quick", "reserve"]);

  const pointer = pointerGesture("touch");
  const reserveGrip = button("Reorder reserve");
  const deep = find('[data-fallback-preset="deep"]');
  vi.spyOn(deep, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 20, 200, 50));
  try {
    pointer.down(reserveGrip, 90);
    pointer.move(deep, 25);
    expect(deep.dataset.dropEdge).toBe("before");
    pointer.cancel(deep);
    await settle();
    expect(fallbackOrder()).toEqual(["deep", "quick", "reserve"]);
    expect(document.activeElement).toBe(reserveGrip);
    pointer.down(reserveGrip, 90);
    pointer.move(deep, 25);
    pointer.up(deep, 25);
    await settle();
  } finally {
    pointer.restore();
  }
  expect(document.activeElement).toBe(reserveGrip);
  const order = ["reserve", "deep", "quick"];
  expect(fallbackOrder()).toEqual(order);
  button("Preview changes").click();
  const request = { repo: "sample", identity: "alpha", revision: sample.revision,
    edits: { fallback: { type: "set" as const, value: order } } };
  const configured = { fallback: order };
  const effective = { ...sample.effective, fallback: { source: "`repo.sample.fallback`", value: [RESERVE, DEEP, QUICK] } };
  lastRepoCall("repo.settings.preview", request).respond({ ...sample, configured, effective });
  await settle();
  expect(find("#repo-preview-heading").textContent).toBe("Preview for sample");
  expect([...host.querySelectorAll(".repo-preview .repo-candidates li")].map((item) => item.firstChild?.textContent?.trim())).toEqual(order);
  expect(sessions).toHaveLength(0);
  expect(calls.some(({ body }) => body.method === "repo.settings.apply")).toBe(false);
  button("Save changes").click();
  sessions[0].respond();
  await settle();
  const apply = lastRepoCall("repo.settings.apply", request);
  expect(apply.init.credentials).toBe("same-origin");
  apply.respond({ identity: "alpha", repo: "sample", revision: "saved", reload: { type: "pending" }, restart_pending: true });
  await settle();
  expect(find(".repo-feedback").textContent).toContain("Settings saved for sample.");
  expect(find('[aria-labelledby="current-repo-policy"]').textContent).toContain("daemon restart");
  const read = lastRepoCall("repo.settings.get", { identity: "alpha", repo: "sample" });
  read.respond({ ...sample, configured, revision: "saved", reload: { type: "pending" }, restart_pending: true });
  await settle();
  expect(find('[aria-labelledby="current-repo-policy"]').textContent).toContain("Daemon reload pending.");
  expect(fallbackOrder()).toEqual(order);
  expect(find(".repo-form").textContent).not.toContain("Unsaved changes");
});

test("previews an empty fallback override and restores inheritance independently", async () => {
  const sample = repoSettings("sample");
  (await openRepositories()).respond(sample);
  await settle();
  const policy = changeSelect(repoField("Fallback policy"), "custom");
  for (const preset of ["quick", "deep", "reserve"]) button(`Remove ${preset}`).click();
  expect(fallbackOrder()).toEqual([]);
  expect(find(".repo-form").textContent).toContain("explicitly disables fallback");
  button("Preview changes").click();
  const pending = lastRepoCall("repo.settings.preview", {
    identity: "alpha", repo: "sample", revision: sample.revision, edits: { fallback: { type: "set", value: [] } },
  });
  changeSelect(policy, "inherit");
  expect(pending.init.signal?.aborted).toBe(true);
  expect(find(".repo-form").textContent).not.toContain("Unsaved changes");
  expect(button("Save changes").disabled).toBe(true);
});

test("keeps a dirty repository form across declined repository and browser navigation", async () => {
  (await openRepositories()).respond(repoSettings("sample"));
  await settle();
  changeSelect(repoField("Auto-pause"), "false").focus();
  const field = repoField("Auto-pause");
  const unload = new Event("beforeunload", { cancelable: true });
  expect(window.dispatchEvent(unload)).toBe(false);
  const picker = find<HTMLSelectElement>(".repo-picker-narrow select");
  changeSelect(picker, "standby");
  expect(picker.value).toBe("sample");
  expect(dialog().getAttribute("aria-labelledby")).toBe("discard-heading");
  expect(document.activeElement).toBe(button("Keep editing"));
  press("Escape");
  await settle();
  expect(document.activeElement).toBe(field);
  expect(field.value).toBe("false");
  expect(lastRepoCall("repo.settings.get", { identity: "alpha", repo: "sample" }).init.signal?.aborted).toBe(false);

  window.history.back();
  await vi.waitFor(() => expect(host.querySelector("dialog[open]")).not.toBeNull());
  expect(location.hash).toBe("#repositories");
  button("Keep editing").click();
  await settle();
  expect(field.value).toBe("false");
  expect(document.activeElement).toBe(field);
  window.history.back();
  await vi.waitFor(() => expect(host.querySelector("dialog[open]")).not.toBeNull());
  button("Discard changes").click();
  await vi.waitFor(() => expect(location.hash).toBe("#board"));
  expect(find("h1").textContent).toBe("Kanban");
  expect(sessions).toHaveLength(0);
});

test("labels invalid fields and keeps draft edits through validation and a save conflict", async () => {
  const sample = repoSettings("sample");
  (await openRepositories()).respond(sample);
  await settle();
  find<HTMLInputElement>('input[aria-label="Override Token budget (eqv)"]').click();
  const selector = '.repo-form input[inputmode="numeric"]';
  const budget = input(selector, "0");
  button("Preview changes").click();
  expect(budget.getAttribute("aria-invalid")).toBe("true");
  expect(document.activeElement).toBe(budget);
  expect(budget.getAttribute("aria-describedby")).toBeTruthy();
  expect(calls.some(({ body }) => body.method === "repo.settings.preview")).toBe(false);

  const count = "9007199254740993";
  input(selector, count);
  changeSelect(repoField("Auto-pause"), "false");
  changeSelect(repoField("Primary preset"), "deep");
  const request: BoardRpc["repo.settings.preview"]["params"] = { identity: "alpha", repo: "sample", revision: sample.revision,
    edits: { budget_eqv: { type: "set", value: count }, auto_pause: { type: "set", value: false }, preset: { type: "set", value: "deep" } } };
  const preview = () => lastRepoCall("repo.settings.preview", request);
  button("Preview changes").click();
  preview().refuse(-32602);
  await settle();
  expect(find('.repo-feedback [role="alert"]').textContent).toContain("daemon rejected these settings");
  expect(budget.value).toBe(count);

  button("Preview changes").click();
  preview().respond({ ...sample, configured: { budget_eqv: count, auto_pause: false, preset: "deep" } });
  await settle();
  button("Save changes").click();
  sessions[0].respond();
  await settle();
  lastRepoCall("repo.settings.apply", request).refuse(-32009);
  await settle();
  expect(find('.repo-feedback [role="alert"]').textContent).toContain("configuration changed");
  expect(button("Save changes").disabled).toBe(true);
  expect(button("Preview changes").disabled).toBe(true);
  expect(budget.value).toBe(count);
  expect(repoField("Auto-pause").value).toBe("false");

  button("Refresh settings").click();
  lastRepoCall("repo.settings.get", { identity: "alpha", repo: "sample" }).respond({
    ...sample, configured: { priority: 4 }, revision: "new-config",
  });
  await settle();
  expect(budget.value).toBe(count);
  expect(repoField("Primary preset").value).toBe("deep");
  button("Preview changes").click();
  lastRepoCall("repo.settings.preview", { ...request, revision: "new-config" });
});

function progressRepo(repo: string, facts: Partial<RepoOverview> = {}): RepoOverview {
  return { repo, path: "/synthetic", queue: "board", state: "idle", ...facts };
}

function progressStatus(repo: RepoOverview, facts: Partial<NonNullable<Overview["progress"]>> = {}, identity = "alpha"): Overview {
  return {
    ...USAGE_STATUS, identity, accounts: [], now_ms: Date.now(),
    repos: [repo, progressRepo(repo.repo === "sample" ? "standby" : "sample")],
    sessions: { held: repo.current ? 1 : 0, limit: 2 }, progress: { repo: repo.repo, ...facts },
  };
}

function progressCall(repo: string, identity = "alpha") {
  const index = calls.map(({ body }) => body.method).lastIndexOf("status.overview");
  return call(index, "status.overview", { identity, progress_repo: repo });
}

function progressPage(repo: string, column: string, limit: number, identity = "alpha") {
  const request = calls.filter(({ body }) => body.method === "card.page" && body.params.column === column).at(-1);
  return call(calls.indexOf(request!), "card.page", { identity, repo, column, limit });
}

async function progressPages(repo: string, rows: CardPageRow[], attention = 0, identity = "alpha", active?: CardPageRow) {
  await vi.advanceTimersByTimeAsync(0);
  const ready = rows.filter(({ column }) => column === "Ready");
  const done = rows.filter(({ column }) => column === "Done");
  progressPage(repo, "Needs you", 1, identity).respond({ rows: [], total: attention });
  progressPage(repo, "Done", 1, identity).respond({ rows: done, total: done.length });
  if (active) call(calls.length - 1, "card.page", { identity, repo, limit: 1, search: `C-${active.card}` })
    .respond({ rows: [active], total: 1 });
  const pending = progressPage(repo, "Ready", 20, identity);
  return { pending, respond: () => pending.respond({ rows: ready, total: ready.length }) };
}

function progressFact(name: string) {
  const term = [...host.querySelectorAll(".progress-facts dt")].find((term) => term.textContent === name);
  expect(term, name).toBeDefined();
  return term!.nextElementSibling as HTMLElement;
}

function progressPath(hash: string) {
  window.history.replaceState(null, "", hash);
  window.dispatchEvent(new HashChangeEvent("hashchange"));
}

test("replays delayed Board, Progress and Reports reads with the same renders and page order", async () => {
  rawPages = true;
  vi.useFakeTimers();
  const read = dashboardRpc.boardRpc;
  const fixtureFetch = globalThis.fetch;
  const delayMs = 120;
  const original = Array.from({ length: 52 }, (_, index) => row(index + 1, `Replay ${index + 1}`, "Ready", index, "sample"));
  const revised = [{ ...original[0], title: "Replay updated" }, ...original.slice(1)];

  async function replay(coalesce: boolean) {
    unmount();
    localStorage.clear();
    window.history.replaceState(null, "", "#board");
    unmount = render(() => <BoardApp />, host);
    calls.length = 0;
    resizeBoard(true);
    vi.setSystemTime(USAGE_NOW);
    const started = Date.now();
    const latencies: number[] = [];
    const renders: { heading: string | null; timeMs: number; visible: unknown }[] = [];
    const successfulByStep: number[] = [];
    const observers: Promise<unknown>[] = [];
    let rows = original;

    // Replay a second overlapping consumer for selected RPCs through the real dashboard client.
    // The baseline gives that consumer a separate pool with the same credentials and wire params.
    const observe = vi.spyOn(dashboardRpc, "boardRpc").mockImplementation((connection, method, params, signal) => {
      const primary = read(connection, method, params, signal);
      if ((method === "card.page" && "column" in params && params.column === "Ready" && "search" in params && params.search)
        || (method === "status.overview" && "progress_repo" in params)
        || method === "tokens.usage" || method === "reflect.get") {
        observers.push(read<dashboardRpc.ReadMethod | "hello">(coalesce ? connection : { ...connection }, method, params, signal).catch((failure) => {
          if (!signal.aborted) throw failure;
          return undefined;
        }));
      }
      return primary;
    });
    vi.stubGlobal("fetch", (url: RequestInfo | URL, init: RequestInit) => {
      const sent = Date.now();
      const response = fixtureFetch(url, init);
      const request = calls.at(-1)!;
      const timer = window.setTimeout(() => {
        const { body } = request;
        if (body.method === "card.page") request.respond(fixturePage(body.params, rows));
        else if (body.method === "status.overview") request.respond(body.params.progress_repo
          ? progressStatus(progressRepo(body.params.progress_repo)) : USAGE_STATUS);
        else if (body.method === "tokens.usage") {
          const { from_ms, to_ms } = body.params;
          request.respond({ ...USAGE, summary: { ...USAGE.summary, from_ms, to_ms } });
        } else if (body.method === "tokens.pace") request.respond(USAGE_PACE);
        else if (body.method === "reflect.get") {
          const { from_ms, to_ms } = body.params;
          request.respond({ ...RUN_REPORT, from_ms, to_ms });
        } else throw new Error(`Unexpected fixture request ${body.method}`);
      }, delayMs);
      init.signal?.addEventListener("abort", () => {
        window.clearTimeout(timer);
        request.lose();
      }, { once: true });
      return response.then((reply) => {
        if (reply.ok) latencies.push(Date.now() - sent);
        return reply;
      });
    });

    function snapshot(visible: unknown) {
      renders.push({ heading: find("main h1").textContent, timeMs: Date.now() - started, visible });
      successfulByStep.push(latencies.length);
    }

    function follow(view: "usage" | "run-analysis" | "board") {
      const link = find<HTMLAnchorElement>(`nav a[data-view="${view}"]`);
      link.click();
      expect(link.getAttribute("aria-current")).toBe("page");
    }

    try {
      connect("alpha");
      await vi.advanceTimersByTimeAsync(30);
      expect(latencies).toEqual([]);
      const search = find<HTMLInputElement>('.board-filters input[type="search"]');
      search.focus();
      input('.board-filters input[type="search"]', "Replay");
      resizeBoard(false);
      const picker = find<HTMLSelectElement>(".status-picker select");
      expect([...picker.options].some(({ value }) => value === "")).toBe(false);
      expect(document.activeElement).toBe(search);
      expect(search.value).toBe("Replay");
      expect(host.textContent).toContain("Loading board");
      changeSelect(picker, "Ready");
      await vi.advanceTimersByTimeAsync(delayMs);
      expect(columnCards("Ready")).toEqual(original.slice(0, 50).map(({ card, title }) => `#${card} ${title}`));
      snapshot(columnCards("Ready"));
      button("Load more Ready").click();
      const backlog = find<HTMLElement>('[data-column="backlog"]');
      expect(backlog.hidden).toBe(true);
      resizeBoard(true);
      changeSelect(picker, "");
      expect(backlog.hidden).toBe(false);
      expect(columnCards("Ready")).toHaveLength(50);
      resizeBoard(false);
      changeSelect(picker, "Ready");
      expect(backlog.hidden).toBe(true);
      await vi.advanceTimersByTimeAsync(delayMs);
      expect(columnCards("Ready")).toEqual(original.map(({ card, title }) => `#${card} ${title}`));
      snapshot(columnCards("Ready"));

      progressPath("#progress/sample");
      await vi.advanceTimersByTimeAsync(2 * delayMs);
      const queue = find(".progress-view ol");
      expect(queue.textContent).toContain("Replay 20");
      snapshot(queue.textContent);
      follow("usage");
      await vi.advanceTimersByTimeAsync(delayMs);
      expect(find(".usage-chart").isConnected).toBe(true);
      snapshot(find(".usage-chart").textContent);
      follow("run-analysis");
      await vi.advanceTimersByTimeAsync(delayMs);
      expect(find("#run-group-heading").textContent).toBe("sample / claude");
      snapshot(find('[aria-label="Attempt groups table"]').textContent);

      rows = revised;
      follow("board");
      await vi.advanceTimersByTimeAsync(2 * delayMs);
      expect(columnCards("Ready")).toEqual(revised.map(({ card, title }) => `#${card} ${title}`));
      snapshot(columnCards("Ready"));
      return { renders, observers: await Promise.all(observers), successfulByStep, successfulReads: latencies.length,
        rpcLatencyMs: [...new Set(latencies)], elapsedMs: Date.now() - started };
    } finally {
      observe.mockRestore();
      vi.stubGlobal("fetch", fixtureFetch);
    }
  }

  const baseline = await replay(false);
  const coalesced = await replay(true);
  expect(coalesced.renders.map(({ heading }) => heading)).toEqual(["Kanban", "Kanban", "Progress", "Usage", "Run analysis", "Kanban"]);
  expect(coalesced.renders).toEqual(baseline.renders);
  expect(coalesced.observers).toEqual(baseline.observers);
  expect([baseline.successfulReads, coalesced.successfulReads]).toEqual([31, 24]);
  expect(coalesced.rpcLatencyMs).toEqual([delayMs]);
  expect(coalesced.rpcLatencyMs).toEqual(baseline.rpcLatencyMs);
  expect(coalesced.elapsedMs).toBe(baseline.elapsedMs);
  console.info("Synthetic dashboard replay", { baseline: baseline.successfulReads, coalesced: coalesced.successfulReads,
    baselineByStep: baseline.successfulByStep, coalescedByStep: coalesced.successfulByStep,
    renderMs: coalesced.renders.map(({ timeMs }) => timeMs), rpcLatencyMs: coalesced.rpcLatencyMs, elapsedMs: coalesced.elapsedMs });
});

function queueObservation(repo: string, paused: boolean, hold?: string) {
  const queue_control = { identity: "alpha", repo, paused, identity_paused: false, hold };
  return progressStatus(progressRepo(repo, { queue: "local_file" }), { queue_control });
}

async function confirmProgressQueue(pause: boolean, repo: string) {
  const label = pause ? "Pause repository" : "Resume repository";
  const trigger = button(label);
  expect(trigger.getAttribute("aria-disabled")).toBe("false");
  trigger.focus();
  trigger.click();
  expect(find("dialog[open] h2").textContent).toBe(`${label} ${repo}?`);
  expect(document.activeElement).toBe(button("Cancel"));
  if (pause) expect(find("dialog[open] p").textContent).toContain("Any active attempt can finish.");
  find<HTMLButtonElement>("dialog[open] .card-actions button:last-child").click();
  const session = sessions.at(-1)!;
  expect(session.init.credentials).toBe("same-origin");
  session.respond();
  await vi.advanceTimersByTimeAsync(0);
  const request = call(calls.length - 1, pause ? "progress.pause" : "progress.resume", { identity: "alpha", repo });
  expect(request.init.credentials).toBe("same-origin");
  return { request, trigger };
}

test("confirms Progress pause and resume for the selected repository and reports a remaining hold", async () => {
  vi.useFakeTimers();
  progressPath("#progress/sample");
  connect("alpha");
  progressCall("sample").respond(queueObservation("sample", false));
  await vi.advanceTimersByTimeAsync(0);
  const panel = () => find('[aria-labelledby="progress-queue"]');
  const pause = await confirmProgressQueue(true, "sample");
  expect(panel().textContent).toContain("Repository queue unpaused.");
  pause.request.respond({ identity: "alpha", repo: "sample", paused: true, identity_paused: false, hold: "pause" });
  await vi.advanceTimersByTimeAsync(0);
  expect(panel().textContent).toContain("Repository queue paused.");
  expect(progressFact("Ready status").textContent).toBe("Manually paused");
  expect(document.activeElement).toBe(button("Resume repository"));

  progressCall("sample").respond(queueObservation("sample", true, "pause"));
  await vi.advanceTimersByTimeAsync(0);
  const resume = await confirmProgressQueue(false, "sample");
  expect(panel().textContent).toContain("Repository queue paused.");
  resume.request.respond({ identity: "alpha", repo: "sample", paused: false, identity_paused: false, hold: "reserve" });
  await vi.advanceTimersByTimeAsync(0);
  expect(panel().textContent).toContain("Provider reserve still blocks admission.");
  expect(progressFact("Ready status").textContent).toBe("Held by the daemon");
  expect(document.activeElement).toBe(button("Pause repository"));
});

test("recovers Progress queue confirmation after conflict, lost response and repository switch", async () => {
  vi.useFakeTimers();
  progressPath("#progress/sample");
  connect("alpha");
  progressCall("sample").respond(queueObservation("sample", false));
  await vi.advanceTimersByTimeAsync(0);
  const pause = await confirmProgressQueue(true, "sample");
  pause.request.refuse(-32007);
  await vi.advanceTimersByTimeAsync(0);
  expect(find('.progress-view [role="alert"]').textContent).toContain("The repository pause changed");
  expect(document.activeElement).toBe(pause.trigger);
  expect(pause.trigger.getAttribute("aria-disabled")).toBe("true");
  progressCall("sample").respond(queueObservation("sample", true, "pause"));
  await vi.advanceTimersByTimeAsync(0);

  const resume = await confirmProgressQueue(false, "sample");
  resume.request.lose();
  await vi.advanceTimersByTimeAsync(0);
  expect(find('.progress-view [role="alert"]').textContent).toContain("could not be confirmed");
  expect(document.activeElement).toBe(resume.trigger);
  progressCall("sample").respond(queueObservation("sample", true, "pause"));
  await vi.advanceTimersByTimeAsync(0);

  const pending = await confirmProgressQueue(false, "sample");
  const picker = find<HTMLSelectElement>(".progress-toolbar select");
  changeSelect(picker, "standby");
  expect(pending.request.init.signal?.aborted).toBe(true);
  expect(document.activeElement).toBe(picker);
  expect(host.querySelector("dialog[open]")).toBeNull();
  progressCall("standby").respond(queueObservation("standby", false));
  pending.request.respond({ identity: "alpha", repo: "sample", paused: false, identity_paused: false });
  await vi.advanceTimersByTimeAsync(0);
  expect(button("Pause repository").getAttribute("aria-disabled")).toBe("false");
  expect(host.querySelector('.progress-view [role="alert"]')).toBeNull();
  button("Pause repository").click();
  expect(find("dialog[open] h2").textContent).toBe("Pause repository standby?");
  expect(document.activeElement).toBe(button("Cancel"));
});

test("follows idle, running, verifying and Done using observed progress", async () => {
  vi.useFakeTimers();
  vi.setSystemTime(USAGE_NOW);
  resizeBoard(false);
  connect("alpha");
  const blocked = row(10, "Blocked fixture", "Ready", 20, "sample");
  const eligible = row(28, "Run fixture", "Ready", 90, "sample");
  call(0, "board", { identity: "alpha" }).respond([blocked, eligible]);
  await vi.advanceTimersByTimeAsync(0);
  changeSelect(find(".board-filters select"), "sample");
  input(".board-filters input", "Run");
  find<HTMLAnchorElement>('nav a[href="#progress"]').click();
  const listing = progressStatus(progressRepo("sample"));
  progressCall("").respond({ ...listing, progress: undefined });
  await vi.advanceTimersByTimeAsync(0);
  expect(document.activeElement).toBe(find("h1"));

  rawPages = true;
  const idle = progressRepo("sample", {
    slot: "waiting", waiting: [{ item: "sample#10", blockers: [{ item: "sample#8", state: "needs_you" }] }],
  });
  progressCall("sample").respond(progressStatus(idle, {
    ready_wait: { reason: "slot", candidate: 28, dependencies: [10], valid_for_ms: 45_000 },
  }));
  (await progressPages("sample", [blocked, eligible], 3)).respond();
  await vi.advanceTimersByTimeAsync(0);
  expect(find('[aria-labelledby="progress-current"]').textContent).toContain("Idle");
  expect(progressFact("Ready status").textContent).toContain("#28 Run fixture · Waiting for a run slot");
  expect(progressFact("Attention").textContent).toBe("3");
  expect(find(".progress-slots").textContent).toContain("0 of 2 in use");
  expect([...host.querySelectorAll(".progress-panel ol a")].map((link) => link.textContent))
    .toEqual(["#10 Blocked fixture", "#28 Run fixture"]);
  expect(find('a[href="#progress/sample/card-8"]').parentElement?.textContent).toContain("Waiting on #8 · Needs you");

  await vi.advanceTimersByTimeAsync(30_000);
  const running = progressRepo("sample", { state: "working", slot: "held",
    current: { item: "sample#28", attempt: 2, since_ms: Date.now() - 4_000, state: "running" } });
  const active = { ...eligible, column: "In progress" };
  progressCall("sample").respond(progressStatus(running, { model: "fixture-observed" }));
  (await progressPages("sample", [blocked], 0, "alpha", active)).respond();
  await vi.advanceTimersByTimeAsync(0);
  expect(progressFact("Phase").textContent).toBe("Running");
  expect(progressFact("Active card").textContent).toBe("#28 Run fixture");
  expect(progressFact("Attempt").textContent).toBe("2");
  expect(progressFact("Effective model").textContent).toBe("fixture-observed");
  expect(progressFact("Elapsed in phase").textContent).toBe("4 s");
  expect(find(".progress-slots").textContent).toContain("1 of 2 in use");
  expect(find(".progress-view .read-updated time").getAttribute("datetime")).toBe(new Date(Date.now()).toISOString());
  await vi.advanceTimersByTimeAsync(2_000);
  expect(progressFact("Elapsed in phase").textContent).toBe("6 s");

  const trigger = progressFact("Active card").querySelector("a")!;
  trigger.focus();
  trigger.click();
  expect(window.location.hash).toBe("#progress/sample/card-28");
  const detailRead = call(calls.length - 1, "card.show", { identity: "alpha", card: 28 });
  detailRead.respond(detail(active, "Synthetic run"));
  await vi.advanceTimersByTimeAsync(0);
  expect(document.activeElement).toBe(find("#card-dialog-heading"));
  const dialogCalls = calls.length;
  await vi.advanceTimersByTimeAsync(30_000);
  expect(calls.slice(dialogCalls).map(({ body }) => body.method)).toEqual(["card.show"]);
  button("Close").click();
  await vi.advanceTimersByTimeAsync(0);
  expect(document.activeElement).toBe(trigger);
  expect(window.location.hash).toBe("#progress/sample");

  const verdict = { item: "sample#28", attempt: 2, run: 1, result: "pass", ended_ms: Date.now() };
  progressCall("sample").respond(progressStatus({ ...running, current: { ...running.current!, state: "verifying", since_ms: 0 } }));
  (await progressPages("sample", [blocked], 0, "alpha", { ...active, column: "Verify" })).respond();
  await vi.advanceTimersByTimeAsync(0);
  expect(progressFact("Phase").textContent).toBe("Verifying");
  expect(progressFact("Effective model").textContent).toBe("Unavailable");
  expect(progressFact("Elapsed in phase").textContent).toBe("Unavailable");
  expect(find(".progress-view").textContent).not.toMatch(/%|remaining|ETA/i);

  button("Refresh progress").click();
  const done = { ...eligible, column: "Done", completed_ms: Date.now() };
  progressCall("sample").respond(progressStatus(progressRepo("sample", { last_verdict: verdict, hold: "pause" })));
  (await progressPages("sample", [blocked, done])).respond();
  await vi.advanceTimersByTimeAsync(0);
  expect(progressFact("Latest verdict").textContent).toContain("Pass · #28 · attempt 2");
  expect(progressFact("Hold").textContent).toBe("Pause");
  expect(progressFact("Latest Done card").querySelector("a")?.hash).toBe("#progress/sample/card-28");
  expect(find<HTMLSelectElement>(".progress-toolbar select").value).toBe("sample");
  find<HTMLAnchorElement>('nav a[data-view="board"]').click();
  expect(find<HTMLSelectElement>(".board-filters select").value).toBe("sample");
  expect(find<HTMLInputElement>(".board-filters input").value).toBe("Run");
});

test("keeps dependency and candidate links in place as Ready observations refresh", async () => {
  vi.useFakeTimers();
  rawPages = true;
  progressPath("#progress/sample");
  connect("alpha");
  const blocked = row(10, "Earlier fixture", "Ready", 1, "sample");
  const eligible = row(28, "Later fixture", "Ready", 2, "sample");
  const repo = progressRepo("sample", {
    waiting: [{ item: "sample#10", blockers: [{ item: "sample#8" }] }],
  });
  const ready = { reason: "next_tick" as const, candidate: 28, dependencies: [10], valid_for_ms: 5_000 };
  async function respond(facts: Partial<NonNullable<Overview["progress"]>>) {
    progressCall("sample").respond(progressStatus(repo, facts));
    (await progressPages("sample", [blocked, eligible])).respond();
    await vi.advanceTimersByTimeAsync(0);
  }
  await respond({ ready_wait: ready });
  const status = progressFact("Ready status");
  const candidate = status.querySelector("a")!;
  const earlier = find<HTMLAnchorElement>('.progress-panel ol a[href="#progress/sample/card-10"]');
  const later = find<HTMLAnchorElement>('.progress-panel ol a[href="#progress/sample/card-28"]');
  const blocker = find<HTMLAnchorElement>('a[href="#progress/sample/card-8"]');
  expect(candidate.hash).toBe("#progress/sample/card-28");
  expect(status.textContent).toContain("Eligible at last check, awaiting a scheduler tick");
  expect(progressFact("Repository slot").textContent).toBe("Available at last observation");
  expect(earlier.parentElement?.textContent).toContain("Waiting on dependencies");

  candidate.focus();
  button("Refresh progress").click();
  await respond({ ready_wait: { ...ready, reason: "slot" } });
  expect(document.activeElement).toBe(candidate);
  expect(status.querySelector("a")).toBe(candidate);
  expect(status.textContent).toContain("Waiting for a run slot");

  await vi.advanceTimersByTimeAsync(5_000);
  expect(status.textContent).toBe("Ready observation is stale");
  expect(status.querySelector("a")).toBeNull();
  expect(document.activeElement).toBe(later);

  blocker.focus();
  button("Refresh progress").click();
  await respond({ next_ready: 28 });
  expect(status.textContent).toBe("Ready observation is unavailable");
  expect(status.querySelector("a")).toBeNull();
  expect(document.activeElement).toBe(blocker);
});

test("keeps a full check pass on its exact commit and repository", async () => {
  vi.useFakeTimers();
  vi.setSystemTime(USAGE_NOW);
  resizeBoard(false);
  rawPages = true;
  progressPath("#progress/sample");
  connect("alpha");
  expect(find('.progress-view [role="status"]').textContent).toContain("Loading progress");

  const old = "a".repeat(40);
  const tip = "b".repeat(40);
  const queued = { commit: tip, state: { type: "queued" }, queued_ms: USAGE_NOW - 5_000 } as const;
  const running = { ...queued, state: { type: "in_progress" }, started_ms: USAGE_NOW - 3_000 } as const;
  const failed = { ...running, state: { type: "failed" }, ended_ms: USAGE_NOW, diagnostic: "Full check exited with code 3" } as const;
  const passed = { ...failed, commit: old, state: { type: "passed" }, diagnostic: undefined } as const;
  const done = { ...row(28, "Earlier landing", "Done", 1, "sample"), completed_ms: USAGE_NOW };
  const panel = '[aria-labelledby="progress-batch"]';
  const fact = (name: string) => [...find(panel).querySelectorAll("dt")]
    .find((term) => term.textContent === name)?.nextElementSibling;
  const renderStatus = async (batch: ProgressBatchVerification, repo = "sample") => {
    progressCall(repo).respond(progressStatus(progressRepo(repo), { batch_verification: batch }));
    (await progressPages(repo, repo === "sample" ? [done] : [])).respond();
    await vi.advanceTimersByTimeAsync(0);
  };

  const pendingTip = { enabled: true, current_commit: tip, check: null, last_attempt: passed, last_successful_commit: old };
  await renderStatus(pendingTip);
  expect(fact("Recipe")?.textContent).toBe("Enabled");
  expect(fact("Last observed local tip")?.textContent).toBe("bbbbbbbbbbbb · Unverified");
  expect(fact("Last observed local tip")?.querySelector("code")?.title).toBe(tip);
  expect(fact("Latest attempt")?.textContent).toBe("aaaaaaaaaaaa · Passed");
  expect(fact("Last passed commit")?.querySelector("code")?.title).toBe(old);
  expect(progressFact("Latest Done card").textContent).not.toContain("Passed");

  for (const [check, state] of [
    [queued, "Queued"], [running, "Running"], [failed, "Failed"],
    [{ ...failed, state: { type: "interrupted" } as const, diagnostic: undefined }, "Interrupted"],
  ] as const) {
    button("Refresh progress").click();
    await renderStatus({ ...pendingTip, check, last_attempt: check });
    expect(fact("Last observed local tip")?.textContent).toBe(`bbbbbbbbbbbb · ${state}`);
    expect(fact("Latest attempt")?.querySelector("code")?.title).toBe(tip);
    expect(fact("Latest attempt")?.textContent).toBe(`bbbbbbbbbbbb · ${state}`);
    expect(fact("Last passed commit")?.querySelector("code")?.title).toBe(old);
    if (state === "Queued") expect(fact("Started at")).toBeUndefined();
    if (state === "Running") {
      expect(fact("Started at")?.querySelector("time")?.dateTime).toBe(new Date(running.started_ms).toISOString());
      expect(fact("Ended at")).toBeUndefined();
      expect(fact("Duration")).toBeUndefined();
    }
    if (state === "Failed") {
      expect(fact("Ended at")?.querySelector("time")?.dateTime).toBe(new Date(failed.ended_ms).toISOString());
      expect(fact("Duration")?.querySelector("time")?.dateTime).toBe("PT3S");
      expect(fact("Check diagnostic")?.textContent).toBe(failed.diagnostic);
    }
  }

  button("Refresh progress").click();
  const superseded = progressCall("sample");
  const picker = find<HTMLSelectElement>(".progress-toolbar select");
  picker.focus();
  changeSelect(picker, "standby");
  expect(superseded.init.signal?.aborted).toBe(true);
  expect(host.querySelector(panel)).toBeNull();
  await renderStatus({ enabled: false, current_commit: "c".repeat(40), check: null,
    last_attempt: null, last_successful_commit: null }, "standby");
  superseded.respond(progressStatus(progressRepo("sample"), { batch_verification: pendingTip }));
  await vi.advanceTimersByTimeAsync(0);
  expect(document.activeElement).toBe(picker);
  expect(fact("Recipe")?.textContent).toBe("Disabled");
  expect(fact("Last observed local tip")?.textContent).toBe("cccccccccccc · Unverified");
  expect(fact("Latest attempt")?.textContent).toBe("No full check recorded");
  expect(fact("Last passed commit")).toBeUndefined();
});

test("opens the exact attempt timeline from Progress and verification links", async () => {
  vi.useFakeTimers();
  vi.setSystemTime(USAGE_NOW);
  resizeBoard(false);
  rawPages = true;
  progressPath("#progress/sample");
  connect("alpha");
  const card = row(28, "Current card", "Verify", 1, "sample");
  const run = { item: "sample#28", attempt: 1, run: 1, result: "fail", ended_ms: Date.now(), duration_ms: null } as const;
  const working = progressRepo("sample", { state: "working", current: {
    item: run.item, state: "verifying", attempt: 1, since_ms: Date.now() - 1_000,
  } });
  progressCall("sample").respond(progressStatus(working, { recent_verifications: [run] }));
  (await progressPages("sample", [], 0, "alpha", card)).respond();
  await vi.advanceTimersByTimeAsync(0);

  const trigger = find<HTMLAnchorElement>('#progress-verifications + ul a[href$="/attempts"]');
  expect(trigger.hash).toBe("#progress/sample/card-28/attempts");
  expect(find<HTMLAnchorElement>('[aria-labelledby="progress-current"] a[href$="/attempts"]').hash).toBe(trigger.hash);
  trigger.focus();
  trigger.click();
  call(calls.length - 1, "card.show", { identity: "alpha", card: 28 }).respond(detail(card, "Current body"));
  await vi.advanceTimersByTimeAsync(0);
  call(calls.length - 1, "card.attempt_timeline", { identity: "alpha", repo: "sample", card: 28 }).respond({
    identity: "alpha", repo: "sample", card: 28, older_attempts: false, attempts: [
      {
        attempt: 2, started_ms: Date.now(), state: "pending", session_ms: null, parked_ms: null, verdict_ms: null,
        older_verifications: false, verifications: [{ run: 3, result: "pending", duration_ms: null }],
      },
      {
        attempt: 1, started_ms: Date.now() - 12_000, state: "passed_on_repeat",
        session_ms: 700, resource_wait_ms: 30, parked_ms: 0, verdict_ms: 150,
        older_verifications: false, verifications: [
          { run: 1, result: "fail", duration_ms: 50 }, { run: 2, result: "pass", duration_ms: 100 },
        ],
      },
    ],
  });
  await vi.advanceTimersByTimeAsync(0);
  const tableRegion = find('[role="region"][aria-label="Attempt timeline table"]');
  expect(tableRegion.tabIndex).toBe(0);
  tableRegion.focus();
  expect(document.activeElement).toBe(tableRegion);
  const [pending, completed] = tableRegion.querySelectorAll("tbody tr");
  expect(pending.textContent).toContain("Pending");
  expect(pending.textContent).toContain("Run 3 · Pending · Unavailable");
  expect(completed.textContent).toContain("700 ms");
  expect(completed.textContent).toContain("30 ms");
  expect(completed.textContent).toContain("0 ms");
  expect(completed.textContent).toContain("Run 1 · Failed · 50 ms");
  expect(completed.textContent).toContain("Run 2 · Passed · 100 ms");

  button("Edit card").click();
  const draft = input(".editor textarea", "Unsaved draft");
  button("Attempt timeline").click();
  expect(draft.value).toBe("Unsaved draft");
  expect(host.querySelector('[aria-label="Attempt timeline table"]')).toBeNull();
  button("Cancel").click();
  button("Discard changes").click();
  button("Attempt timeline").click();
  call(calls.length - 1, "card.attempt_timeline", { identity: "alpha", repo: "sample", card: 28 }).respond({
    identity: "alpha", repo: "sample", card: 28, older_attempts: false, attempts: [],
  });
  await vi.advanceTimersByTimeAsync(0);
  expect(dialog().textContent).toContain("No recorded attempts.");
  button("Attempt timeline").focus();
  press("Escape");
  await vi.advanceTimersByTimeAsync(0);
  expect(location.hash).toBe("#progress/sample");
  expect(document.activeElement).toBe(trigger);
});

test("discards a late attempt timeline after switching repositories or cards", async () => {
  vi.useFakeTimers();
  progressPath("#progress/sample/card-28/attempts");
  connect("alpha");
  const first = row(28, "First details", "Done", 1, "sample");
  call(0, "card.show", { identity: "alpha", card: 28 }).respond(detail(first, "First body"));
  await vi.advanceTimersByTimeAsync(0);
  const oldRepo = call(calls.length - 1, "card.attempt_timeline", { identity: "alpha", repo: "sample", card: 28 });

  progressPath("#progress/standby/card-28/attempts");
  expect(oldRepo.init.signal?.aborted).toBe(true);
  call(calls.length - 1, "card.show", { identity: "alpha", card: 28 }).respond(detail({ ...first, repo: "standby" }, "Next body"));
  await vi.advanceTimersByTimeAsync(0);
  const oldCard = call(calls.length - 1, "card.attempt_timeline", { identity: "alpha", repo: "standby", card: 28 });

  progressPath("#progress/standby/card-32/attempts");
  expect(oldCard.init.signal?.aborted).toBe(true);
  const current = row(32, "Current details", "Done", 1, "standby");
  call(calls.length - 1, "card.show", { identity: "alpha", card: 32 }).respond(detail(current, "Current body"));
  await vi.advanceTimersByTimeAsync(0);
  call(calls.length - 1, "card.attempt_timeline", { identity: "alpha", repo: "standby", card: 32 }).respond({
    identity: "alpha", repo: "standby", card: 32, older_attempts: false, attempts: [],
  });
  for (const [request, repo] of [[oldRepo, "sample"], [oldCard, "standby"]] as const) {
    request.respond({ identity: "alpha", repo, card: 28, older_attempts: false, attempts: [
      { attempt: 123, started_ms: Date.now(), state: "stopped", older_verifications: false, verifications: [] },
    ] });
  }
  await vi.advanceTimersByTimeAsync(0);
  expect(dialog().textContent).toContain("Current body");
  expect(dialog().textContent).toContain("No recorded attempts.");
  expect(dialog().textContent).not.toContain("123");
});

test("shows stored verification results after Verify or when the browser misses it", async () => {
  vi.useFakeTimers();
  vi.setSystemTime(USAGE_NOW);
  rawPages = true;
  progressPath("#progress/sample");
  connect("alpha");
  const verifying = row(28, "Run fixture", "Verify", 1, "sample");
  const done = { ...verifying, column: "Done", completed_ms: Date.now() };
  const verifyingRepo = progressRepo("sample", { state: "working", current: {
    item: "sample#28", state: "verifying", attempt: 2, since_ms: Date.now() - 1_000,
  } });
  const failed = { item: "sample#28", attempt: 1, run: 2, result: "fail", ended_ms: Date.now() - 3_000, duration_ms: 3_000 } as const;
  const passed = { ...failed, attempt: 2, run: 3, result: "pass", ended_ms: Date.now(), duration_ms: null } as const;
  const retry = { ...failed, run: 1, ended_ms: Date.now() - 8_000 } as const;
  const strip = () => find('[aria-labelledby="progress-verifications"]');

  progressCall("sample").respond(progressStatus(verifyingRepo, { recent_verifications: [failed, retry] }));
  (await progressPages("sample", [], 0, "alpha", verifying)).respond();
  await vi.advanceTimersByTimeAsync(0);
  expect(strip().textContent).toContain("Failed · Attempt 1, run 2");
  const focused = strip().querySelector<HTMLAnchorElement>("li a")!;
  focused.focus();

  const finished = progressStatus(progressRepo("sample"), { recent_verifications: [passed, failed, retry] });
  button("Refresh progress").click();
  progressCall("sample").respond(finished);
  (await progressPages("sample", [done])).respond();
  await vi.advanceTimersByTimeAsync(0);
  expect(strip().textContent).toContain("Passed · Attempt 2, run 3");
  expect(strip().textContent).toContain("Failed · Attempt 1, run 2");
  expect(document.activeElement).toBe(focused);

  unmount();
  resizeBoard(false);
  unmount = render(() => <BoardApp />, host);
  progressCall("sample").respond(finished);
  (await progressPages("sample", [done])).respond();
  await vi.advanceTimersByTimeAsync(0);
  const [latest, earlier, first] = [...strip().querySelectorAll("li")];
  expect(latest.textContent).toContain("Passed · Attempt 2, run 3");
  expect(latest.querySelectorAll("time")).toHaveLength(1);
  expect(earlier.textContent).toContain("Failed · Attempt 1, run 2");
  expect(earlier.querySelector("time")?.dateTime).toBe(new Date(failed.ended_ms).toISOString());
  expect(earlier.querySelector('time[datetime="PT3S"]')?.textContent).toBe("3 s");
  expect(first.textContent).toContain("Failed · Attempt 1, run 1");
  const link = latest.querySelector("a")!;
  expect(link.hash).toBe("#progress/sample/card-28");
  link.focus();
  link.click();
  call(calls.length - 1, "card.show", { identity: "alpha", card: 28 }).respond(detail(done, "Synthetic run"));
  await vi.advanceTimersByTimeAsync(0);
  button("Close").click();
  await vi.advanceTimersByTimeAsync(0);
  expect(document.activeElement).toBe(link);
  expect(window.location.hash).toBe("#progress/sample");

  changeSelect(find(".progress-toolbar select"), "standby");
  expect(host.querySelector(".progress-verifications")).toBeNull();
  progressCall("standby").respond(progressStatus(progressRepo("standby"), { recent_verifications: [] }));
  (await progressPages("standby", [])).respond();
  await vi.advanceTimersByTimeAsync(0);
  expect(strip().textContent).toContain("No recent verifications.");
  expect(strip().querySelector("a")).toBeNull();
});

test("links from a scoped empty Verify column to recent verifications in a narrow board", async () => {
  vi.useFakeTimers();
  resizeBoard(false);
  connect("alpha");
  const done = row(28, "Run fixture", "Done", 1, "sample");
  call(0, "board", { identity: "alpha" }).respond([done]);
  await vi.advanceTimersByTimeAsync(0);
  changeSelect(find(".status-picker select"), "Verify");
  expect(host.querySelector('[data-column="verify"] .column-empty a')).toBeNull();
  changeSelect(find(".board-filters select"), "sample");
  call(calls.length - 1, "board", { identity: "alpha", repo: "sample" }).respond([done]);
  await vi.advanceTimersByTimeAsync(0);
  const link = find<HTMLAnchorElement>('[data-column="verify"] .column-empty a');
  expect(link.textContent).toBe("Recent verifications");
  expect(link.hash).toBe("#progress/sample");
  rawPages = true;
  link.click();
  await vi.advanceTimersByTimeAsync(0);
  expect(document.activeElement).toBe(find("h1"));
  progressCall("sample").respond(progressStatus(progressRepo("sample"), { recent_verifications: [] }));
  (await progressPages("sample", [done])).respond();
  await vi.advanceTimersByTimeAsync(0);
  find<HTMLAnchorElement>('nav a[data-view="board"]').click();
  expect(find<HTMLSelectElement>(".board-filters select").value).toBe("sample");
  expect(find<HTMLSelectElement>(".status-picker select").value).toBe("Verify");
});

test("ignores progress replies after a repository change, hide or disconnect", async () => {
  vi.useFakeTimers();
  rawPages = true;
  progressPath("#progress/sample");
  connect("alpha");
  const sample = progressStatus(progressRepo("sample"));
  progressCall("sample").respond(sample);
  (await progressPages("sample", [])).respond();
  await vi.advanceTimersByTimeAsync(0);
  button("Refresh progress").click();
  progressCall("sample").respond(sample);
  const late = await progressPages("sample", [row(25, "Previous repository", "Ready", 1, "sample")]);
  changeSelect(find(".progress-toolbar select"), "standby");
  expect(late.pending.init.signal?.aborted).toBe(true);
  const standby = progressStatus(progressRepo("standby"));
  const current = row(41, "Current repository", "Ready", 1, "standby");
  progressCall("standby").respond(standby);
  (await progressPages("standby", [current])).respond();
  await vi.advanceTimersByTimeAsync(0);
  late.respond();
  await vi.advanceTimersByTimeAsync(0);
  expect(find(".progress-view").textContent).toContain("Current repository");
  expect(find(".progress-view").textContent).not.toContain("Previous repository");

  button("Refresh progress").click();
  progressCall("standby").respond(standby);
  const hidden = await progressPages("standby", [row(42, "Hidden response", "Ready", 1, "standby")]);
  const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
  document.dispatchEvent(new Event("visibilitychange"));
  expect(hidden.pending.init.signal?.aborted).toBe(true);
  const count = calls.length;
  hidden.respond();
  await vi.advanceTimersByTimeAsync(60_000);
  expect(calls).toHaveLength(count);
  expect(find(".progress-view").textContent).toContain("Current repository");
  visibility.mockReturnValue("visible");
  document.dispatchEvent(new Event("visibilitychange"));

  const lost = progressCall("standby");
  lost.lose();
  await vi.advanceTimersByTimeAsync(0);
  expect(find('.progress-view [role="alert"]').textContent).toContain("Showing the last observation.");
  button("Refresh progress").click();
  progressCall("standby").respond(standby);
  const offline = await progressPages("standby", [row(43, "Offline response", "Ready", 1, "standby")]);
  const online = vi.spyOn(navigator, "onLine", "get").mockReturnValue(false);
  window.dispatchEvent(new Event("offline"));
  expect(offline.pending.init.signal?.aborted).toBe(true);
  offline.respond();
  await vi.advanceTimersByTimeAsync(0);
  expect(find('.progress-view [role="alert"]').textContent).toContain("Connection is offline.");
  expect(find(".progress-view").textContent).toContain("Current repository");
  online.mockReturnValue(true);
  window.dispatchEvent(new Event("online"));

  progressCall("standby").respond(standby);
  const disconnected = await progressPages("standby", [row(44, "Disconnected response", "Ready", 1, "standby")]);
  button("Change connection").click();
  expect(disconnected.pending.init.signal?.aborted).toBe(true);
  connect("beta");
  const beta = progressStatus(progressRepo("standby"), {}, "beta");
  progressCall("standby", "beta").respond(beta);
  (await progressPages("standby", [], 0, "beta")).respond();
  disconnected.respond();
  await vi.advanceTimersByTimeAsync(0);
  expect(find(".progress-view .identity").textContent).toBe("Identity beta");
  expect(find(".progress-view").textContent).not.toContain("Disconnected response");
});

test("opens Progress for the selected repository and preserves its scope", async () => {
  await openRepositories();
  changeSelect(find(".repo-picker-narrow select"), "standby");
  const pending = lastRepoCall("repo.settings.get", { identity: "alpha", repo: "standby" });
  find<HTMLAnchorElement>('.repo-panel-heading a[href="#progress/standby"]').click();
  expect(pending.init.signal?.aborted).toBe(true);
  const standby = progressStatus(progressRepo("standby", { queue: "local_file" }));
  progressCall("standby").respond({ ...standby, repos: [...standby.repos].reverse() });
  await settle();
  expect(find("h1").textContent).toBe("Progress");
  expect(document.activeElement).toBe(find("h1"));
  expect(find<HTMLSelectElement>(".progress-toolbar select").value).toBe("standby");
  expect(progressFact("Attention").textContent).toBe("Unavailable");
  expect(calls.at(-1)?.body.method).toBe("status.overview");
});

function notificationCalls(identity = "alpha") {
  const last = (method: "notify.telegram.health" | "notify.channel.status") =>
    call(calls.map(({ body }) => body.method).lastIndexOf(method), method, { identity });
  return { telegram: last("notify.telegram.health"), outbound: last("notify.channel.status") };
}

function worker(state: TelegramHealth["state"], fields: Partial<TelegramHealth> = {}): TelegramHealth {
  return { state, daemon_started_ms: USAGE_NOW - DAY_MS, reply_successes: 0, reply_failures: 0, rate_limits: 0, ...fields };
}

function channel(name: string, fields: Partial<ChannelStatus> = {}): ChannelStatus {
  return { name, kind: "telegram", secret_present: true, pending: 0, sent: 0, dropped: 0, ...fields };
}

function notificationFact(section: string, name: string) {
  const term = [...host.querySelectorAll(`[aria-labelledby="notifications-${section}"] dt`)]
    .find((term) => term.textContent === name);
  expect(term, name).toBeDefined();
  return term!.nextElementSibling!;
}

async function showNotifications(health: TelegramHealth, channels: ChannelStatus[]) {
  const pending = notificationCalls();
  pending.telegram.respond(health);
  pending.outbound.respond({ identity: "alpha", channels });
  await settle();
}

test("reports Telegram poll and reply health independently of outbound delivery", async () => {
  progressPath("#notifications?identity=ignored");
  resizeBoard(false);
  connect("alpha");
  expect(window.location.hash).toBe("#notifications");
  expect(find('nav a[aria-current="page"]').textContent).toBe("Notifications");
  expect(find(".notifications-view [role=status]").textContent).toContain("Loading");
  await showNotifications(worker("disabled"), []);
  expect(find("#notifications-telegram + .read-updated time")).toBeDefined();
  expect(find('[aria-labelledby="notifications-telegram"] [role=status]').textContent).toContain("Disabled");
  expect(find('[aria-labelledby="notifications-outbound"] [role=status]').textContent)
    .toContain("No outbound channels configured");

  const refresh = () => button("Refresh notifications").click();
  const telegramState = () => find('[aria-labelledby="notifications-telegram"] [role=status]').textContent;
  const outbound = () => find('[aria-labelledby="notifications-outbound"]');
  refresh();
  await showNotifications(worker("starting"), [channel("new-channel"), channel("missing-key", { secret_present: false })]);
  expect(telegramState()).toContain("Awaiting first poll");
  expect(outbound().textContent).toContain("new-channel · Awaiting first event");
  expect(outbound().textContent).toContain("missing-key · Blocked · Missing credential");

  refresh();
  await showNotifications(worker("unavailable", { last_error: "startup" }), []);
  expect(telegramState()).toContain("Blocked");
  expect(notificationFact("telegram", "Most recent error").textContent).toContain("The worker could not start");

  refresh();
  await showNotifications(worker("healthy", { last_poll_ok_ms: USAGE_NOW }), [channel("new-channel")]);
  expect(telegramState()).toBe("Polling healthy");
  expect(notificationFact("telegram", "Last successful poll").querySelector("time")?.dateTime)
    .toBe(new Date(USAGE_NOW).toISOString());
  expect(notificationFact("telegram", "Last successful reply").textContent).toBe("Awaiting first reply");
  expect(notificationFact("outbound", "Pending notices").textContent).toBe("0");

  refresh();
  await showNotifications(worker("healthy", {
    last_poll_ok_ms: USAGE_NOW, reply_failures: 1, last_error: "rejected",
  }), [channel("idle-delivery", { sent: 8, dropped: 3 })]);
  expect(telegramState()).toContain("Reply failures observed");
  expect(notificationFact("telegram", "Last successful reply").textContent).toBe("None observed");
  expect(notificationFact("telegram", "Successful reply attempts").textContent).toBe("0");
  expect(notificationFact("telegram", "Failed reply attempts").textContent).toBe("1");
  expect(notificationFact("outbound", "Dropped notices").textContent).toBe("3");
  expect(outbound().textContent).toContain("idle-delivery · Idle");

  const retrying = channel("retry-delivery", {
    sent: 8, dropped: 3, pending: 6, last_failure: "rate_limited",
    next_retry_at_ms: USAGE_NOW + 12_000, oldest_pending_age_ms: 27_000,
  });
  const backoff = { last_poll_ok_ms: USAGE_NOW, last_reply_ok_ms: USAGE_NOW - 1, reply_successes: 2, reply_failures: 1 };
  refresh();
  await showNotifications(worker("backoff", { ...backoff, rate_limits: 4, last_error: "rate_limited" }),
    [retrying, channel("waiting", { pending: 1, dropped: 2, last_failure: "private-fixture-error" })]);
  expect(telegramState()).toContain("Retrying");
  expect(notificationFact("telegram", "Rate limits").textContent).toBe("4");
  expect(notificationFact("telegram", "Most recent error").textContent).toContain("Telegram requested a delay");
  expect(notificationFact("outbound", "Pending notices").textContent).toBe("7");
  expect(notificationFact("outbound", "Dropped notices").textContent).toBe("5");
  expect(outbound().textContent).toContain("retry-delivery · Retrying");
  expect(outbound().textContent).toContain("The destination rate-limited delivery.");
  expect(outbound().textContent).not.toContain("private-fixture-error");
  const summary = find<HTMLElement>(".notification-channel summary");
  summary.focus();
  expect(document.activeElement).toBe(summary);
  summary.click();
  expect(summary.closest("details")?.open).toBe(true);
  expect(notificationFact("outbound", "Next retry").querySelector("time")?.dateTime)
    .toBe(new Date(USAGE_NOW + 12_000).toISOString());

  refresh();
  await showNotifications(worker("backoff", { ...backoff, rate_limits: 4, last_error: "conflict" }), [retrying]);
  expect(telegramState()).toContain("Blocked · Polling conflict");
  expect(notificationFact("telegram", "Most recent error").textContent).toContain("Another poller or a webhook");
  expect(notificationFact("telegram", "Last successful reply").querySelector("time")?.dateTime)
    .toBe(new Date(USAGE_NOW - 1).toISOString());
  expect(notificationFact("telegram", "Successful reply attempts").textContent).toBe("2");
  expect(document.activeElement).toBe(summary);
  expect(summary.closest("details")?.open).toBe(true);
  expect(button("Refresh notifications").parentElement?.querySelectorAll("button")).toHaveLength(2);
  expect(sessions).toHaveLength(0);
});

test("keeps notification observations scoped across routes and connections", async () => {
  progressPath("#notifications");
  connect("alpha");
  const switched = notificationCalls();
  find<HTMLAnchorElement>('.dashboard-nav a[href="#progress"]').click();
  expect(switched.telegram.init.signal?.aborted).toBe(true);
  expect(switched.outbound.init.signal?.aborted).toBe(true);
  const nav = find<HTMLAnchorElement>('.dashboard-nav a[href="#notifications"]');
  nav.focus();
  nav.click();
  await showNotifications(worker("healthy", { last_poll_ok_ms: USAGE_NOW }), [channel("current-channel")]);
  expect(document.activeElement).toBe(find("h1"));
  switched.telegram.respond(worker("backoff", { last_error: "conflict" }));
  switched.outbound.respond({ identity: "alpha", channels: [channel("hidden-route-channel")] });
  await settle();
  expect(find(".notifications-view").textContent).toContain("current-channel");
  expect(find(".notifications-view").textContent).not.toMatch(/hidden-route-channel|Polling conflict/);

  button("Refresh notifications").click();
  const failed = notificationCalls();
  failed.telegram.respond(worker("healthy", { last_poll_ok_ms: USAGE_NOW }));
  failed.outbound.fail(503);
  await settle();
  expect(find('.notifications-view [role=alert]').textContent).toContain("Could not read outbound notifications");
  expect(find('[aria-labelledby="notifications-outbound"] .read-updated').textContent).toContain("Stale");
  expect(find('[aria-labelledby="notifications-telegram"] .read-updated').textContent).not.toContain("Stale");
  expect(find(".notifications-view").textContent).toContain("current-channel");

  button("Refresh notifications").click();
  const disconnected = notificationCalls();
  button("Change connection").click();
  expect(disconnected.telegram.init.signal?.aborted).toBe(true);
  expect(disconnected.outbound.init.signal?.aborted).toBe(true);
  expect(host.querySelector(".notifications-view")).toBeNull();
  connect("beta");
  const beta = notificationCalls("beta");
  beta.telegram.respond(worker("disabled"));
  beta.outbound.respond({ identity: "alpha", channels: [channel("previous-identity-channel")] });
  disconnected.telegram.respond(worker("backoff", { last_error: "conflict" }));
  disconnected.outbound.respond({ identity: "alpha", channels: [channel("disconnected-channel")] });
  await settle();
  expect(find(".notifications-view .identity").textContent).toBe("Identity beta");
  expect(find(".notifications-view").textContent).not.toMatch(/current-channel|previous-identity-channel|disconnected-channel|Polling conflict/);
  expect(find('.notifications-view [role=alert]').textContent)
    .toContain("The daemon returned outbound notifications for a different identity.");
  button("Refresh notifications").click();
  notificationCalls("beta").outbound.fail(401);
  await settle();
  expect(host.querySelector(".notifications-view")).toBeNull();
  expect(find('[role=alert]').textContent).toContain("token");
});

test("uses the observed Progress repository for notification context and settings", async () => {
  progressPath("#progress/standby");
  connect("alpha");
  const observed = progressStatus(progressRepo("standby", { queue: "local_file", state: "working" }));
  progressCall("standby").respond(observed);
  await settle();
  find<HTMLAnchorElement>('.dashboard-nav a[href="#notifications"]').click();
  await showNotifications(worker("disabled"), []);
  expect(notificationFact("repository", "Last state from Progress").textContent).toBe("standby · Working");
  expect(notificationFact("repository", "Observed on").querySelector("time")?.dateTime)
    .toBe(new Date(observed.now_ms).toISOString());
  expect(find<HTMLAnchorElement>('[aria-labelledby="notifications-repository"] a[href^="#progress"]').hash)
    .toBe("#progress/standby");
  find<HTMLAnchorElement>('.notifications-view a[href="#repositories"]').click();
  call(calls.length - 1, "status.overview", { identity: "alpha" })
    .respond({ ...USAGE_STATUS, repos: [progressRepo("sample"), progressRepo("standby")] });
  await settle();
  lastRepoCall("repo.settings.get", { identity: "alpha", repo: "standby" }).respond(repoSettings("standby"));
  await settle();
  expect(find("#repository-heading").textContent).toBe("standby");
  find<HTMLAnchorElement>('.dashboard-nav a[href="#notifications"]').click();
  button("Change connection").click();
  connect("beta");
  expect(find(".notifications-view").textContent).not.toContain("standby");
  expect(host.querySelector('.dashboard-nav a[href="#progress/standby"]')).toBeNull();
});

test("previews only the selected repository and event on the narrow layout", async () => {
  resizeBoard(false);
  progressPath("#notifications");
  connect("alpha");
  const methods = () => calls.map(({ body }) => body.method);
  const overview = progressStatus(progressRepo("sample"));
  call(methods().lastIndexOf("status.overview"), "status.overview", { identity: "alpha" }).respond(overview);
  await showNotifications(worker("disabled"), []);

  const routing = () => find('[aria-labelledby="notifications-routing"]');
  const previewCall = (repo: string, event: string) => call(methods().lastIndexOf("notify.routing.preview"),
    "notify.routing.preview", { identity: "alpha", repo, event });
  expect(methods()).not.toContain("notify.routing.preview");
  changeSelect(routing().querySelector("select")!, "needs_you");
  const first = previewCall("sample", "needs_you");
  changeSelect(find(".notification-filters label:first-child select"), "standby");
  expect(first.init.signal?.aborted).toBe(true);
  const waiting = previewCall("standby", "needs_you");
  changeSelect(routing().querySelector("select")!, "repo_batch_result");
  expect(waiting.init.signal?.aborted).toBe(true);
  previewCall("standby", "repo_batch_result").respond({
    identity: "alpha", repo: "standby", event: "repo_batch_result", channels: [
      { name: "batch-webhook", kind: "webhook", state: "eligible", hold: "service_backoff" },
      { name: "attention", kind: "telegram", state: "not_subscribed", hold: null },
      { name: "missing-key", kind: "webhook", state: "missing_credential", hold: null },
    ],
  });
  first.respond({ identity: "alpha", repo: "sample", event: "needs_you",
    channels: [{ name: "previous-repository", kind: "telegram", state: "eligible", hold: null }] });
  waiting.respond({ identity: "alpha", repo: "standby", event: "needs_you",
    channels: [{ name: "previous-event", kind: "telegram", state: "eligible", hold: null }] });
  await settle();
  expect(routing().textContent).toContain("batch-webhook");
  expect(routing().textContent).toContain("Destination requested a delay");
  expect(routing().textContent).toContain("Disabled");
  expect(routing().textContent).toContain("Missing credential");
  expect(routing().textContent).not.toMatch(/previous-repository|previous-event/);
  expect(find<HTMLAnchorElement>('[aria-labelledby="notifications-repository"] a[href^="#progress"]').hash)
    .toBe("#progress/standby");
});

test("shows bounded delivery evidence and clears it when the notification scope changes", async () => {
  resizeBoard(false);
  progressPath("#notifications");
  connect("alpha");
  const last = (method: "status.overview" | "notify.history") =>
    calls.map(({ body }) => body.method).lastIndexOf(method);
  const historyCall = (repo: string) => call(last("notify.history"), "notify.history", { identity: "alpha", repo });
  const overview = progressStatus(progressRepo("sample"));
  call(last("status.overview"), "status.overview", { identity: "alpha" }).respond(overview);
  await showNotifications(worker("disabled"), []);

  const sha = "a".repeat(40);
  const entries: NotificationHistoryEntry[] = [
    { event: "repo_batch_result", at_ms: USAGE_NOW, outcome: "sent", reference: { type: "commit", sha } },
    { event: "needs_you", at_ms: USAGE_NOW - 1, outcome: "pending", retry_at_ms: USAGE_NOW + 1000,
      reference: { type: "card", card: "25" } },
    { event: "repo_paused", at_ms: USAGE_NOW - 2, outcome: "suppressed" },
    ...Array.from({ length: NOTIFICATION_HISTORY_LIMIT - 3 }, (_, index): NotificationHistoryEntry => ({
      event: "ready_drained", at_ms: USAGE_NOW - 3 - index, outcome: "pending",
    })),
  ];
  const sample = { identity: "alpha", repo: "sample", entries };
  const deliveries = () => find('[aria-labelledby="notifications-history"]');
  historyCall("sample").respond(sample);
  await settle();
  const rows = deliveries().querySelectorAll("ol li");
  expect(rows).toHaveLength(NOTIFICATION_HISTORY_LIMIT);
  expect(rows[0].textContent).toContain("Full batch outcome · Sent");
  expect(rows[0].textContent).toContain(sha);
  expect(rows[0].querySelector("time")?.dateTime).toBe(new Date(USAGE_NOW).toISOString());
  expect(rows[1].textContent).toContain("Needs you · Pending");
  expect(rows[1].textContent).toContain("Card #25");
  expect(rows[1].textContent).toContain("Retry from");
  expect(rows[1].querySelectorAll("time")[1].dateTime).toBe(new Date(USAGE_NOW + 1000).toISOString());
  expect(rows[2].textContent).toContain("Repository paused · Suppressed");
  expect(find('[aria-labelledby="notifications-routing"]').textContent).not.toContain(sha);

  button("Refresh notifications").click();
  const previous = historyCall("sample");
  changeSelect(find(".notification-filters select"), "standby");
  expect(previous.init.signal?.aborted).toBe(true);
  expect(deliveries().textContent).toContain("Loading delivery history");
  expect(deliveries().querySelector("ol")).toBeNull();
  historyCall("standby").respond({ identity: "alpha", repo: "standby", entries: [] });
  previous.respond(sample);
  await settle();
  expect(deliveries().textContent).toContain("No retained delivery history for this repository.");
  expect(deliveries().textContent).not.toContain(sha);

  button("Refresh notifications").click();
  historyCall("standby").respond({ ...sample, repo: "standby", entries: [...entries, entries[0]] });
  await settle();
  expect(deliveries().querySelector('[role="alert"]')?.textContent).toContain("Could not read notification history");
  expect(deliveries().querySelector("ol")).toBeNull();

  button("Refresh notifications").click();
  const hidden = historyCall("standby");
  find<HTMLAnchorElement>('.dashboard-nav a[href="#progress"]').click();
  expect(hidden.init.signal?.aborted).toBe(true);
  hidden.respond({ ...sample, repo: "standby" });
  await settle();
  expect(host.querySelector('[aria-labelledby="notifications-history"]')).toBeNull();
});
