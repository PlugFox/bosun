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
flight, and `bosun card` to create, edit and inspect cards on an identity's board.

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

`board_list_cards` reads visible cards, with optional `repo` and `column` filters.
`board_show_card` takes `card` (for example, `12` or `"C-12"`) and returns the card's details,
including its `blocked_by` dependencies. Both results include the identity selected on the
command line. The board server exposes only these two reads and requires
`BOSUN_AGENT_CREDENTIAL` to be unset, even if its value would be empty. Its reads use the
daemon's local access checks without an operator token.

The runner starts a separate `bosun-mcp --item …` server for each agent session. That server
authenticates with `agent.hello` using its session credential and exposes the session's
reporting tools and, when configured, `commit`.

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
