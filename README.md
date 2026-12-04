# bosun

A per-user daemon that runs coding agents unattended against a queue of fully specified tasks,
decides for itself whether each task is done, and accounts for every token spent.

**Status: design.** Nothing here runs yet. The design lives in the issues below; code lands
stage by stage.

## What it does

- Takes tasks from a board (GitHub Projects v2 first). You move a fully specified card to
  *Ready*; bosun moves it forward to *Done* or back to *Needs you* with the reason.
- Runs the agent headless (Claude Code first; Codex and others behind the same trait), one
  fresh session per attempt. The loop lives in the daemon, not in the agent.
- Decides "done" by running the task's own verdict command from a snapshotted definition. The
  agent never grades its own work.
- Ingests every session transcript, interactive ones included, and reports the real weighted
  bill per item, per commit and per file.
- Keeps identities apart: a personal and a work identity never share a token, an account, a
  database or a notification channel.
- Is a headless core with one local API. The TUI, the CLI, the web dashboard and the MCP server
  are all clients of it.

## What it is not

- Not a system service: it is a logon process of the user whose credentials it uses.
- Not a hosted product and not multi-user.
- Not a way around provider limits: one identity has one account per provider, and bosun never
  fails over between accounts.

## Design

| Topic | Issue |
| --- | --- |
| Vision, architecture, glossary, staging | #1 |
| Identity isolation and security | #2 |
| Storage schema and accounting | #3 |
| Local API, CLI, TUI, configuration | #4 |
| Queue trait and the Projects v2 backend | #5 |
| Monorepo layout, shared API types, toolchain, CI | #12 |

## Repository

A monorepo. `crates/` is a Cargo workspace: the daemon (`bosund`), the protocol types every
client shares (`bosun-api`), storage, queue backends, runners, the CLI (`bosun`) and the TUI
(`bosun tui`). `web/` is the TypeScript + SolidJS dashboard, built separately and embedded into
the daemon's release binary; its API types are generated from `bosun-api`. A plain
`cargo build` needs only the pinned Rust toolchain.

Use `bosun queue` and `bosun item` to inspect work, `bosun restart-item` to restart an item in
flight, and `bosun card` to create, edit and inspect cards on an identity's board. Use
`bosun cleanup` to [inventory worktree leftovers](docs/cleanup.md).

### Local board HTTP

For the SolidJS board, use Node **26.4.0** and npm **11.17.0**, pinned in `mise.toml`. Run these
commands from the worktree root.

```sh
mise exec -- cargo xtask web
cargo build -p bosund --features web
```

With the pinned tools already on PATH, use `cargo xtask web` directly. It runs `npm ci` from the
committed lockfile, checks the generated wire types and TypeScript, runs the board DOM tests, and
builds the Vite production bundle. The staging package, npm cache, `node_modules` and `dist`
live under the worktree's `target/web`. After changing the board RPC schema, run
`cargo xtask web --gen-wire` with the same tools and commit the updated `web/src/wire.ts`.

The `web` feature embeds `target/web/dist` at compile time. Set `BOSUN_WEB_DIST` for the Cargo
build to select an already-built bundle by absolute path or by path relative to the worktree
root. The feature build uses an embedded stub if the selected directory has no `index.html`.
The Rust-only and `--features web` builds work with Node absent. The binaries serve the compiled
files independently of the build directory.

Set the listening port in the `[daemon]` table.

```toml
[daemon]
web_port = 8055
# web_token = "<your own random web token>"
```

Start that `bosund` binary and open `http://127.0.0.1:8055/` for the board shell. The
listener binds only to IPv4 loopback. Set `web_port = 0` to let the OS pick a port, then read
the bound address from the daemon log. Removing `web_port` and restarting the daemon disables
it. Stopping the daemon also closes the listener.

Set `web_token` to reuse one random access token across daemon restarts. It accepts 32 to
256 ASCII letters, digits, dashes or underscores. Keep a configuration that contains a token
private and outside version control. With `web_token` omitted, the daemon generates a fresh
token at each start. Restart the daemon to apply port or token changes.

Run `bosun web-token` on the daemon's host under the same OS account. In PowerShell,
`bosun web-token | Set-Clipboard` copies it without displaying it in the terminal.
`bosun web open` opens the dashboard on its configured fixed port. Add `--print` to get
the loopback URL for a script.

Local clients can send JSON-RPC 2.0 to `POST /rpc` for `hello`, `card.list` and `card.show`.
Use `Authorization: Bearer <web token>`. The owner-only file has the operator file's path
with `.web-token` appended. By default it is `%LOCALAPPDATA%\bosun\operator\<pipe>.token.web-token`
on Windows and `<socket>.operator.web-token` on Unix. The daemon logs the path at startup
and removes the file on a clean stop.
Use `127.0.0.1:<bound-port>` as `Host` and `http://127.0.0.1:<bound-port>` as `Origin` when
sending that header.

In the browser, connect with the web token and a served identity. After a successful read,
the dashboard saves the connection in the browser profile's local storage for that address
and port. Use **Change connection** to forget it. A rejected token also clears the saved
connection. Use a browser profile you control, since the saved token can be read from it.
You can create a card in
Backlog, edit its title and body, or move it to Backlog or Ready. Choose a configured repository
when creating a card you plan to move to Ready. The board asks for confirmation before moving
to Ready and displays any lint findings from the daemon.
Open a card's **Card link** to find it directly in the connected identity. The preview shows
the current attempt, latest verdict and Needs you reason when the daemon has them.

**Cleanup** inventories the selected repository. Open it from **Repositories** or choose a
repository on the Cleanup page. Sort by age or recorded size and review protection reasons,
recorded sizes for removable candidates, and counts of candidates with unknown size. A Windows
daemon can remove a verified empty quarantine directory after you preview and confirm it.
Worktrees and stale Git admin entries remain read-only. See [Workspace cleanup](docs/cleanup.md).

The browser opens a 30-minute session at `POST /session` before its first write. Each write
uses the session cookie and the web bearer token, with the exact loopback origin and a JSON body.

The [repository settings API](docs/repository-settings.md) reads the selected repository's
defaults and supports previewing and applying typed edits with a revision check.

**Run analysis** uses the same `reflect.get` rollup as `bosun reflect`, scoped to the connected
identity and optionally one configured repository. The dashboard uses a rolling 24-hour or
7-day period ending at the browser's request time. The CLI defaults to 14 days ending at its
current time. Pass the displayed UTC bounds to `bosun reflect --since ... --until ...` and match
the repository filter to compare results. Both select attempts by start time, including the lower
bound and excluding the upper bound. Attempts without a recorded run have no provider group.
Attempts without a timing row appear in coverage but contribute no time samples. Timing and
usage figures cover the recorded attempt, including any portion after the end of the range.

Each provider group counts distinct items within that group. Items can appear under more than
one provider after a retry, so the dashboard keeps the groups separate. Step percentiles are
computed from per-attempt sums of each outermost step, including its repeated spans. Wall time
excludes parked time. Session tool figures follow the CLI's provider and parser coverage.
Select a group and a slowest attempt to see its recorded item ID and figures. **Completed cards**
counts each item once at its last successful Done transition in the range. It excludes manual
closures and imported Done cards without a recorded successful transition. It includes attempts
through the completion, outermost agent and verdict spans, and tokens in linked transcripts
reported through completion. The queue median uses items with a recorded move into Ready
or creation in Ready before the first claim. The dashboard reports the coverage of each median.
The authenticated web response accepts explicit ranges up to seven days and projects timing,
coverage, and eqv fields without tool command details.

Compare sanitized run summaries for the same synthetic cards and measure repeat-baseline noise.
[Offline paired-run comparison](docs/paired-run.md)

**Usage** shares the date and repository filters with Run analysis and adds a transcript provider
filter. Local transcript charts and the provider/model breakdown use the same message timestamps,
raw token categories and prices as the token reports. Today's pace and provider limits describe
the connected identity. Trend charts use UTC hours for the 24-hour range and UTC days for the
7-day range. Hover, focus or tap a bar for its interval, value and sample count, or open the
exact-values table below the chart.

#### Windows packaged smoke

Use the [Windows upgrade preflight](docs/windows-upgrade.md) to verify a staged package
and inspect a selected installation before an upgrade.

Build the Vite assets and the release executables from the same checkout. The smoke uses
Node's built-in SQLite module to seed synthetic history. The `synthetic-smoke` feature enables the
runner's explicit Bot API port argument. In that mode the daemon uses only the IPv4 loopback Bot
API, keeps notification credentials in memory and leaves outbox delivery stopped. It also supplies
an offline login probe for the synthetic Git host. The fixture's Claude command runs `fake-agent`
with a script for each of the two disposable cards.

```powershell
cargo xtask web
cargo build --locked --release -p bosund --features web,synthetic-smoke -p bosun-cli -p bosun-mcp -p bosun-proc -p fake-agent
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/board-smoke.ps1 `
  -BosundPath target/release/bosund.exe -BosunPath target/release/bosun.exe `
  -McpPath target/release/bosun-mcp.exe `
  -FakeAgentPath target/release/fake-agent.exe `
  -BrowserPath 'C:/Program Files/Google/Chrome/Application/chrome.exe' `
  -EvidenceDirectory target/board-smoke-evidence
```

The smoke uses two disposable repositories, two temporary identity databases, an isolated named pipe
and two OS-selected loopback ports. It compares the served HTML, JavaScript and CSS byte for byte
with `target/web/dist` (or `-WebDist`). It checks guarded placement, 276 Done cards across page
boundaries, report totals against the named-pipe CLI, settings preview and save, cleanup refusal,
and read-only MCP stdio page parity with HTTP. The fake Bot API checks replies to two admitted
senders, silence for a third, inline menu callback ownership and ACK, a weekly WebP chart, and a
single Backlog draft after confirmation. After a rejected send and a rate-limited poll, it checks
the web health counters.

After those checks, the runner resumes the two Ready cards in `demo`. It observes the first
short pass and the second card in Verify while full checking is still idle. It releases the
second verdict, observes the one full check go from Running to Passed, and matches the full
SHA reported by Progress against both Git HEAD and the SHA recorded inside the recipe. The
scoped read of `sibling` shows its own tip with empty verification history. The foreign identity
has no `demo` Progress. The runner stops its own processes and deletes the fixture before exiting.

Chromium uses a fresh profile at 1440×900 and 390×844. It opens bookmarked Board and History
scopes, exercises mouse, touch and keyboard gestures, keeps a modal draft on refused navigation,
and checks Progress, shared Model defaults, Notifications, Cleanup plan and the chart image.
After the fixture drains, it compares both recent passes and the full result with the daemon
read at both widths, including full commit IDs and timestamps. The evidence directory contains
`desktop-verification.png`, `narrow-recent-verifications.png`, `narrow-full-check.png`, and
`narrow-sibling-verification.png`. The narrow run follows the link from the now-empty Verify
column and switches repositories in Progress.
Omit both browser arguments for the CLI, MCP, HTTP and Telegram checks alone. Set both `TMP` and
`TEMP` to a writable directory whose ancestors the daemon can pin if the system temp directory
does not yield an inventory-issued cleanup ID. In an already isolated CI environment that cannot
start Chromium's nested sandbox, set
`BOSUN_BOARD_SMOKE_CHROMIUM_NO_SANDBOX=1` for the synthetic browser run.

Run the companion checks one at a time from the repository root. Each nextest invocation must
report executed tests and fails on an empty selection.

```powershell
$env:GIT_CONFIG_GLOBAL = 'NUL'
$env:GIT_CONFIG_NOSYSTEM = '1'
cargo nextest run --locked --no-tests fail -p bosun-cli -E 'binary(=bosun)'
cargo nextest run --locked --no-tests fail -p bosun-mcp -E 'test(/::board_follow_page_/)'
cargo nextest run --locked --no-tests fail -p bosund --features web,synthetic-smoke -E 'test(=web::tests::progress::progress_reads_five_completed_verdicts_even_after_landing)'
cargo nextest run --locked --no-tests fail -p bosund --features web,synthetic-smoke -E 'test(=web::tests::progress::progress_batch_checks_use_the_local_target_and_scoped_history)'
cargo nextest run --locked --no-tests fail -p bosund --features web,synthetic-smoke -E 'test(=executor::tests::batch_check::pilot::two_repository_pilot_lands_and_reports_only_in_the_selected_repository)'
cargo nextest run --locked --no-tests fail -p xtask -E 'test(=board_smoke::smoke_fixtures_reject_the_stub_and_mismatched_cards)'
cargo xtask mutants mutant_follow_smoke_skips_bot_reply_assertion mutant_next_packaged_smoke_skips_exact_batch_assertion
```

The exact-batch mutant proves that the scoped fixture test fails when the runner skips the
assertion against a forged full SHA with a matching prefix. The fixture also rejects a missing
exact result. The Telegram mutant tests the requirement for a matching Bot API reply. The
packaged fixture uses local synthetic agent runs, preview and cancellation for Cleanup, and
synthetic inbound Telegram.

For a manual viewport check, add `-ViewportSeconds 120` to the packaged smoke. Open the printed
loopback URL and enter identity `primary` and the web token from the temporary file whose path the
script prints. At 360 px and 768 px, check that the Status picker lists all six states with counts
and shows one list at a time. Open a Backlog card and use Back to board with the keyboard. Check
that focus returns to the card. At 1440 px, check that all six columns remain visible beside an
open detail pane. Type an unsaved edit, refresh the board, and switch widths to check that the
draft stays in the editor. Check that long titles and the editor fit and that focus is visible in
both color schemes. The disposable daemon closes when the interval ends.

### Board MCP for an interactive host

Add this stdio server to your MCP host, replacing `work` with the name of an identity served
by your local daemon. Use an absolute path for `command` if `bosun-mcp` is outside the host's
`PATH`.

```json
{
  "mcpServers": {
    "bosun-board": {
      "command": "bosun-mcp",
      "args": ["board", "--identity", "work"]
    }
  }
}
```

The server uses the daemon's owner-only named pipe or Unix socket. Add `--endpoint` and its
value to the argument array for an explicit endpoint. Otherwise the server uses
`BOSUN_ENDPOINT` when set, followed by the per-user default.

`board_page_cards` browses visible cards, including older Done cards. Pass `archived: true`
to browse archived cards. Optional `repo` and `column` filters narrow the board, and `search`
matches an exact card ID such as `"C-12"` or `"12"`, or a case-insensitive title substring.
The tool returns compact `rows` with card IDs, titles and board metadata, plus the matching
`total`. The `limit` defaults to 50 and accepts 1 to 100 rows. To continue, pass `next_cursor`
as `cursor` with the same filters and limit. The last page omits `next_cursor`. If a cursor
is rejected after a board change, query change or daemon restart, discard earlier pages and
call the tool without a cursor to start again.

`board_search_cards` takes an optional `query` (a card id such
as `12` or `C-12`, or text matched against titles without regard to case), optional `repo` and
`column` filters, and an optional `limit` (default 20, at most 50). It returns compact rows
(`card`, `repo`, `title`, `column`, `rank`) in board order, without bodies or history, plus
`has_more`, which is true when more cards matched than were returned. An empty `cards` with
`has_more` false means nothing matched.
`board_list_cards` reads every visible card, with optional `repo` and `column` filters.
`board_show_card` takes `card` (for example, `12` or `"C-12"`) and returns the card's details,
including its `blocked_by` dependencies. Card reads include the identity selected on the
command line.

`board_batch_status` takes a configured `repo` and reads its local landing tip. Pass a full
40- or 64-digit hexadecimal `commit` to read that exact commit. The result includes `commit`,
`state`, and the exact check's state and available timestamps under `check`. If the
repository has a recorded pass, `last_successful_commit` gives its SHA separately.

Board mode is read-only by default and requires `BOSUN_AGENT_CREDENTIAL`
to be unset, even if its value would be empty. Reads use the daemon's local access checks.
Each read, including one reconnect after a lost connection, has a 30-second deadline; after a
timeout the server drops the connection and the next read opens a new one.

Add `"--allow-backlog-create"` to the argument array to expose `board_create_backlog_card`.
It takes a `title` and `body`, plus an optional configured `repo` and an optional array of
`labels`. Omit `repo` to create an inbox card. The tool creates the card in Backlog on
the configured identity's board and returns its id as `card`. Only the human operator
places work in Ready.

For each create call the server reads the daemon's operator token from its usual file,
which can be overridden in the host environment with `BOSUN_OPERATOR_FILE`. The server
allows up to 30 seconds for the daemon exchange. If it cannot confirm the result of a write,
it returns a tool error. Use `board_list_cards` to check whether the card was created before
trying again.

The runner starts a separate `bosun-mcp --item …` server for each agent session. That server
authenticates with `agent.hello` using its session credential and exposes the session's
reporting tools and, when configured, `commit`.

## Notification setup and delivery status

Add a Telegram channel for one identity. Pass its bot token as one line on standard input.
The daemon stores it in the OS credential store.

```powershell
Get-Content .\telegram-token.txt | bosun notify add ops --kind telegram --param chat=-1001234567890 --identity work
```

In a POSIX shell, use `bosun notify add ops --kind telegram --param chat=-1001234567890 --identity work < telegram-token.txt`.
Use your channel's chat ID and your token source in place of the examples.

For read-only commands in a private chat, see [Telegram inbound mode](docs/telegram-bot.md).
Telegram channels send notifications only by default.

```text
bosun notify status --identity work
bosun notify test ops --identity work
```

`status` reads the configured channels and their outbox, with no delivery attempt. It also
supports `--format json`. Use `test` when you intend to send a test message immediately and
check whether the provider accepts it. This test message is outside the outbox.

- `no channels configured` means the identity has no live channel.
- `secret missing` means the channel exists and its credential-store entry is absent. Remove
  the channel with `bosun notify remove ops --identity work` and add it again via stdin.
  Removing a channel drops its pending notices.
- `pending` counts notices still in the queue. The oldest pending age shows how long the
  oldest has been queued. `next retry` shows the earliest stored retry deadline in UTC when
  pending notices have a retry scheduled. `rate_limited` records a provider rate limit.
- `sent` counts notices delivered through the outbox. `dropped` counts notices whose delivery
  ended. A `terminal` failure will receive no retry for that notice, and an `expired` notice
  aged out of the queue. The last failure is historical and can remain after a retry succeeds.
  Older retry records without a failure timestamp use the notice's queue time when comparing
  failures.

## Stages

| Stage | Delivers | Issue |
| --- | --- | --- |
| 0 | Accounting only: transcripts into the database, the correct bill | #6 |
| 1 | The loop: board, headless sessions, verdict, MCP server for agents, TUI and CLI | #7 |
| 2 | Worktrees, resource leases, process cleanup | #8 |
| 3 | Web dashboard, Telegram and webhook notifications | #9 |
| 4 | Limits across providers, more runners, many repositories | #10 |
| 5 | Further MCP tools, device thermals, propose-only supervisor, heat proposals | #11 |

## Platforms

Windows, macOS and Linux. Windows is the development machine, so it is the first platform a
feature must work on, not the last.

## Licence

MIT OR Apache-2.0.
