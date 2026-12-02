import { render } from "solid-js/web";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { BoardApp } from "../src/board";
import type { UsageMethod } from "../src/rpc";
import type { BoardRpc, CardDetail, CardListRow, LintFinding, Overview, Pace, Reflect, TokensByModel } from "../src/wire";

type Method = Exclude<keyof BoardRpc, "hello">;
type RequestBody = {
  [Name in Method]: { jsonrpc: string; id: number; method: Name; params: BoardRpc[Name]["params"] };
}[Method];

interface Call {
  url: RequestInfo | URL;
  init: RequestInit;
  body: RequestBody;
  respond: (result: BoardRpc[Method]["result"]) => void;
  refuse: (code: number, data: LintFinding[]) => void;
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

// jsdom reflects the open attribute but leaves the native modal methods unimplemented.
HTMLDialogElement.prototype.showModal = function () { this.open = true; };
HTMLDialogElement.prototype.close = function () { this.open = false; };

beforeEach(() => {
  calls = [];
  sessions = [];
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
      calls.push({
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

function call<Name extends Method>(index: number, method: Name, params: BoardRpc[Name]["params"]): Call {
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

test("focuses and contains the keyboard in a clean creation dialog", async () => {
  connect("alpha");
  call(0, "card.list", { identity: "alpha" }).respond([]);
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
  call(0, "card.list", { identity: "alpha" }).respond([]);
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
  call(0, "card.list", { identity: "alpha" }).respond([]);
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
  call(2, "card.list", { identity: "alpha" }).respond([original]);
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
  call(5, "card.list", { identity: "alpha" }).respond([edited]);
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
  connect("alpha");
  call(0, "card.list", { identity: "alpha" }).respond([original]);
  await settle();
  find<HTMLButtonElement>(".card").click();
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
  expect(columnCards("Backlog")).toEqual(["#12 Draft card"]);
  expect(columnCards("Ready")).toEqual([]);
  expect(calls).toHaveLength(3);

  button("Move to Ready").click();
  expect(calls).toHaveLength(3);
  button("Confirm move to Ready").click();
  call(3, "card.move", { identity: "alpha", card: 12, column: "Ready" })
    .respond({ card: 12, warnings: [{ severity: "warning", message: "Review the reference" }] });
  await settle();
  const ready = { ...original, column: "Ready" };
  call(4, "card.list", { identity: "alpha" }).respond([ready]);
  call(5, "card.show", { identity: "alpha", card: 12 }).respond(detail(ready, "Contract"));
  await settle();
  expect(find(".write-feedback[role=status]").textContent).toContain("warning Review the reference");
  expect(columnCards("Ready")).toEqual(["#12 Draft card"]);

  button("Move to Backlog").click();
  call(6, "card.move", { identity: "alpha", card: 12, column: "Backlog" })
    .respond({ card: 12, warnings: [] });
  await settle();
  call(7, "card.list", { identity: "alpha" }).respond([original]);
  call(8, "card.show", { identity: "alpha", card: 12 }).respond(detail(original, "Contract"));
  await settle();
  expect(columnCards("Backlog")).toEqual(["#12 Draft card"]);
});

test("reuses the same creation key after a lost response only on explicit retry", async () => {
  vi.useFakeTimers();
  connect("alpha");
  call(0, "card.list", { identity: "alpha" }).respond([]);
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
  call(2, "card.list", { identity: "alpha" })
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
  call(0, "card.list", { identity: "alpha" }).respond([]);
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
  call(4, "card.list", { identity: "alpha" }).respond([row(12, "Synthetic draft", "Backlog", 1)]);
  await settle();
  expect(columnCards("Backlog")).toEqual(["#12 Synthetic draft"]);
});

test("preserves an edit through validation, an in-flight save and a refused write", async () => {
  const original = row(12, "Original title", "Backlog", 1);
  connect("alpha");
  call(0, "card.list", { identity: "alpha" }).respond([original]);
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
    "3", "0", "0", "1", "0", "1",
  ]);
  expect(columns[2].querySelector(".column-empty")?.textContent).toBe("No cards");
});

function orderButton(card: number, label: "Move up" | "Move down") {
  const position = label === "Move up" ? "first-child" : "last-child";
  const control = find<HTMLButtonElement>(`[aria-label="Order C-${card}"] button:${position}`);
  expect(control.textContent).toBe(label);
  return control;
}

function columnCards(column: string) {
  return Array.from(host.querySelectorAll(`[aria-labelledby="column-${column.toLowerCase()}"] .card-heading`),
    (card) => card.textContent);
}

test.each(["Backlog", "Ready"] as const)("reorders %s with keyboard controls and the nearest visible card", async (column) => {
  const first = row(1, "Visible first", column, 1);
  const hidden = row(2, "Hidden draft", column, 2);
  const last = row(3, "Visible last", column, 3);
  connect("alpha");
  call(0, "card.list", { identity: "alpha" }).respond([first, hidden, last]);
  await settle();
  resizeBoard(false);
  const status = find<HTMLSelectElement>(".status-picker select");
  status.value = column;
  status.dispatchEvent(new Event("change", { bubbles: true }));
  const search = find<HTMLInputElement>("input[type=search]");
  search.value = "visible";
  search.dispatchEvent(new Event("input", { bubbles: true }));
  expect(columnCards(column)).toEqual(["#1 Visible first", "#3 Visible last"]);

  const moveDown = orderButton(1, "Move down");
  moveDown.focus();
  expect(document.activeElement).toBe(moveDown);
  // jsdom needs the native button's activation click delivered explicitly.
  moveDown.click();
  expect(sessions).toHaveLength(1);
  sessions[0].respond();
  await settle();
  call(1, "card.rank", {
    identity: "alpha", card: 1, guard: { column, anchor: 3, position: "after" },
  }).respond({ card: 1 });
  await settle();
  expect(moveDown.getAttribute("aria-disabled")).toBe("true");
  expect(columnCards(column)).toEqual(["#1 Visible first", "#3 Visible last"]);
  call(2, "card.list", { identity: "alpha" }).respond([{ ...hidden, rank: 1 }, { ...last, rank: 2 }, { ...first, rank: 3 }]);
  await settle();
  expect(columnCards(column)).toEqual(["#3 Visible last", "#1 Visible first"]);
  expect(document.activeElement).toBe(orderButton(1, "Move down"));
  expect(find(".write-feedback").textContent).toBe(`Moved C-1 in ${column}.`);

  orderButton(1, "Move up").click();
  call(3, "card.rank", {
    identity: "alpha", card: 1, guard: { column, anchor: 3, position: "before" },
  }).respond({ card: 1 });
  await settle();
  call(4, "card.list", { identity: "alpha" }).respond([{ ...hidden, rank: 1 }, { ...first, rank: 2 }, last]);
  await settle();
  expect(columnCards(column)).toEqual(["#1 Visible first", "#3 Visible last"]);

  search.value = "C-1";
  search.dispatchEvent(new Event("input", { bubbles: true }));
  expect(find(".order-hint").textContent).toContain("Show more cards");
  const unavailable = orderButton(1, "Move down");
  expect(unavailable.getAttribute("aria-disabled")).toBe("true");
  unavailable.click();
  expect(calls).toHaveLength(5);
});

test.each(["conflict", "lost response"] as const)("refreshes order after a %s without replay", async (failure) => {
  vi.useFakeTimers();
  const first = row(1, "First draft", "Backlog", 1);
  const last = row(2, "Second draft", "Backlog", 2);
  connect("alpha");
  call(0, "card.list", { identity: "alpha" }).respond([first, last]);
  await vi.advanceTimersByTimeAsync(0);
  const moveDown = orderButton(1, "Move down");
  moveDown.focus();
  moveDown.click();
  sessions[0].respond();
  await vi.advanceTimersByTimeAsync(0);
  const request = call(1, "card.rank", {
    identity: "alpha", card: 1, guard: { column: "Backlog", anchor: 2, position: "after" },
  });
  if (failure === "conflict") request.refuse(-32007, []);
  else request.lose();
  await vi.advanceTimersByTimeAsync(0);
  expect(find(".write-feedback[role='alert']").textContent).toContain(
    failure === "conflict" ? "The card or anchor changed columns" : "The write outcome is unknown.",
  );
  moveDown.click();
  expect(calls).toHaveLength(3);
  expect(columnCards("Backlog")).toEqual(["#1 First draft", "#2 Second draft"]);
  call(2, "card.list", { identity: "alpha" }).respond(
    failure === "conflict" ? [first, { ...last, column: "Ready" }] : [{ ...last, rank: 1 }, { ...first, rank: 2 }],
  );
  await vi.advanceTimersByTimeAsync(30_000);
  expect(calls.filter(({ body }) => body.method === "card.rank")).toHaveLength(1);
  expect(document.activeElement).toBe(moveDown);
  expect(columnCards("Backlog")).toEqual(
    failure === "conflict" ? ["#1 First draft"] : ["#2 Second draft", "#1 First draft"],
  );
});

test.each(["Backlog", "Ready"] as const)("drops cards only within %s", async (column) => {
  const otherColumn = column === "Backlog" ? "Ready" : "Backlog";
  const first = row(1, "First draft", column, 1);
  const last = row(2, "Second draft", column, 2);
  const other = row(3, "Separate card", otherColumn, 3);
  connect("alpha");
  call(0, "card.list", { identity: "alpha" }).respond([first, last, other]);
  await settle();
  const start = () => button("#2 Second draft").dispatchEvent(new MouseEvent("dragstart", { bubbles: true }));
  const drop = (target: HTMLButtonElement, clientY = -1) =>
    target.dispatchEvent(new MouseEvent("drop", { bubbles: true, cancelable: true, clientY }));
  start();
  drop(button("#3 Separate card"));
  expect(sessions).toHaveLength(0);
  const target = button("#1 First draft");
  start();
  drop(target, 1);
  expect(sessions).toHaveLength(0);
  start();
  target.dispatchEvent(new MouseEvent("dragover", { bubbles: true, cancelable: true, clientY: -1 }));
  expect(target.closest("li")?.classList.contains("drop-before")).toBe(true);
  drop(target);
  sessions[0].respond();
  await settle();
  call(1, "card.rank", {
    identity: "alpha", card: 2, guard: { column, anchor: 1, position: "before" },
  }).respond({ card: 2 });
  await settle();
  call(2, "card.list", { identity: "alpha" }).respond([{ ...last, rank: 1 }, { ...first, rank: 2 }, other]);
  await settle();
  expect(columnCards(column)).toEqual(["#2 Second draft", "#1 First draft"]);
  expect(columnCards(otherColumn)).toEqual(["#3 Separate card"]);
});

test("shows the dashboard column order on desktop and in the status picker", async () => {
  const states = [
    ["Backlog", "Backlog"], ["Ready", "Ready"], ["Needs you", "Attention"],
    ["In progress", "Running"], ["Verify", "Verify"], ["Done", "Done"],
  ];
  const labels = states.map(([, label]) => label);
  connect("alpha");
  call(0, "card.list", { identity: "alpha" }).respond(
    states.map(([state], index) => row(index + 1, `Sample ${state}`, state, 1)),
  );
  await settle();

  const visibleColumns = () => Array.from(host.querySelectorAll(".column:not([hidden]) h2"),
    (heading) => heading.textContent);
  const status = find<HTMLSelectElement>(".status-picker select");
  expect(visibleColumns()).toEqual(labels);
  expect(status.closest("[hidden]")).not.toBeNull();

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
  expect(document.activeElement).toBe(find("#column-needs-you"));
  expect(visibleColumns()).toEqual(labels);
  resizeBoard(false);
  expect(status.value).toBe("Needs you");
  expect(visibleColumns()).toEqual(["Attention"]);
  expect(calls).toHaveLength(1);
});

test("names the refresh icon and retains the active filters on refresh and retry", async () => {
  resizeBoard(false);
  const title = "Review a long synthetic title with details that wrap across several lines";
  const card = { ...row(12, title, "In progress", 1, "sample"), labels: ["frontend", "ready for review"] };
  const excluded = row(13, "Draft notes", "In progress", 2, "sample");
  connect("alpha");
  call(0, "card.list", { identity: "alpha" }).respond([card, excluded]);
  await settle();

  const repo = find<HTMLSelectElement>(".toolbar select");
  repo.value = "sample";
  repo.dispatchEvent(new Event("change", { bubbles: true }));
  const params = { identity: "alpha", repo: "sample" };
  call(1, "card.list", params).respond([card, excluded]);
  await settle();

  const search = find<HTMLInputElement>("input[type=search]");
  search.value = "Review";
  search.dispatchEvent(new Event("input", { bubbles: true }));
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
  call(2, "card.list", params).fail(503);
  await settle();
  expect(find(".read-error [role=alert]").textContent).toContain("Showing stale data.");
  button("Retry").click();
  call(3, "card.list", params).respond([card, excluded]);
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
  call(0, "card.list", { identity: "alpha" }).respond([original]);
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
  call(3, "card.list", { identity: "alpha" }).respond([moved]);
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

test("searches imported cards locally by title or exact ID in board order", async () => {
  const ranked = [
    row(47, "Draft outline", "Verify", 2, "sample"),
    row(12, "Review outline", "Verify", 5, "sample"),
    row(123, "Publish outline", "Verify", 5, "sample"),
  ];
  const otherStatus = row(48, "Sketch outline", "Backlog", 1, "sample");
  const otherRepo = row(49, "Translate outline", "Verify", 1, "other");
  const imported = Array.from({ length: 480 }, (_, index) =>
    row(index + 200, `Imported card ${index + 1}`, "Verify", index + 6, "sample"));
  const url = location.href;
  const searchFor = (value: string) => {
    search.value = value;
    search.dispatchEvent(new Event("input", { bubbles: true }));
  };
  const shownCards = () => Array.from(host.querySelectorAll(".column:not([hidden]) .card-heading"),
    (card) => card.textContent);

  connect("alpha");
  call(0, "card.list", { identity: "alpha" }).respond([otherStatus, otherRepo, ...ranked, ...imported]);
  await settle();
  const search = find<HTMLInputElement>("input[type=search]");
  expect(search.labels?.[0]?.textContent).toContain("Search cards");
  search.focus();
  searchFor("  OuTLiNe  ");
  expect(shownCards()).toEqual([
    "#48 Sketch outline", "#49 Translate outline", "#47 Draft outline", "#12 Review outline", "#123 Publish outline",
  ]);
  expect(document.activeElement).toBe(search);
  expect(calls).toHaveLength(1);

  const repo = find<HTMLSelectElement>(".toolbar select");
  repo.value = "sample";
  repo.dispatchEvent(new Event("change", { bubbles: true }));
  call(1, "card.list", { identity: "alpha", repo: "sample" }).respond([otherStatus, ...ranked, ...imported]);
  await settle();
  resizeBoard(false);
  const status = find<HTMLSelectElement>(".status-picker select");
  expect(shownCards()).toEqual(["#48 Sketch outline"]);
  status.value = "Verify";
  status.dispatchEvent(new Event("change", { bubbles: true }));
  expect(shownCards()).toEqual(["#47 Draft outline", "#12 Review outline", "#123 Publish outline"]);
  expect(find(".shown-count").textContent).toBe("Showing 3 of 483 cards");
  expect(Array.from(status.options).find((option) => option.value === "Verify")?.textContent).toBe("Verify (3)");

  searchFor("c-12");
  expect(shownCards()).toEqual(["#12 Review outline"]);
  searchFor("12");
  expect(shownCards()).toEqual(["#12 Review outline"]);
  searchFor("C-123");
  expect(shownCards()).toEqual(["#123 Publish outline"]);
  searchFor("C-9999");
  expect(shownCards()).toEqual([]);
  expect(find(".shown-count").textContent).toBe("Showing 0 of 483 cards");
  button("Clear search").click();
  expect(document.activeElement).toBe(search);
  expect(search.value).toBe("");
  expect(repo.value).toBe("sample");
  expect(status.value).toBe("Verify");
  expect(shownCards()).toHaveLength(483);
  expect(calls).toHaveLength(2);

  status.value = "Done";
  status.dispatchEvent(new Event("change", { bubbles: true }));
  expect(shownCards()).toEqual([]);
  button("Reset filters").click();
  call(2, "card.list", { identity: "alpha" }).respond([otherStatus, otherRepo, ...ranked, ...imported]);
  await settle();
  expect(repo.value).toBe("");
  expect(status.value).toBe("Backlog");
  expect(shownCards()).toEqual(["#48 Sketch outline"]);
  expect(document.activeElement).toBe(search);
  expect(location.href).toBe(url);
});

test("opens a dependency outside the current filter", async () => {
  resizeBoard(false);
  const blocked = row(12, "Blocked outline", "Verify", 1, "sample");
  const dependency = row(123, "Prepare notes", "Ready", 1, "other");
  connect("alpha");
  call(0, "card.list", { identity: "alpha" }).respond([dependency, blocked]);
  await settle();
  const repo = find<HTMLSelectElement>(".toolbar select");
  repo.value = "sample";
  repo.dispatchEvent(new Event("change", { bubbles: true }));
  call(1, "card.list", { identity: "alpha", repo: "sample" }).respond([blocked]);
  await settle();
  const status = find<HTMLSelectElement>(".status-picker select");
  status.value = "Verify";
  status.dispatchEvent(new Event("change", { bubbles: true }));
  const search = find<HTMLInputElement>("input[type=search]");
  search.value = "blocked";
  search.dispatchEvent(new Event("input", { bubbles: true }));
  const cardButton = button("#12 Blocked outline");
  cardButton.focus();
  cardButton.click();
  call(2, "card.show", { identity: "alpha", card: 12 }).respond({
    ...detail(blocked, "A blocked card."), blocked_by: [123],
  });
  await settle();

  const dependencyButton = button("#123 Prepare notes · Ready");
  button("Edit card").click();
  const body = input(".editor textarea", "Still editing the blocked card");
  body.focus();
  dependencyButton.click();
  expect(location.hash).toBe("#card-12");
  expect(calls).toHaveLength(3);
  button("Keep editing").click();
  expect(document.activeElement).toBe(body);
  expect(body.value).toBe("Still editing the blocked card");
  dependencyButton.focus();
  dependencyButton.click();
  button("Discard changes").click();
  expect(document.activeElement).toBe(find("#card-dialog-heading"));
  expect(find("#card-dialog-heading").textContent?.trim()).toBe("#123");
  expect(location.hash).toBe("#card-123");
  call(3, "card.show", { identity: "alpha", card: 123 }).respond(detail(dependency, "A prerequisite."));
  await settle();
  expect(find(".preview:not([hidden]) .card-meta").textContent).toBe("other · Ready");

  button("Edit card").click();
  input(".editor input", "Unsaved dependency title");
  button("Back to previous card").click();
  expect(location.hash).toBe("#card-123");
  button("Discard changes").click();
  await settle();
  expect(find("#card-dialog-heading").textContent).toContain("#12 Blocked outline");
  expect(location.hash).toBe("#card-12");
  expect(document.activeElement).toBe(dependencyButton);
  button("Close").click();
  await settle();
  expect(document.activeElement).toBe(cardButton);
  expect(repo.value).toBe("sample");
  expect(status.value).toBe("Verify");
  expect(search.value).toBe("blocked");
  expect(host.querySelectorAll(".column:not([hidden]) .card")).toHaveLength(1);
  expect(calls.filter(({ body }) => body.method === "card.list")).toHaveLength(2);
  expect(location.hash).toBe("#board");
});

test("opens unlisted dependencies and reports missing and archived cards", async () => {
  const blocked = row(12, "Blocked outline", "Backlog", 1);
  const archived = row(21, "Prior notes", "Done", 1);
  connect("alpha");
  call(0, "card.list", { identity: "alpha" }).respond([blocked]);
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
  call(0, "card.list", { identity: "alpha" }).respond([original]);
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
  call(2, "card.list", { identity: "alpha" }).respond([refreshed]);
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
  call(0, "card.list", { identity: "alpha" }).respond([old]);
  await vi.advanceTimersByTimeAsync(0);
  button("#8 Old identity card").click();
  const oldSelection = call(1, "card.show", { identity: "alpha", card: 8 });

  const filter = find<HTMLSelectElement>("select");
  filter.value = "sample";
  filter.dispatchEvent(new Event("change", { bubbles: true }));
  const oldFilter = call(2, "card.list", { identity: "alpha", repo: "sample" });
  expect(host.textContent).not.toContain(old.title);
  expect(host.querySelector("time")).toBeNull();
  filter.value = "";
  filter.dispatchEvent(new Event("change", { bubbles: true }));
  call(3, "card.list", { identity: "alpha" }).respond([old]);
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
  call(5, "card.list", { identity: "beta" }).respond([current]);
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
  call(0, "card.list", { identity: "personal" });
});

test("opens a direct card link and keeps its hash when declining navigation", async () => {
  window.history.replaceState(null, "", "#card-82");
  window.dispatchEvent(new HashChangeEvent("hashchange"));
  expect(calls).toHaveLength(0);
  const linked = row(82, "A linked card", "Done", 1);
  connect("alpha");
  call(0, "card.list", { identity: "alpha" }).respond([]);
  expect(dialog().getAttribute("aria-labelledby")).toBe("card-dialog-heading");
  call(1, "card.show", { identity: "alpha", card: 82 }).respond({
    ...detail(linked, "A card body."),
    item: "sample#82", migrated_from: "sample#41",
    run: { attempt: 2, last_verdict: { attempt: 1, result: "fail" }, needs_you_reason: "config_changed" },
    history: [{ id: 1, actor: "user", kind: "moved", at_ms: 1, detail_json: '{"to":"Done"}' }],
  });
  await settle();
  expect(find(".preview h2").textContent).toBe("#82 A linked card");
  expect(find<HTMLAnchorElement>(".preview a").getAttribute("href")).toBe("#card-82");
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
  expect(location.hash).toBe("#card-91");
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

test("cleanup_summary_excludes_protected_sizes_and_reports_unknown_sizes", async () => {
  window.history.replaceState(null, "", "#cleanup");
  window.dispatchEvent(new HashChangeEvent("hashchange"));
  connect("alpha");
  call(0, "cleanup.inventory", { identity: "alpha" }).respond({
    identity: "alpha",
    entries: [
      { repo: "demo", path: "candidate", kind: "worktree", age_ms: 42, bytes: 1024, protected: false, reason: "clean_merged" },
      { repo: "demo", path: "unknown", kind: "git_admin", age_ms: 42, bytes: null, protected: false, reason: "stale_admin" },
      { repo: "demo", path: "active", kind: "worktree", age_ms: 2, bytes: 4096, protected: true, reason: "active" },
    ],
  });
  await settle();
  expect(find(".usage-panel p").textContent).toContain("1 KiB");
  expect(find(".usage-panel p").textContent).toContain("Unknown size: 1");
  expect(find("table tbody").textContent).toContain("Protected · active");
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
  expect(find<HTMLInputElement>("input:not([type])").value).toBe("alpha");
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
  call(0, "card.list", { identity: "alpha" }).respond([]);
  await settle();
  unmount();
  unmount = render(() => <BoardApp />, host);
  const restored = call(1, "card.list", { identity: "alpha" });
  expect(new Headers(restored.init.headers).get("Authorization")).toBe(`Bearer ${token}`);
  restored.fail(401);
  await settle();
  expect(localStorage.length).toBe(0);
  expect(find<HTMLInputElement>("input[type=password]").value).toBe("");

  find<HTMLInputElement>("input[type=password]").value = token;
  button("Retry").click();
  call(2, "card.list", { identity: "alpha" }).respond([]);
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
  expect(document.activeElement).toBe(find("#card-dialog-heading"));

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

test("recovers automatically after a failed board read", async () => {
  vi.useFakeTimers();
  const task = row(16, "Prepare notes", "Ready", 1);
  connect("alpha");
  call(0, "card.list", { identity: "alpha" }).respond([task]);
  await vi.advanceTimersByTimeAsync(0);
  const firstUpdate = new Date().toISOString();

  await vi.advanceTimersByTimeAsync(30_000);
  call(1, "card.list", { identity: "alpha" }).lose();
  await vi.advanceTimersByTimeAsync(0);
  expect(host.textContent).toContain("Prepare notes");
  expect(find("[role=alert]").textContent).toContain("stale");
  expect(find<HTMLTimeElement>("time").dateTime).toBe(firstUpdate);
  expect(find("time").parentElement?.textContent).toContain("Last updated");

  await vi.advanceTimersByTimeAsync(4_999);
  expect(calls).toHaveLength(2);
  await vi.advanceTimersByTimeAsync(1);
  call(2, "card.list", { identity: "alpha" }).respond([{ ...task, title: "Review notes" }]);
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
  call(0, "card.list", { identity: "alpha" }).respond([task]);
  await vi.advanceTimersByTimeAsync(0);
  const firstUpdate = new Date().toISOString();

  await vi.advanceTimersByTimeAsync(30_000);
  const stalled = call(1, "card.list", { identity: "alpha" });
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
  const recovery = call(2, "card.list", { identity: "alpha" });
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
  call(0, "card.list", query).fail(503);
  await vi.advanceTimersByTimeAsync(0);

  let next = 1;
  for (const delay of [5_000, 10_000, 20_000, 40_000, 60_000, 60_000]) {
    await vi.advanceTimersByTimeAsync(delay - 1);
    expect(calls).toHaveLength(next);
    await vi.advanceTimersByTimeAsync(1);
    call(next++, "card.list", query).fail(503);
    await vi.advanceTimersByTimeAsync(0);
  }

  button("Refresh board").click();
  const replaced = call(next++, "card.list", query);
  button("Refresh board").click();
  expect(replaced.init.signal?.aborted).toBe(true);
  call(next++, "card.list", query).fail(503);
  replaced.fail(401);
  await vi.advanceTimersByTimeAsync(0);

  await vi.advanceTimersByTimeAsync(4_999);
  expect(calls).toHaveLength(next);
  await vi.advanceTimersByTimeAsync(1);
  call(next++, "card.list", query).fail(503);
  await vi.advanceTimersByTimeAsync(0);
  await vi.advanceTimersByTimeAsync(10_000);
  call(next++, "card.list", query).respond([]);
  await vi.advanceTimersByTimeAsync(0);

  await vi.advanceTimersByTimeAsync(29_999);
  expect(calls).toHaveLength(next);
  await vi.advanceTimersByTimeAsync(1);
  call(next++, "card.list", query).fail(503);
  await vi.advanceTimersByTimeAsync(0);
  await vi.advanceTimersByTimeAsync(5_000);
  call(next++, "card.list", query).respond([]);
  await vi.advanceTimersByTimeAsync(10_000);
  expect(calls).toHaveLength(next);
  expect(host.querySelector("[role=alert]")).toBeNull();
});

test("cancels scheduled retries when hidden or when a query is removed", async () => {
  vi.useFakeTimers();
  const visibility = vi.spyOn(document, "visibilityState", "get");
  const task = row(16, "Prepare notes", "Ready", 1, "sample");
  connect("alpha");
  call(0, "card.list", { identity: "alpha" }).respond([task]);
  await vi.advanceTimersByTimeAsync(0);
  button("#16 Prepare notes").click();
  call(1, "card.show", { identity: "alpha", card: 16 }).respond(detail(task, "Keep these details"));
  await vi.advanceTimersByTimeAsync(0);

  await vi.advanceTimersByTimeAsync(30_000);
  call(2, "card.list", { identity: "alpha" }).fail(503);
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
  call(4, "card.list", { identity: "alpha" }).fail(503);
  call(5, "card.show", { identity: "alpha", card: 16 }).fail(503);
  await vi.advanceTimersByTimeAsync(0);

  button("Close").click();
  const filter = find<HTMLSelectElement>("select");
  filter.value = "sample";
  filter.dispatchEvent(new Event("change", { bubbles: true }));
  const filtered = call(6, "card.list", { identity: "alpha", repo: "sample" });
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
  call(0, "card.list", { identity: "alpha" }).respond([task]);
  await vi.advanceTimersByTimeAsync(0);

  await vi.advanceTimersByTimeAsync(30_000);
  call(1, "card.list", { identity: "alpha" }).fail(503);
  await vi.advanceTimersByTimeAsync(0);
  button("#16 Prepare notes").click();
  call(2, "card.show", { identity: "alpha", card: 16 }).fail(401);
  await vi.advanceTimersByTimeAsync(0);
  expect(find("[role=alert]").textContent).toContain("token was rejected");
  expect(host.querySelector(".columns, .preview, time")).toBeNull();
  await vi.advanceTimersByTimeAsync(120_000);
  expect(calls).toHaveLength(3);
});

test("keeps an open draft available when a background read rejects the connection", async () => {
  vi.useFakeTimers();
  connect("alpha");
  call(0, "card.list", { identity: "alpha" }).respond([]);
  await vi.advanceTimersByTimeAsync(0);
  button("New card").click();
  editFields("Synthetic draft", "Unsaved text");
  await vi.advanceTimersByTimeAsync(30_000);
  call(1, "card.list", { identity: "alpha" }).fail(401);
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
const USAGE: TokensByModel = {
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

async function navigate(route: "board" | "usage" | "run-analysis") {
  const link = find<HTMLAnchorElement>(`nav a[href="#${route}"]`);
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
  const board = call(0, "card.list", { identity: "alpha" });
  await navigate("usage");
  expect(board.init.signal?.aborted).toBe(true);
  expect(find(".board-layout").closest("[hidden]")).not.toBeNull();
  return {
    usage: lastUsageCall("tokens.by_model", { identity: "alpha", from_ms: USAGE_NOW - DAY_MS, to_ms: USAGE_NOW }),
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
  const details = find<HTMLDetailsElement>(".usage details");
  find(".usage details summary").click();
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
  const pending = lastUsageCall("tokens.by_model", week);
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
  call(calls.length - 1, "card.list", { identity: "alpha" }).respond([]);
  pending.fail(401);
  await settle();
  expect(host.querySelector(".connection")).toBeNull();

  await navigate("usage");
  expect(find<HTMLSelectElement>(".usage select").value).toBe("7d");
  const next = lastUsageCall("tokens.by_model", week);
  expect(next.init.credentials).toBe("omit");
  expect(new Headers(next.init.headers).get("Authorization")).toBe(`Bearer ${token}`);
  expect(sessions).toHaveLength(0);
  next.respond(USAGE);
  await settle();
  expect(find(".usage [role=alert]").textContent).toContain("different time range");
  expect(host.querySelector(".usage-chart")).toBeNull();
  button("Retry").click();
  lastUsageCall("tokens.by_model", week).respond({ ...USAGE, summary: { ...USAGE.summary, from_ms: week.from_ms } });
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

function lastReflectCall(from_ms: number, repo?: string) {
  const index = calls.map((request) => request.body.method).lastIndexOf("reflect.get");
  return call(index, "reflect.get", { identity: "alpha", from_ms, to_ms: USAGE_NOW, ...(repo ? { repo } : {}) });
}

async function openRunAnalysis() {
  vi.spyOn(Date, "now").mockReturnValue(USAGE_NOW);
  resizeBoard(false);
  connect("alpha");
  const board = call(0, "card.list", { identity: "alpha" });
  await navigate("run-analysis");
  expect(board.init.signal?.aborted).toBe(true);
  expect(find(".board-layout").closest("[hidden]")).not.toBeNull();
  return lastReflectCall(USAGE_NOW - DAY_MS);
}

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
  expect(find(".run-analysis").textContent).toContain("The Done count for this period is unavailable.");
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
  (await openRunAnalysis()).respond(RUN_REPORT);
  await settle();
  find<HTMLButtonElement>('button[aria-label="sample#1, attempt 2"]').click();
  button("Refresh run analysis").click();
  const first = lastReflectCall(USAGE_NOW - DAY_MS);
  const [repo, range] = host.querySelectorAll<HTMLSelectElement>(".run-analysis select");
  range.value = "7d";
  range.dispatchEvent(new Event("change", { bubbles: true }));
  expect(first.init.signal?.aborted).toBe(true);
  expect(host.querySelector("#run-group-detail")).toBeNull();
  const week = lastReflectCall(USAGE_NOW - 7 * DAY_MS);

  repo.value = "standby";
  repo.dispatchEvent(new Event("change", { bubbles: true }));
  expect(week.init.signal?.aborted).toBe(true);
  const current = lastReflectCall(USAGE_NOW - 7 * DAY_MS, "standby");
  first.respond(RUN_REPORT);
  week.respond({ ...RUN_REPORT, from_ms: USAGE_NOW - 7 * DAY_MS });
  await settle();
  expect(find('.run-analysis [role="status"]').textContent).toContain("Loading run analysis");
  expect(host.querySelector("#run-group-detail")).toBeNull();

  current.respond({ ...RUN_REPORT, from_ms: USAGE_NOW - 7 * DAY_MS });
  await settle();
  expect(find('.run-analysis [role="alert"]').textContent).toContain("different repository");
  expect(host.querySelector("#run-group-detail")).toBeNull();
  button("Refresh run analysis").click();
  lastReflectCall(USAGE_NOW - 7 * DAY_MS, "standby").respond({
    ...RUN_REPORT, repo: { name: "standby", path: "/fixture/standby" }, from_ms: USAGE_NOW - 7 * DAY_MS, groups: [],
  });
  await settle();
  expect(find(".run-analysis").textContent).toContain("No attempts with a recorded run started in this range.");
  expect(repo.value).toBe("standby");
});
