# Fixtures

Synthetic inputs for tests. The repository is public: nothing here comes from a real session,
machine or repository. `cargo xtask lint-fixtures` (#16) enforces the templates below on every
file except Markdown and runs in CI; anything that does not match fails.

## Templates

| What | Template | Example |
| --- | --- | --- |
| UUID-shaped ids (session ids, record `uuid`, `parentUuid`, `promptId`, `leafUuid`, the id of a `<synthetic>` message) | `00000000-0000-4000-8000-` and 12 digits | `00000000-0000-4000-8000-001100000000` |
| Message, response, request and tool-use ids | `msg_`, `resp_`, `req_`, `toolu_` or `srvtoolu_`, 16 zeros, 8 digits | `resp_000000000000000014100001` |
| Codex exec item ids (`item.id`) and rate-limit buckets (`limit_id`) | `item_` and a counter; `codex` or `codex_<name>` | `item_3`, `codex` |
| Sub-agent ids | `a`, 8 zeros, 8 digits | `a0000000003100001` |
| Timestamps | January 2000, UTC, milliseconds | `2000-01-01T00:00:01.000Z` |
| Epoch milliseconds (`startTime`) | within January 2000 | `946857600000` |
| Paths (`cwd`, `file_path`, `path`, repository roots, any absolute path in text) | under `/fixture` or `C:\fixture` | `/fixture/repo-a/src/lib.rs` |
| Project directories | Claude Code's encoding of a synthetic cwd: `-fixture...` or `C--fixture...` | `-fixture-repo-a` |
| E-mail addresses | at `example.com`, `example.org`, `example.net` or `example.invalid` | |

Transcript files are named after template ids. The layouts below give each provider's filename.
A field named like an id (`id`, `uuid`, `*Id`, `*_id`, `*Uuid`, `session`, `agent`) must hold a
template id even when its value does not look like a real one, and a 13-digit number (real
epoch milliseconds) or a `~/` path anywhere fails.

The digits of the ids in `claude/` are allocated by case so that they read back: a session id
ends in `0` + case number (2 digits) + session number + zeros; record uuids start their last
group with `1`, message and request ids end in case, session, `000`, message number; tool-use
ids in case, session, `900`, call number. Timestamps use the case number as the day.

## `claude/`: Claude Code transcripts

One directory per case, in the layout of #3 ("Claude Code transcript format"):

```
claude/<case>/
  projects/<project>/<session>.jsonl
  projects/<project>/<session>/subagents/agent-<agent>.jsonl
  projects/<project>/<session>/subagents/agent-<agent>.meta.json
  repos.json      {"roots": [...]}: the repository roots messages are attributed to
  expected.json   the sums, computed by hand from the design of the case
```

`expected.json` has the shape `recount` prints (documented in `crates/recount/src/shape.rs`):
per context window (a main transcript, or a sub-agent with its `agent` id), per repository
(`null` for a cwd under no root) and in total, the message count and the five categories of
#3: `input`, `cache_write_5m`, `cache_write_1h`, `cache_read`, `output`. It is the independent
oracle: it is written by hand from the case's design and never copied from a program's
output. `recount` over each case must equal it (`cargo test -p recount`).

Token counts are small and distinct so the sums can be checked by eye. Messages reused across
cases: `M1` = (input 1, 5 min 20, 1 h 300, read 4000, output 50000), `M2` = (6, 70, 800, 9000,
10), `M3` = (2, 30, 0, 5000, 600), `M4` = (3, 0, 400, 6000, 700), `M5` = (4, 50, 0, 7000, 80).

| Case | What it holds | Why the sums are what they are |
| --- | --- | --- |
| `split-message` | `M1` written as three records (thinking, text, tool_use; output 10000, 30000, 50000), then `M2` | `M1` counts once with its last, largest output: 2 messages, not 4 records |
| `fork-continue` | parent `…0022` (`M1`, `M2`, `continued-in`); continued session `…0021` (`derived-from` via `resume`) repeats `M1`, `M2` an hour later and adds `M3`; fork `…0023` (`derived-from` via `fork`) repeats `M1` two hours later and adds `M4` | a repeated id belongs to the file where it appears earliest, the parent, although the continued session sorts first; nothing doubles |
| `fork-tie` | original `…0101` in project `-fixture-repo-b` (`M1`, `M2`, cwd `repo-b`); fork `…0102` in `-fixture-repo-a` (`derived-from` via `fork`) repeats `M1` with the **same timestamp** and cwd `repo-a`, then adds `M3` | a timestamp tie goes to the smaller session id although the fork's file sorts first by path; equal usage records are told apart by the larger cwd, so `M1` counts in `repo-b` (#6, a tie found on a real history) |
| `subagent-cost-state` | main session (`M1` spawns an `Agent`, `M2`) and one sub-agent on Sonnet (2 messages, the first split in two records); two `cost-state` records at the end, the second the cumulative total of main plus sub-agent per model, the first smaller | the sub-agent is its own context window and adds to the total; `cost-state` is a cross-check, not a source |
| `cwd-change` | Windows paths; one session whose `cwd` moves `repo-a` → `repo-a\src` → `repo-b` → `repo-ab` → `repo-b\docs` | attribution is per message by prefix on whole components: `repo-ab` is under no root |
| `partial-last-line` | `M1`, `M2`, then a complete `M3` record with no trailing newline | the last line is still being written and is not counted |
| `skipped-records` | an unknown record type carrying a usage block; an `assistant` record whose `input_tokens` is a string and that repeats `M1`'s id with a larger output; an `assistant` record whose `message` is a string; a torn non-JSON line; known non-usage types | only well-formed `assistant` records count |
| `cache-and-models` | usage without `cache_creation` (all writes 5 min); a 1 h write; a `<synthetic>` message (zeros, uuid id); Haiku 5.5 with a 150 532-token prompt, over the 100k threshold; both kinds of writes | categories are taken field by field; the threshold matters to pricing, not to the sums |
| `resumed-cost-state` | case 11, day 11. Main session: `M1` on Opus, a `system` record and a `cost-state` of the first process (`startTime` 00:00); then the session resumes in a new process at 01:00 (`startTime` 01:00): `M2` spawns an `Agent`, a sub-agent on Sonnet (`M3`, `M4`) ends with a `cost-state` line of its own, the main transcript adds `M5`, a `system` record at 01:00:09 and the last `cost-state`; after it, at 02:00, a stale message with `M3`'s counts on Opus. The last `cost-state` names Opus as `claude-opus-5-5[1m]` with 500 cache reads more than `M2` + `M5`, Sonnet as `M3` + `M4`, and Haiku (input 100, output 50, no cost), which no transcript holds; it has no `totalCostUSD` | the sums count every message (4 main, 2 sub-agent); the provider's window is 01:00:00 to 01:00:09, the last timestamp before the line, so the check compares `M2`, `M5`, `M3`, `M4`: transcripts 29 755, provider 30 405, a difference of −650 (−2.1%), of which 150 is the absent Haiku and 500 the Opus remainder. The sub-agent's `cost-state` is not the session's check (#46) |
| `report` | for the report (#26, #27): searches and reads before the first write, the same file read twice in one session and again in a second session, a tool result with `is_error`, a compaction (`compact_boundary`, prompt size 8065 → 706) | plain sums; the case exists for the report's estimates |
| `shell-touches` | case 12, day 12, the twelve-runs fixture (#76, #44 A). One session of 13 messages (input 1, 5 min 10, read 1000, output 1 to 13), each a `Bash` call: twelve commands `sed -n '<range>p' src/lib.rs && python tool/check.py -- cargo test`, then `rustfmt --check src/lib.rs > /fixture/elsewhere/fmt.log 2>&1; cat /fixture/elsewhere/notes.md` | plain sums (13 messages); the case exists for the shell classifier: twelve execs of `tool/check.py` and no read of it, twelve reads of `src/lib.rs`, one unknown touch of it by `rustfmt`, and nothing of the files outside the repository |
| `new-record-types` | case 13, day 13 (#76). A user prompt, `M3`, and one line of each record type Claude Code began to write in late 2026 (`session-owner`, `permission-mode`, `atis-latch`, `api-request-shape`, `api-request-blob`, `api-request`, `tools-used`, `data-flow-records`, `file-history-delta`, `pr-link`, `frame-link`, `artifact-comment-monitor`, `artifact-autoreact-ledger`), with the top-level keys measured on 2026-11-30 and invented values; none carries a usage object | plain sums (1 message); the case exists to show the new types are known, yield nothing and count as no drift |

## `stub/`: a synthetic second provider

Not a real provider: a format invented to prove that the event model needs no new field for a
provider other than Claude (#6, #20). `bosun-ingest`'s `stub` module documents it.

```
stub/<case>/
  sessions/<session>.jsonl   one event per line: `start`, `turn` (one API message), `result`
  repos.json                 as for `claude/`
  expected.json              as for `claude/`, written by hand
```

Ids, timestamps and paths follow the templates above; the case number of `basic` is 91, its
day is 9.

| Case | What it holds | Why the sums are what they are |
| --- | --- | --- |
| `basic` | a `start`; a turn in `repo-a` that opens a file; a turn in `repo-b`, under no root, that runs a failing command; their results; an unknown `telemetry` event | 2 messages, one per repository entry; the unknown event is skipped |

## `adb/`: answers of an Android device over adb

Synthetic, from no real device: the standard output of the one shell script the daemon runs per
sample (`SCRIPT` in `crates/bosund/src/adb.rs`, #11 B), section by section after its `@@<name>`
lines. The serial of every case is `FIXTURE0001`. The script prints each thermal zone's type, not
its path, so no file holds a device path. The expected readings are in `crates/bosund/src/adb/tests.rs`.

| File | What it holds | Read as |
| --- | --- | --- |
| `sample.txt` | `Thermal Status: 1`; zones `cpu-0 41000`, `cpu-1 43500`, `battery 36100`, `skin 38200` (millidegrees), a `disabled` zone at -273000 and an `empty` one with no value; eight CPU frequencies up to 1804800 kHz; `MemTotal` and `MemAvailable`; battery level 82, temperature 361 (tenths of a degree), voltage 4123 | every metric; the disabled and empty zones left out |
| `sample-old.txt` | an older Android: `Can't find service: thermalservice`; zones in whole degrees (`battery 36`, `cpu 44`); two CPU frequencies; `MemTotal` only; battery level 15, temperature 402 | no thermal status and no `MemAvailable`, the rest read |
| `sample-cut.txt` | `sample.txt` cut after its `@@meminfo` section: the device went away mid-answer | lost: the answer has no battery section |
| `oscillating-battery.txt` | not an answer: one battery temperature in tenths of a degree per line, `419 421 418 420 417 405 399 421 410`, oscillating around a `hold` of 42 C (#11 B's heat policy, `crates/bosund/src/thermal/tests.rs`) | with `hysteresis = 2`: cool, hot from `421` to `405`, cool at `399`, hot again at `421`: three changes |

## `claude-stream/`: Claude Code headless output

The standard output of `claude -p --output-format stream-json --verbose`, one file per case, for
the runner's exit classification and live tail (#52, `crates/bosun-runner/src/claude.rs`, whose
docs say which shapes were observed and which are inferred). The case number is 52; the
session number (the digit after `052` in a session id, after `52` in a message or tool-use id)
is the file's number below; timestamps are on day 5. The fields are a subset of the real events:
the ones the runner reads, and enough around them to look like the real thing. The expected
class of each file, with its exit code, is the table in `each_fixture_classifies_as_expected`.

| # | File | What it holds | Class |
| --- | --- | --- | --- |
| 1 | `normal-end.jsonl` | init, a Bash call and its result, an allowed rate-limit event, a text, a successful result | ok with exit code 0 |
| 2 | `limit-reset.jsonl` | a rejected rate-limit event with `resetsAt`, a `rate_limit` API error (429), an error result | limit, reset 2000-01-01T06:00:00Z |
| 3 | `limit-legacy-reset.jsonl` | a `rate_limit` API error whose text is `Claude AI usage limit reached\|<epoch s>` | limit, the same reset |
| 4 | `limit-no-reset.jsonl` | a rejected rate-limit event without `resetsAt`, a limit text without a time | limit, no reset |
| 5 | `auth-expired.jsonl` | an `authentication_failed` API error (401), an error result | auth |
| 6 | `crash-torn.jsonl` | a Bash call, then the stream stops in a torn line | crash |
| 7 | `crash-error-result.jsonl` | only an `error_during_execution` result (resuming an unknown session) | crash |
| 8 | `permission-denied.jsonl` | a `git push` refused by the deny list (`permission_denied`, an error tool result), then a normal end | ok |
| 9 | `question-text.jsonl` | a normal end whose final text asks a question and says "I am done" | ok: text is never a question |
| 10 | `background-out.jsonl` (#0) | a background command that finishes, a background agent still live at the end, an ambient task | ok |
| 11 | `overloaded.jsonl` | init, a Bash call and its result, an allowed rate-limit event, an API error with status 529 and `overloaded_error`, an error result with 529 | overloaded: retried soon, not a window limit |
| 12 | `rate-limited.jsonl` | the same with a `rate_limit` API error (429, `rate_limit_error`) and an error result with 429; the only rate-limit event is allowed | rate limited: a short rate limit, not a window limit |

Files 11 and 12 are case 53: their ids carry `053` (`53` in a message or tool-use id) where the others carry `052`, with sessions 1 and 2; their shapes are inferred, not observed.

## codex/

Synthetic rollouts, in the layout of Codex CLI 0.172.0.

```
codex/<case>/
  sessions/2000/01/<dd>/rollout-2000-01-<dd>T00-00-00-<thread uuid>.jsonl
  repos.json      repository roots, as for Claude, in cases that bill
  expected.json   hand-written sums per window, repository and model, and in total, in cases that bill
```

| Case | What it holds | What bills |
| --- | --- | --- |
| `two-turns` | Day 14. Two responses on Sol in repo-a, then one on Terra in repo-b. The file includes a token count event, a response item, world state, an unknown record with usage, and a fourth response without its final newline. | Three responses. Each contributes its own uncached input, cache reads, cache writes and output. |
| `no-context` | Day 15. One usage record before a turn context and one after it. | The first is a gap. The second bills on Sol in repo-a. |
| `limits` | Day 16. Four token counts for the `codex` bucket. Both windows first have resets, then the 10,080-minute window moves to primary at 41% with a null secondary. The third count has null rate limits. The last carries limits alone, reporting 100% for 300 minutes with no reset. | No usage records. The store keeps the latest sample of each length. |

## Codex CLI 0.172.0 runner fixtures

Captured on Windows with `codex exec --json` (#299, its comment "Card 0: probes on Windows"),
then scrubbed onto the templates above: thread and turn ids are template UUIDs, paths are under
`C:\fixture`, times are in January 2000, the local time of a limit's message is `1:00 AM`.
The refusals came from a loopback mock of the Responses endpoint with retries off, the rest
from a real session.

| File | What it holds |
| --- | --- |
| `codex-stream/fresh-mcp-call.jsonl` | a fresh turn that calls the `bosun` MCP server's `ask_question` (an `mcp_tool_call` item) |
| `codex-stream/fresh-sandbox-denial.jsonl` | two shell commands; the second, `git add`, fails on the linked worktree's `index.lock` (`command_execution`, `status: failed`) |
| `codex-stream/resume.jsonl` | `exec resume <thread> -`: the same `thread_id`; `turn.completed.usage` is cumulative over the thread |
| `codex-stream/limit-with-reset.jsonl` | a window limit with a reset: exit 1, `error`, then `turn.failed`; the reset is only in local time |
| `codex-stream/limit-without-reset.jsonl` | a window limit without a reset |
| `codex-stream/throttle.jsonl` | a plain 429 after the retries |
| `codex-stream/overload.jsonl` | a 503 |
| `codex-stream/unauthorized.jsonl` | a 401 (API key) |
| `codex-stream/startup-failure.stderr` | stderr of a run that failed before any event (stdout empty, exit 1) |
| `codex-stream/resume-unknown-thread.stderr` | stderr of a resume of a thread with no rollout (stdout empty, exit 1) |
| `codex-stream/recovered-error.jsonl` | synthetic, not captured (#308): a turn that reports a transient 503 in an `error` event, recovers and completes (exit 0) |
| `codex/rollout-limit-with-reset.jsonl` | the rollout of `limit-with-reset`, trimmed to `session_meta`, `task_started`, the `token_count` with `rate_limits` (the reset in epoch seconds: `2000-01-02T01:00:00Z`) and `task_complete` |
