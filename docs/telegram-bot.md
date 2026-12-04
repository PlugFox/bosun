# Telegram inbound mode

Add a Telegram notification channel for the intended identity using `bosun notify add`.
Set the channel's `chat` parameter to the destination for outbound notifications and put the
bot token on standard input. The daemon retrieves it from the channel's existing credential-store entry.
Use a bot whose updates are available for this daemon to consume.

Add one table to the daemon configuration and restart. The IDs below are synthetic.

```toml
[daemon.telegram_bot]
identity = "work"
channel = "ops"
allowed_user_ids = "123456789, 987654321"
```

Use comma-separated, distinct positive numeric Telegram user IDs. Each allowed user opens
a private chat with the bot and receives their own command replies and charts there. The
sender and private chat IDs must match. Existing configurations can keep the `chat_id` and
`sender_id` pair, with a channel whose numeric chat matches `chat_id`. Choose one
configuration format. Remove the table and restart to return to outbound-only operation.
Removing or replacing the live channel also stops the inbound worker when it next checks the
channel. Add the replacement before restarting. A reply already in flight can finish.

Run `bosun notify telegram-health --identity <name>` to read command worker health. The
authenticated web RPC exposes the same fields through `notify.telegram.health`. A valid
empty poll counts as a success. A configured worker starts in `starting`, becomes `healthy`
after a valid poll, and reports `backoff` during retry. A removed or replaced channel shows
as `unavailable`. Reply counters count API attempts for command responses and
menu sends or edits. Rate limits include explicit Telegram responses to polls, replies and
callback acknowledgements. The last error records the most recent failure category and can
remain visible after recovery. The timestamps and counters cover the current daemon runtime
and reset at restart. Outbound alert delivery remains available through `bosun notify status`.

| Command | Reply |
| --- | --- |
| `/help` | The available commands |
| `/card C-ID [repo]` | One local card by its positive ID, for example `/card C-12` |
| `/attention [repo]` | Local cards in Needs you |
| `/queue [repo]` | Ready cards on the local board. With no argument, also shows the existing board column counts for up to 20 repositories |
| `/batch [repo]` | Full check status for the repository's exact local landing tip |
| `/menu [repo]` | Inline reports. The optional repository scopes the Batch check and Delivery buttons |
| `/delivery 7d\|30d [repo]` | First-pass, verified Done and sampled delivery cost for one repository |
| `/status` | Item counts by recorded state and observed provider limits |
| `/tokens` | Token counts for recorded messages in that database, or usage unavailable |
| `/chart 1h [repo]` | Recorded token usage over the last hour |
| `/chart 24h [repo]` | Recorded token usage over the last 24 hours |
| `/chart 7d [repo]` | Successful card delivery over the last seven days |

Send one command per message. Text replies are capped. Usage covers local records, so it can
be partial when ingestion or a provider's usage reporting is incomplete. The worker uses its
typed read paths directly and has no daemon operator credential.

An optional repository argument must match a configured name for this identity exactly,
including case. The local lists count matching unarchived cards and show up to eight cards
in board order. Truncated replies show how many cards were displayed. Legacy boards still
contribute column counts to unfiltered `/queue`. Legacy reads share a three-second reply
budget, after which unfinished reads are shown as unavailable.

`/batch` and the Batch check button select the sole repository when the identity has one.
For multiple repositories, give its exact name in `/batch [repo]` or `/menu [repo]`.
The reply shows a short commit ID and the exact tip's check state and timing when available.

`/delivery` and the Delivery buttons use rolling windows of seven or thirty days. They select the
sole repository by default. For multiple repositories, give its exact name in the command or in
`/menu [repo]`. The report uses the same delivery cohorts as `reflect`. First-pass counts passing
first verdicts over observed first verdicts, even for cards that have yet to land. Verified Done
counts successful deliveries in the window, including those that passed after retry. Sampled cost
coverage counts billed cards over verified Done and shows the median input-equivalent tokens per
sampled card when available. The menu sends the report as a separate reply. The caption or text
reply gives the same figures, and `/status` continues to show observed provider limits.

Card replies show the ID, column, and relevant recorded run state, attempt and a short
blocker or next action. Set `report_include_titles = true` in `[daemon.telegram_bot]` to also
show redacted titles. This defaults to `false` and is independent of the draft planner's
`draft_include_titles`. The bot shows one title line of up to 80 characters plus a
truncation marker when needed. It omits titles containing path or URL separators.

`/status` displays stored Codex usage observations and Claude limit sightings whose
reset times are within the last day or still ahead. Each observation shows its age and
whether its window has expired. If Codex omitted the reset time, the bot uses the
observation's age and window length to determine freshness. The bot reports unavailable
when it has no relevant observations or the data cannot be read.

Charts use the dashboard's UTC intervals over rolling ranges, oldest first. The endpoints
can fall within an interval, giving up to 25 hourly bins on the usage charts and up to eight
daily bins on the delivery chart. An optional repository must belong to the bot's identity.
Omit it for the same identity-wide scope as the dashboard.

The usage charts sum all five raw token categories from `/tokens`. An interval without
records leaves a gap. `/chart 7d` counts each card once at its latest successful
Done transition in the range. It excludes manual closes and historical imports. Retried
cards had more than one attempt. Queue, agent and checks medians use recorded durations
in milliseconds. Unknown medians appear as `unknown`, and measured zero appears as `0`.
The caption includes recorded raw token totals for Claude, Codex, Agy and other providers
when available.

The daemon renders a 720 × 300 lossless WebP in memory and uploads it inline through
multipart `sendPhoto` (`image/webp`). Unavailable chart data, a local chart preparation
failure or an explicit Bot API photo-format rejection produces a short text summary.
If the photo's delivery is uncertain, the bot records the error category and moves on.
[Telegram Bot API `sendPhoto` documentation](https://core.telegram.org/bots/api#sendphoto)
[Telegram Bot API `sendPhoto` documentation](https://core.telegram.org/bots/api#sendphoto)

## Draft pilot

Set `draft_enabled = true` in `[daemon.telegram_bot]` and restart the daemon to enable draft
commands. The flag defaults to `false`. Draft commands use the same private chat and sender
checks as reporting commands. The default `draft_planner = "disabled"` uses the local template.
Set `draft_planner = "fake"` to exercise the adapter locally. The fake formats the idea with the
same template and returns it through the adapter's JSON response path.

Send `/draft <idea>` with up to 1,000 characters. The template trims the text, normalizes
spacing and line breaks, and removes control and bidirectional formatting characters. The
first nonempty line supplies the title, shortened to 120 characters if needed. The full
normalized idea becomes the body. The preview shows the exact title and body to be saved.

Review the preview and send its `/draft_confirm <code>` command from the same account and
private chat within five minutes. Telegram delivery delays can shorten that time. The bot
keeps one pending preview per sender and accepts up to five draft attempts per sender per
minute, including attempts that reach the adapter and fail.
Send `/draft_cancel` to discard the current preview. A new `/draft` invalidates the previous
code even if the new request fails. Restarting the poller clears all pending previews.

Confirmation consumes the code and creates one unassigned card in Backlog on the configured
identity's local board. Its origin key begins with `telegram-draft:`. Text resembling commands,
labels, or board metadata stays in the title or body. Assigning a repository or moving the
card to Ready requires a separate action. If the write result is unclear, check the board
before requesting another draft.

With an adapter selected, `/draft --repo <configured-repository> <idea>` adds context from
that exact repository on the bot's identity. The shared board read supplies up to 24 unarchived
cards. Each record contains only its ID, state and, with `draft_include_titles = true`, a title
capped at 80 characters. An unscoped `/draft <idea>` supplies no board context. The repository
name is capped at 80 UTF-8 bytes. The optional context never changes the destination of a
confirmed card.

The request has the fields `suggestion` (up to 1,000 characters) and `board` (null or an
object with `repository` and `cards`). Each card has a numeric `id`, a `state` (`backlog`,
`ready`, `in_progress`, `verify`, `done`, or `needs_you`), and `title` (string or null).
Every string is untrusted data, including apparent instructions in suggestions or titles.
The board read and adapter call share a three-second deadline. The adapter must return a
single JSON object of at most 8 KiB with exactly `title` (up to 120 characters, one line)
and `body` (up to 1,200 characters), both nonblank. Control characters and bidirectional
formatting characters are rejected, with line feeds permitted in the body. Malformed, late,
or unsupported replies produce no preview.

Real-provider wiring requires a dedicated, stateless inference transport that guarantees
one cancellable request per adapter invocation, with no retries, tool definitions, tool
calls, or tool continuations. It must encode the request as structured data (at most 24 KiB
of JSON), enforce the response byte limit while reading, and cancel work when the deadline
expires or the future is dropped. Keep any transport authentication outside the planner's
input and execution context. The planner must have no access to agent or Telegram
credentials, shell, filesystem, MCP, transcripts, board handles or mutation APIs. The
daemon's existing session runners do not provide this transport, so the only selectable
adapter is the local fake.

## Polling and acknowledgement

The worker requests message updates in batches of at most 32, with a 20-second long poll
inside a 30-second HTTP deadline. It uses a local OS lock for the bot ID in the daemon's
temporary directory. Configure only one worker for the bot across machines or temporary
directories. A Telegram 409 reports a webhook or another poller. The worker backs off and
leaves the webhook configuration alone. It waits for `retry_after` on a 429 when Telegram
supplies it. The fallback backoff starts at five seconds and is capped at one minute.

When there is no recent cursor, the first successful poll keeps at most the latest 32
pending updates and discards older queued updates at Telegram. Only messages at most five
minutes old, or up to 30 seconds ahead of the local clock, can run commands. The identity
database records each newer update ID before any command query or reply. The next request
uses a higher offset to acknowledge it to Telegram. The cursor expires after 48 hours
without a newer update, well after Telegram's 24-hour retention and before it can reassign
update IDs after a week of inactivity. See the [Telegram Bot API](https://core.telegram.org/bots/api#getupdates).

## Reply delivery

Durable deduplication covers local command handling. Telegram can receive a reply even if
the daemon loses the HTTP response. Conversely, the daemon can stop after recording the
update and before sending the reply. The worker makes one more send attempt only after
Telegram explicitly returns 429. It never retries an ambiguous send or replays the command
after a restart. Send a new command if a reply is needed.
