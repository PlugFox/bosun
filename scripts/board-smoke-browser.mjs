// Drive a fresh Chromium profile through DevTools with the same packaged UI users see.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const [chrome, origin, tokenFile, evidence, verificationFile] = process.argv.slice(2);
assert.match(origin, /^http:\/\/127\.0\.0\.1:\d+$/);
const profile = join(dirname(tokenFile), verificationFile ? "verification-browser" : "browser");
const nestedSandbox = process.env.BOSUN_BOARD_SMOKE_CHROMIUM_NO_SANDBOX === "1" ? ["--no-sandbox"] : [];
const chromeProcess = spawn(chrome, [
  ...nestedSandbox, "--headless", "--disable-gpu", "--in-process-gpu", "--disable-background-networking",
  "--disable-breakpad", "--disable-crash-reporter",
  "--disable-extensions", "--no-first-run",
  "--no-default-browser-check", "--no-proxy-server", "--remote-debugging-port=0",
  "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1", `--user-data-dir=${profile}`, "about:blank",
], { cwd: dirname(chrome), stdio: ["ignore", "ignore", "pipe"], windowsHide: true });
let chromeErrors = "";
chromeProcess.stderr.setEncoding("utf8").on("data", (chunk) => { chromeErrors = (chromeErrors + chunk).slice(-2000); });
const exited = new Promise((resolve) => {
  chromeProcess.once("exit", resolve);
  chromeProcess.once("error", resolve);
});

async function waitFor(label, read) {
  const until = Date.now() + 7_000;
  do {
    const result = await read();
    if (result) return result;
    await delay(40);
  } while (Date.now() < until);
  throw new Error(`Timed out waiting for ${label}.`);
}

let socket;
let id = 0;
const pending = new Map();
function send(method, params = {}) {
  return new Promise((resolve, reject) => {
    const requestId = ++id;
    const timer = setTimeout(() => {
      pending.delete(requestId);
      reject(new Error(`${method} timed out.`));
    }, 5_000);
    pending.set(requestId, (reply) => {
      clearTimeout(timer);
      if (reply.error) reject(new Error(`${method} failed: ${reply.error.message}`));
      else resolve(reply.result);
    });
    socket.send(JSON.stringify({ id: requestId, method, params }));
  });
}

async function evaluate(fn, ...args) {
  const expression = `(${fn})(${args.map((arg) => JSON.stringify(arg)).join(",")})`;
  const { result, exceptionDetails } = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
  if (exceptionDetails) throw new Error(`Browser evaluation failed: ${exceptionDetails.exception?.description ?? exceptionDetails.text}`);
  return result.value;
}

const visible = (selector) => evaluate((css) => !!document.querySelector(css)?.getClientRects().length, selector);
const text = (selector) => evaluate((css) => document.querySelector(css)?.textContent?.trim(), selector);
const click = (selector) => evaluate((css) => document.querySelector(css).click(), selector);
const navigate = (hash) => send("Page.navigate", { url: origin + "/" + hash });
const card = (id) => `[data-drop-card="${id}"]`;
const fill = (selector, value) => evaluate((css, value) => {
  const field = document.querySelector(css);
  field.value = value;
  field.dispatchEvent(new Event("input", { bubbles: true }));
}, selector, value);
const select = (selector, value) => evaluate((css, value) => {
  const field = document.querySelector(css);
  field.value = value;
  field.dispatchEvent(new Event("change", { bubbles: true }));
}, selector, value);
const button = (selector, label) => evaluate((css, label) => {
  const match = Array.from(document.querySelectorAll(css)).find((element) => element.textContent.trim() === label);
  if (!match || match.disabled) throw new Error(`${label} is unavailable.`);
  match.click();
}, selector, label);

async function screenshot(name) {
  await mkdir(evidence, { recursive: true });
  const { data } = await send("Page.captureScreenshot", { format: "png", captureBeyondViewport: false });
  await writeFile(join(evidence, name), Buffer.from(data, "base64"));
}

async function viewport(width, height, mobile) {
  await send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile });
  await send("Emulation.setTouchEmulationEnabled", mobile ? { enabled: true, maxTouchPoints: 1 } : { enabled: false });
}

const point = (selector, fraction = 0.5) => evaluate((css, y) => {
  const element = document.querySelector(css);
  const rect = element.getBoundingClientRect();
  return { x: Math.round(rect.left + rect.width / 2), y: Math.round(rect.top + rect.height * y) };
}, selector, fraction);

const mouse = (type, position, pressed) => send("Input.dispatchMouseEvent", {
  type, ...position, button: type === "mouseMoved" ? "none" : "left", buttons: pressed ? 1 : 0, clickCount: 1,
});
const touch = (type, ...touchPoints) => send("Input.dispatchTouchEvent", { type, touchPoints });

async function key(key, code, windowsVirtualKeyCode) {
  for (const type of ["keyDown", "keyUp"]) {
    await send("Input.dispatchKeyEvent", { type, key, code, windowsVirtualKeyCode });
  }
}

async function connect(token, route) {
  await navigate(route);
  await waitFor("the connection form", () => visible(".connection"));
  await send("Emulation.setDeviceMetricsOverride", { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
  await evaluate((token) => {
    document.querySelector(".connection input").value = "primary";
    document.querySelector(".connection input[type=password]").value = token;
    document.querySelector(".connection").requestSubmit();
  }, token);
}

async function desktop(token) {
  await connect(token, "#board?repo=demo");
  await waitFor("the desktop board", async () => (await text('[data-column="done"] .column-count')) === "50 of 276");
  assert.equal(await evaluate(() => document.querySelector(".board-filters select").value), "demo");
  assert.equal(await evaluate(() => location.hash), "#board?repo=demo");
  const columns = await evaluate(() => [...document.querySelectorAll(".column")]
    .filter((column) => column.getClientRects().length).map((column) => column.getBoundingClientRect().right));
  assert.equal(columns.length, 6);
  assert(columns.every((right) => right <= 1440));
  await screenshot("desktop-board.png");

  const source = await point(`${card(277)} .card`);
  const target = await point(`${card(328)} .card`, 0.2);
  await mouse("mousePressed", source, true);
  await mouse("mouseMoved", target, true);
  await mouse("mouseReleased", target, false);
  await waitFor("mouse Ready preview", () => visible("dialog .placement-confirmation .primary-action:enabled"));
  await screenshot("desktop-ready-confirmation.png");
  await key("Escape", "Escape", 27);
  await waitFor("the canceled mouse drop", async () => !(await visible("dialog")));
  assert(await visible(`[data-column="backlog"] ${card(277)}`));
  await click('button[aria-label="Load more Backlog"]');
  await waitFor("the last Backlog row", async () => (await text('[data-column="backlog"] .column-count')) === "51 of 51");

  await navigate("#history/card-1?repo=demo");
  await waitFor("the old Done deep link", async () => (await text("dialog .card-text")) === "Synthetic delivery 1.");
  assert.equal(await evaluate(() => location.hash), "#history/card-1?repo=demo");
  await screenshot("desktop-old-done.png");
  await key("Escape", "Escape", 27);
  await waitFor("the closed detail", async () => !(await visible("dialog")));
  await waitFor("the first history page", () => visible('button[aria-label="Load more history"]'));
  assert.equal(await evaluate(() => location.hash), "#history?repo=demo");
  await click('button[aria-label="Load more history"]');
  await waitFor("the second history page", async () => (await text(".done-history .shown-count")) === "Showing 100 of 276 cards");
}

async function narrow() {
  await viewport(390, 844, true);
  await navigate("#board?repo=demo&column=Ready");
  await waitFor("the bookmarked Ready column", () => visible(`.board-layout.compact [data-column="ready"] ${card(328)}`));
  assert.deepEqual(await evaluate(() => [document.querySelector(".board-filters select").value,
    document.querySelector(".status-picker select").value]), ["demo", "Ready"]);
  await navigate("#board?repo=demo&column=Backlog");
  await waitFor("compact Backlog", () => visible(`.board-layout.compact ${card(277)} .drag-grip`));
  assert.equal(await evaluate(() => innerWidth), 390);
  assert.equal(await evaluate(() => document.querySelector(".status-picker select").options.length), 6);
  assert.equal(await evaluate(() => [...document.querySelectorAll(".column")].filter((c) => c.getClientRects().length).length), 1);
  await screenshot("narrow-board.png");

  // A real touch drag reorders two Backlog rows and sends a write with Chromium's cookie.
  await evaluate(() => window.scrollBy({ top: 250, behavior: "instant" }));
  const grip = await point(`${card(277)} .drag-grip`);
  const row = await point(`${card(278)} .card`, 0.8);
  await touch("touchStart", grip);
  await touch("touchMove", row);
  await waitFor("active touch placement", () => visible(".drag-controls"));
  // The compact destinations add height above the cards when drag begins.
  await touch("touchMove", await point(`${card(278)} .card`, 0.8));
  await waitFor("the touch insertion marker", () => visible(`${card(278)}.drop-after`));
  await screenshot("narrow-touch-placement.png");
  await touch("touchEnd");
  await waitFor("the saved touch order", () => evaluate(() => {
    const rows = document.querySelectorAll('[data-column="backlog"] [data-drop-card]');
    return rows[0]?.dataset.dropCard === "278" && rows[1]?.dataset.dropCard === "277";
  }));
  assert(!(await visible("dialog")));

  await evaluate((css) => document.querySelector(css).focus(), `${card(278)} .card`);
  await key(" ", "Space", 32);
  await key("ArrowRight", "ArrowRight", 39);
  await key("Enter", "Enter", 13);
  await waitFor("keyboard Ready preview", () => visible("dialog .placement-confirmation .primary-action:enabled"));
  assert((await text("dialog .placement-confirmation")).includes("C-278"));
  await key("Escape", "Escape", 27);
  await waitFor("the canceled keyboard drop", async () => !(await visible("dialog")));
  assert(await visible(`[data-column="backlog"] ${card(278)}`));

  // Follow a bookmark away from the dirty editor and refuse the route change.
  await click(`${card(278)} .card`);
  await waitFor("the edit action", () => visible("dialog .edit-card"));
  await click("dialog .edit-card");
  const body = "dialog .editor textarea";
  await evaluate((css) => document.querySelector(css).focus(), body);
  await fill(body, "Edited in Chromium.");
  const editRoute = await evaluate(() => location.hash);
  assert.equal(editRoute, "#card-278?repo=demo&column=Backlog");
  await navigate("#notifications");
  await waitFor("dirty navigation confirmation", () => visible("dialog #discard-heading"));
  await screenshot("narrow-dirty-dismissal.png");
  await button("dialog button", "Keep editing");
  assert(await evaluate((css) => document.activeElement === document.querySelector(css), body));
  assert.equal(await evaluate((css) => document.querySelector(css).value, body), "Edited in Chromium.");
  assert.equal(await evaluate(() => location.hash), editRoute);
  await click('dialog .editor button[type="submit"]');
  await waitFor("the saved edit", async () => (await text("dialog .card-text")) === "Edited in Chromium.");
  await key("Escape", "Escape", 27);
  await waitFor("the closed edit detail", async () => !(await visible("dialog")));

  await button("main button", "New card");
  await fill("dialog .editor input[required]", "Chromium-created draft");
  await fill("dialog .editor input:not([required])", "demo");
  await fill(body, "Created in Chromium.");
  await click('dialog .editor button[type="submit"]');
  await waitFor("the saved new draft", async () => !(await visible("dialog")));
}

async function repositories() {
  await viewport(1440, 900, false);
  await click('nav a[href="#repositories"]');
  await waitFor("repository settings", () => visible(".repo-form"));
  const field = await evaluate(() => {
    const checkbox = document.querySelector('[aria-label="Override Scheduling priority"]');
    return checkbox.closest(".repo-control").querySelector('input[type="text"]').getAttribute("aria-labelledby");
  });
  await fill(`.repo-form input[aria-labelledby="${field}"]`, "19");
  await button(".repo-form button", "Preview changes");
  await waitFor("the priority preview", () => visible(".repo-preview"));
  const shownPriority = (selector) => evaluate((css) => Array.from(document.querySelectorAll(`${css} dt`))
    .find((term) => term.textContent === "Scheduling priority")?.nextElementSibling?.querySelector("p")?.textContent, selector);
  assert.equal(await shownPriority('[aria-labelledby="current-repo-policy"]'), "17");
  assert.equal(await shownPriority(".repo-preview"), "19");
  await evaluate(() => document.querySelector(".repo-preview").scrollIntoView({ block: "center", behavior: "instant" }));
  await screenshot("desktop-settings-preview.png");
  await button(".repo-form button", "Save changes");
  await waitFor("the explicit settings save", async () => (await shownPriority('[aria-labelledby="current-repo-policy"]')) === "19");

  await navigate("#repositories/model-defaults");
  const active = '[aria-labelledby="model-defaults-active"] strong';
  await waitFor("the active shared model default", async () => (await text(active)) === "Shared preset (fast)");
  const preset = "form.model-defaults select";
  await waitFor("the shared model preset picker", () => visible(preset));
  await select(preset, "deep");
  await button("form.model-defaults button", "Preview model default");
  await waitFor("the proposed shared model default", async () => (await text(".model-defaults .repo-preview strong")) === "Shared preset (deep)");
  assert.equal(await text(active), "Shared preset (fast)");
  assert.deepEqual(await evaluate(() => Array.from(document.querySelectorAll(".model-defaults .repo-preview .repo-candidates li"),
    (row) => row.textContent)), ["demo", "sibling"]);
  await screenshot("desktop-model-defaults.png");
  await select(preset, "fast");

  await viewport(390, 844, true);
  await navigate("#cleanup/demo");
  await waitFor("the demo cleanup inventory", () => visible('[aria-label="Cleanup inventory for demo"] table'));
  const candidate = 'input[aria-label^="Include "][aria-label$=" in cleanup plan"]';
  await waitFor("an eligible cleanup plan entry", () => visible(candidate));
  await click(candidate);
  await button("main button", "View plan preview");
  const plan = await evaluate(() => document.querySelector("#cleanup-plan-text")?.value);
  assert.match(plan, /^Cleanup plan for demo \(primary\)\n/);
  assert.match(plan, /\nSelected entries: 1\n/);
  assert.match(plan, /demo-1 \(/);
  await evaluate(() => document.querySelector("#cleanup-plan-text").scrollIntoView({ block: "center" }));
  await screenshot("narrow-cleanup-plan.png");
  const preview = 'button[aria-label^="Preview removal of "]';
  await click(preview);
  await waitFor("the cleanup confirmation", () => visible("dialog #cleanup-preview-heading"));
  await button("dialog button", "Cancel");
  assert(await visible(preview));
}

async function progressAndNotifications() {
  await viewport(1440, 900, false);
  await navigate("#progress/demo");
  const ready = '[aria-labelledby="progress-queue"] .progress-list a';
  await waitFor("the observed Ready ranks", () => visible(ready));
  assert.equal(await evaluate(() => document.querySelector(".progress-toolbar select").value), "demo");
  assert.deepEqual(await evaluate((css) => Array.from(document.querySelectorAll(css), (link) => link.hash), ready),
    ["#progress/demo/card-328", "#progress/demo/card-329"]);
  const batch = '[aria-labelledby="progress-batch"]';
  const batchFacts = await evaluate((css) => Object.fromEntries(Array.from(document.querySelectorAll(`${css} dt`),
    (term) => [term.textContent, term.nextElementSibling.textContent.trim()])), batch);
  assert.equal(batchFacts.Recipe, "Enabled");
  assert.match(batchFacts["Current local tip"], /^[0-9a-f]{12} · Unverified$/);
  assert.equal(batchFacts["Latest attempt"], "No full check recorded");
  await screenshot("desktop-progress.png");

  await viewport(390, 844, true);
  await navigate("#notifications");
  const worker = '[aria-labelledby="notifications-telegram"]';
  await waitFor("the observed Telegram counters", async () => (await text(`${worker} .notification-state`)) ===
    "Polling healthy · Reply failures observed");
  const facts = await evaluate((selector) => Object.fromEntries(Array.from(document.querySelectorAll(`${selector} dt`),
    (term) => [term.textContent, term.nextElementSibling.textContent.trim()])), worker);
  assert.equal(facts["Successful reply attempts"], "9");
  assert.equal(facts["Failed reply attempts"], "1");
  assert.equal(facts["Rate limits"], "1");
  assert.equal(facts["Most recent error"], "Telegram requested a delay before the next attempt.");
  assert.equal(await text('[aria-labelledby="notifications-repository"] dd'), "demo · Idle");
  await screenshot("narrow-notifications.png");

  const image = await readFile(join(dirname(tokenFile), "telegram-chart.webp"));
  assert.deepEqual(await evaluate(async (data) => {
    const bitmap = await createImageBitmap(new Blob([Uint8Array.fromBase64(data)], { type: "image/webp" }));
    const dimensions = [bitmap.width, bitmap.height];
    bitmap.close();
    return dimensions;
  }, image.toString("base64")), [720, 300]);
}

const recentSection = '[aria-labelledby="progress-verifications"]';
const batchSection = '[aria-labelledby="progress-batch"]';
const progressPicker = ".progress-toolbar select";

const batchFacts = () => evaluate((css) => Object.fromEntries(Array.from(document.querySelectorAll(css + " dt"), (term) => {
  const value = term.nextElementSibling;
  return [term.textContent, { text: value.textContent.trim(), commit: value.querySelector("code")?.title,
    time: value.querySelector("time")?.dateTime }];
})), batchSection);

function assertCommit(facts, name, commit, result) {
  assert.deepEqual(facts[name], { text: commit.slice(0, 12) + " · " + result, commit }, name);
}

async function assertCompletedVerification(expected) {
  const facts = await batchFacts();
  assert.equal(facts.Recipe.text, "Enabled");
  assertCommit(facts, "Current local tip", expected.tip, "Passed");
  assertCommit(facts, "Latest attempt", expected.tip, "Passed");
  assert.equal(facts["Queued at"].time, new Date(expected.attempt.queued_ms).toISOString());
  assert.equal(facts["Started at"].time, new Date(expected.attempt.started_ms).toISOString());
  assert.equal(facts["Ended at"].time, new Date(expected.attempt.ended_ms).toISOString());
  assert.equal(facts.Duration.time, "PT" + Math.floor((expected.attempt.ended_ms - expected.attempt.started_ms) / 1000) + "S");
  assert.equal(facts["Last passed commit"], undefined);

  const rows = await evaluate((css) => Array.from(document.querySelectorAll(css + " li"), (row) => ({
    card: row.querySelector("a").hash,
    result: row.querySelector("strong").textContent,
    ended: row.querySelector("time").dateTime,
    duration: row.querySelector("time:last-child").dateTime,
    run: row.textContent.match(/Attempt \d+, run \d+/)?.[0],
  })), recentSection);
  assert.deepEqual(rows, expected.recent.map((run) => ({
    card: "#progress/demo/card-" + run.item.split("#")[1],
    result: "Passed",
    ended: new Date(run.ended_ms).toISOString(),
    duration: "PT" + Math.floor(run.duration_ms / 1000) + "S",
    run: "Attempt " + run.attempt + ", run " + run.run,
  })));
}

async function verification(token, expected) {
  await connect(token, "#progress/demo");
  await waitFor("the post-drain Progress panels", () => visible(recentSection + " li"));
  await assertCompletedVerification(expected);
  await screenshot("desktop-verification.png");

  await viewport(390, 844, true);
  await navigate("#board?repo=demo&column=Verify");
  const recentLink = '[data-column="verify"] a[href="#progress/demo"]';
  await waitFor("Recent verifications in the empty Verify column", () => visible(recentLink));
  await click(recentLink);
  await waitFor("recent verifications at narrow width", () => visible(recentSection + " li"));
  assert.equal(await evaluate(() => innerWidth), 390);
  await assertCompletedVerification(expected);
  await screenshot("narrow-recent-verifications.png");
  await evaluate((css) => document.querySelector(css).scrollIntoView({ block: "center", behavior: "instant" }), batchSection);
  await screenshot("narrow-full-check.png");

  await select(progressPicker, "sibling");
  await waitFor("the sibling Progress scope", async () => (await batchFacts()).Recipe?.text === "Disabled");
  const sibling = await batchFacts();
  assertCommit(sibling, "Current local tip", expected.siblingTip, "Unverified");
  assert.equal(sibling["Latest attempt"].text, "No full check recorded");
  assert.equal(sibling["Last passed commit"], undefined);
  assert.equal(await text(recentSection + " p"), "No recent verifications.");
  await evaluate((css) => document.querySelector(css).scrollIntoView({ block: "center", behavior: "instant" }), batchSection);
  await screenshot("narrow-sibling-verification.png");
  await select(progressPicker, "demo");
  await waitFor("the restored demo Progress scope", () => visible(recentSection + " li"));
  await assertCompletedVerification(expected);
}

async function report(token) {
  await viewport(1440, 900, false);
  await click('nav a[href="#run-analysis"]');
  await waitFor("the report repository selector", () => evaluate(() => !!document.querySelector('.run-analysis select option[value="demo"]')));
  const to = Date.now();
  // Give the report UI and the independent API read the exact same range.
  await evaluate((now) => { Date.now = () => now; }, to);
  await evaluate(() => {
    const [range, repository] = document.querySelectorAll(".run-analysis select");
    range.value = "7d";
    range.dispatchEvent(new Event("change", { bubbles: true }));
    repository.value = "demo";
    repository.dispatchEvent(new Event("change", { bubbles: true }));
  });
  await waitFor("the seven-day completion count", async () =>
    (await text('[aria-labelledby="delivery-metrics"] dd')) === "274");
  const apiBins = await evaluate(async (token, to) => {
    const response = await fetch("/rpc", {
      method: "POST", headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "reflect.get",
        params: { identity: "primary", repo: "demo", from_ms: to - 7 * 86_400_000, to_ms: to } }),
    });
    const { result } = await response.json();
    return result.delivery_buckets.map((bin) => bin.delivery.completed);
  }, token, to);
  const table = '[aria-label="Completed cards over time exact values"]';
  await evaluate((selector) => { document.querySelector(selector).closest("details").open = true; }, table);
  const bins = await evaluate((selector) => Array.from(document.querySelectorAll(`${selector} tbody td`),
    (cell) => Number.parseInt(cell.textContent, 10)), table);
  assert.deepEqual(bins, apiBins);
  assert.equal(bins.reduce((sum, count) => sum + count, 0), 274);
  await screenshot("desktop-run-analysis.png");
}

try {
  const address = await waitFor("Chromium DevTools", async () => {
    const active = await readFile(join(profile, "DevToolsActivePort"), "utf8").catch(() => "");
    return Number(active.split("\n")[0]);
  });
  const pages = await (await fetch(`http://127.0.0.1:${address}/json/list`)).json();
  socket = new WebSocket(pages.find((page) => page.type === "page").webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {
    socket.addEventListener("open", resolve, { once: true });
    socket.addEventListener("error", reject, { once: true });
  });
  socket.addEventListener("message", ({ data }) => {
    const reply = JSON.parse(data);
    const answer = pending.get(reply.id);
    pending.delete(reply.id);
    answer?.(reply);
  });
  const token = (await readFile(tokenFile, "utf8")).trim();
  if (verificationFile) {
    const expected = JSON.parse(await readFile(verificationFile, "utf8"));
    await verification(token, expected);
    console.log("Chromium 1440×900 and 390×844: two recent short passes, full exact SHA " + expected.tip + " passed, and sibling scope unverified.");
  } else {
    await desktop(token);
    await narrow();
    await repositories();
    await report(token);
    await progressAndNotifications();
    console.log("Chromium 1440×900 and 390×844: bookmarked Board and History, Ready cancellation, touch reorder, retained modal draft, create and edit, settings save, shared Model defaults, Cleanup plan and cancellation, report, Progress, Notifications and decoded Telegram WebP.");
  }
} catch (error) {
  if (chromeErrors) console.error(chromeErrors);
  throw error;
} finally {
  if (socket?.readyState === WebSocket.OPEN) {
    await send("Browser.close").catch(() => {});
    socket.close();
    await Promise.race([exited, delay(2_000, undefined, { ref: false })]);
  }
  if (chromeProcess.exitCode === null && chromeProcess.signalCode === null) chromeProcess.kill();
  await exited;
}
