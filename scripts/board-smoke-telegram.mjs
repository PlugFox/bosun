// Script the real command worker's requests on a private Bot API. The runner uses
// stdin/stdout to pause before confirmation and to read the observed replies.
import assert from "node:assert/strict";
import { on, once } from "node:events";
import { writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";

const alice = 101, bob = 102, unadmitted = 103, menuId = 404;
const verification = process.argv[2] === "verification";
const idea = "Draft from the synthetic bot.";
const server = createServer();
const requests = on(server, "request");
const input = createInterface({ input: process.stdin });
const commands = on(input, "line");
const send = (value) => console.log(JSON.stringify(value));

function answer(response, result, status = 200) {
  response.writeHead(status, { "Content-Type": "application/json" });
  response.end(JSON.stringify(status === 200 ? { ok: true, result } : { ok: false, ...result }));
}

let port;
async function request(method) {
  const { value: [incoming, response] } = await requests.next();
  assert.equal(incoming.method, "POST");
  assert.equal(incoming.url, `/bot${port}:${"a".repeat(35)}/${method}`, `Expected Bot API ${method}`);
  const chunks = [];
  let size = 0;
  for await (const chunk of incoming) {
    size += chunk.length;
    assert(size <= 1024 * 1024, "Oversized Bot API request");
    chunks.push(chunk);
  }
  const bytes = Buffer.concat(chunks);
  const type = incoming.headers["content-type"];
  if (method === "sendPhoto") return { type, bytes, response };
  assert.equal(type, "application/json");
  return { body: JSON.parse(bytes), response };
}

let offset = -32;
async function poll() {
  const { body, response } = await request("getUpdates");
  assert.deepEqual(body, { ...(offset === undefined ? {} : { offset }), limit: 32, timeout: 20,
    allowed_updates: ["message", "callback_query"] });
  return response;
}

async function gate(command, pendingPoll) {
  const next = commands.next().then(({ value: [line] }) => line);
  for (;;) {
    const signal = await Promise.race([next, delay(250)]);
    if (signal !== undefined) {
      assert.equal(signal, command);
      return pendingPoll;
    }
    answer(pendingPoll, []);
    if (offset === -32) offset = undefined;
    pendingPoll = await poll();
  }
}

function updates(response, ...batch) {
  answer(response, batch);
  offset = batch.at(-1).update_id + 1;
}

const chat = (id) => ({ id, type: "private" });
const user = (id, is_bot = false) => ({ id, is_bot });
const date = () => Math.floor(Date.now() / 1000);
const message = (id, sender, text) => ({ update_id: id, message: { text, date: date(), chat: chat(sender), from: user(sender) } });
const callback = (id, sender, data) => ({ update_id: id, callback_query: {
  id: String(id), from: user(sender), data, chat_instance: "fixture",
  message: { message_id: menuId, chat: chat(sender), date: date(), from: user(port, true) },
} });

async function reply(method = "sendMessage", status = 200) {
  const { body, response } = await request(method);
  answer(response, status === 200 ? { message_id: menuId, chat: chat(body.chat_id) } : {}, status);
  return body;
}

async function ack(id, text) {
  const { body, response } = await request("answerCallbackQuery");
  assert.deepEqual(body, { callback_query_id: String(id), ...(text === undefined ? {} : { text }) });
  answer(response, true);
}

async function chart(root, name, expectedCaption) {
  const { type, bytes, response } = await request("sendPhoto");
  const boundary = /^multipart\/form-data; boundary=(.+)$/.exec(type)?.[1];
  assert(boundary, "Chart must arrive as an inline multipart photo");
  const prefix = `--${boundary}\r\nContent-Disposition: form-data; name="chat_id"\r\n\r\n${bob}\r\n` +
    `--${boundary}\r\nContent-Disposition: form-data; name="caption"\r\n\r\n`;
  const photo = `\r\n--${boundary}\r\nContent-Disposition: form-data; name="photo"; filename="usage.webp"\r\n` +
    "Content-Type: image/webp\r\n\r\n";
  const suffix = `\r\n--${boundary}--\r\n`;
  assert(bytes.subarray(0, prefix.length).equals(Buffer.from(prefix)));
  assert(bytes.subarray(-suffix.length).equals(Buffer.from(suffix)));
  const start = bytes.indexOf(photo, prefix.length);
  assert(start > prefix.length);
  const caption = bytes.toString("utf8", prefix.length, start);
  assert.match(caption, expectedCaption);
  assert(caption.length <= 1024);
  const webp = bytes.subarray(start + photo.length, -suffix.length);
  assert.equal(webp.toString("ascii", 0, 4), "RIFF");
  assert.equal(webp.readUInt32LE(4), webp.length - 8);
  assert.equal(webp.toString("ascii", 8, 16), "WEBPVP8L");
  assert.equal(webp[20], 0x2f);
  const dimensions = webp.readUInt32LE(21);
  assert.equal((dimensions & 0x3fff) + 1, 720);
  assert.equal(((dimensions >>> 14) & 0x3fff) + 1, 300);
  await writeFile(join(root, name), webp);
  answer(response, { message_id: menuId });
}

async function boardCommands() {
  updates(await gate("exercise", await poll()),
    message(1, alice, "/card C-277 demo"), message(2, bob, "/card C-277 demo"),
    message(3, unadmitted, "/help"), message(4, alice, "/menu"));
  const cardReplies = [await reply(), await reply()];
  const menu = await reply();
  assert.equal(menu.chat_id, alice);
  assert.equal(menu.text, "Choose a report.");
  const buttons = menu.reply_markup.inline_keyboard.flat();
  assert.deepEqual(buttons.map((button) => button.text).sort(),
    ["Attention", "Batch check", "Delivery 30d", "Delivery 7d", "Queue", "Status", "Tokens"]);
  assert.equal(new Set(buttons.map((button) => button.callback_data)).size, buttons.length);
  for (const button of buttons) assert.match(button.callback_data, /^[0-9a-f]{1,64}$/);
  const attention = buttons.find((button) => button.text === "Attention").callback_data;

  updates(await poll(), callback(5, unadmitted, attention), callback(6, bob, attention), callback(7, alice, attention));
  await ack(6, "This button is unavailable.");
  await ack(7);
  const edit = await reply("editMessageText");
  assert.equal(edit.message_id, menuId);

  updates(await poll(), message(8, bob, "/chart 7d demo"), message(9, alice, `/draft ${idea}`));
  await chart(process.cwd(), "telegram-chart.webp", /^Delivery \(last 7 days, demo\): 274 completed, 1 retried\./);
  const preview = await reply();
  assert.equal(preview.chat_id, alice);
  assert.match(preview.text, /^Draft preview for Backlog\. To create it within 5 minutes, send:\n\/draft_confirm [a-f0-9]{32}\n\n>/);
  assert(preview.text.endsWith(`> ${idea}\n> ${idea}`));
  const confirm = preview.text.split("\n")[1];
  send({ stage: "preview", cardReplies, edit });

  updates(await gate("confirm", await poll()), message(10, bob, confirm), message(11, alice, confirm), message(12, alice, confirm));
  const draftReplies = [await reply(), await reply(), await reply()];
  updates(await poll(), message(13, bob, "/card C-277 demo"));
  const failedReply = await reply("sendMessage", 403);
  answer(await poll(), { error_code: 429, parameters: { retry_after: 1 } }, 429);
  answer(await poll(), []);
  const finalPoll = await poll();
  send({ stage: "complete", draftReplies, failedReply });
  answer(await gate("finish", finalPoll), []);
}

async function verificationCommands() {
  updates(await gate("unchecked", await poll()), message(101, bob, "/batch demo"), message(102, bob, "/delivery 7d demo"));
  const unchecked = await reply();
  await chart(process.cwd(), "telegram-delivery.webp",
    /^Delivery report \(last 7 days, demo\)\nFirst-pass: 1\/2 observed first verdicts \(50%\)\.\nVerified Done: 274\.\nSampled cost coverage: 1\/274 \(median 100 EQV\/card\)\.$/);
  send({ stage: "unchecked", batch: unchecked });

  updates(await gate("passed", await poll()), message(103, bob, "/batch demo"));
  send({ stage: "passed", batch: await reply() });
  answer(await gate("finish", await poll()), []);
}

try {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  port = server.address().port;
  send({ port });
  await (verification ? verificationCommands() : boardCommands());
} finally {
  input.close();
  process.stdin.pause();
  server.closeAllConnections();
  server.close();
}
