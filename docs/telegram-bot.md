# Telegram inbound mode

Add a Telegram notification channel for the intended identity using `bosun notify add`.
Use a numeric private chat ID for the channel's `chat` parameter and put the bot token on
standard input. The daemon retrieves it from the channel's existing credential-store entry.
Use a bot whose updates are available for this daemon to consume.

Add one table to the daemon configuration and restart. The IDs below are synthetic.

```toml
[daemon.telegram_bot]
identity = "work"
channel = "ops"
chat_id = 123456789
sender_id = 123456789
```

The channel's chat must match `chat_id`. A new message must come from a private chat with
that ID and from the numeric user ID in `sender_id`. Both checks apply even when the two IDs
have the same value. Remove the table and restart to return to outbound-only operation.
Removing or replacing the live channel also stops the inbound worker when it next checks the
channel. Add the replacement before restarting. A reply already in flight can finish.

| Command | Reply |
| --- | --- |
| `/help` | The available commands |
| `/queue` | Board column counts for up to 20 repositories of the configured identity |
| `/status` | Counts by the recorded state of items in the identity database |
| `/tokens` | Token counts for recorded messages in that database, or usage unavailable |
| `/chart 1h` | Recorded token usage over the last hour |
| `/chart 24h` | Recorded token usage over the last 24 hours |

Send one command per message. Text replies are capped. Usage covers local records, so it can
be partial when ingestion or a provider's usage reporting is incomplete. The worker uses its
typed read paths directly and has no daemon operator credential.

The chart sums the same five token categories as `/tokens` for the selected rolling range.
It has up to 24 bars over equal time intervals, oldest first. An interval without records
leaves a gap. A range without records gets a plain-text usage-unavailable reply.

Telegram receives a standalone SVG document named `usage.svg` (`image/svg+xml`) and a short
plain-text caption with the number of messages and total tokens. Open the downloaded SVG
in a browser or SVG viewer. The daemon generates the SVG in memory using the Rust standard
library and uploads it as multipart form data with the existing `ureq` HTTPS client.
[Telegram Bot API `sendDocument` documentation](https://core.telegram.org/bots/api#senddocument)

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
