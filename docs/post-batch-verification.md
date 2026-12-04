# Post-batch verification

Add a trusted shell command to the daemon TOML to enable post-batch verification for one repository.

```toml
[repo.demo.post_batch]
command = "sh 'C:/tools/demo-full-check.sh'"
timeout = "45m"
```

Omit the table to keep the feature off. The recipe uses `repo.demo.verdict.shell` or the usual
verdict shell. Its timeout defaults to 30 minutes and accepts positive durations up to two hours.
Checkout preparation and the final revision check each have a five-minute timeout.

Bosun remembers exact commits when its executor confirms a local landing while the recipe is
enabled. After a successful poll sees neither active work nor open cards in Ready, In progress or
Verify, it admits one check for the newest eligible commit in recorded landing order. Admission
also consumes the earlier pending landings in the same transaction. An unreadable queue defers
admission. Opening a pull request, manually committing between ticks and enabling the feature
after a landing leave the list unchanged.

For in-place work, the session's recorded commit must still be at HEAD on its claim branch and
carry that item's trailer when the executor finishes landing.

The recipe starts in a disposable, detached checkout of the recorded commit with its own Git
object storage. Bosun confirms the revision before the recipe and again before recording a pass.
Bosun removes the clone's remote before running the recipe and leaves submodules and Git LFS
payloads unmaterialized.
The process inherits the executable search path and basic Windows system variables. It gets fresh
home and temporary directories and Git settings that disable machine and user configuration,
replacement objects and credential prompts. Use only commands and toolchains you trust to run
under the daemon's OS account.

With `worktree.shared_build` configured, the verifier acquires that build directory's exclusive
lease from the same manager that grants it to attempts. It supplies the configured directory
variable unless that name is already reserved by the verifier's environment. If the resource is
busy, Bosun polls the queue again before retrying. Without a shared build, the check can build in
its own checkout.

New Ready or active work observed at the next poll interrupts a running check before the loop
claims the new item. A scheduler hold such as a pause or kill switch, an accepted configuration
reload, or graceful shutdown also interrupts the check. The process tree stops before the loop
proceeds. At daemon startup, any check left queued or in progress becomes interrupted. Failed
and interrupted checks consume their admission. A landing recorded after admission remains
eligible on the next successful idle poll.

Windows Job Objects also terminate the tree on abrupt daemon exit. On Unix, use graceful
shutdown before restarting to stop the entire process group.

The local daemon RPC method `status.batch_check` reads the result.

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "status.batch_check",
  "params": { "identity": "sandbox", "repo": "demo", "commit": "<full Git object ID>" }
}
```

The response includes `check` for the requested commit, `last_attempt`, and
`last_successful_commit`. The exact commit's check can be queued, in progress, passed, failed or
interrupted. Skipped predecessors acquire no check result. A batch result applies only to the
tested commit, so a failure cannot identify which landing introduced the problem. Failures
report a bounded diagnostic such as the exit code or timeout. The daemon discards recipe output.

Use the local RPC method `status.batch_check_current` with a required `identity` and `repo`
to observe the full commit ID of the repository's local landing tip. The result has a typed
`state` of `disabled`, `unknown_tip`, `unchecked`, `skipped` or `checked`. A checked tip
has an exact `check` with its lifecycle state, including `interrupted` when the attempt
could not finish. The latest attempt and the last successful commit remain visible as
history, including when the local tip is unavailable.

In the dashboard, select a repository in Progress and open **Full post-batch check**. The panel
shows whether a recipe is configured, the local landing tip and its exact result, and the latest
attempt with its timestamps and duration when recorded. The local tip comes from `landing.target`
when configured and from the checkout's `HEAD` otherwise. If Git cannot resolve that ref locally,
the daemon still shows the stored history. The last passed commit appears separately when it
differs from the current tip. The dashboard displays abbreviated IDs with the full IDs on hover.

The dashboard's `status.overview` read accepts `progress_repo` within the requested identity. Its
`progress.batch_verification` contains `enabled`, `current_commit`, `check`, `last_attempt` and
`last_successful_commit`. The two attempt fields use the same `BatchCheckView` as
`status.batch_check`, with `null` for unavailable values. The duration shown in Progress is the
difference between the recorded start and end times.

## Outbound notifications

Include `repo_batch_result` in the explicit event list of an outbound channel, for example with
`bosun notify add ... --events needs_you,repo_batch_result --identity sandbox`. Existing channels
keep their saved subscriptions. The usual CLI defaults still apply when `--events` is omitted.
Telegram command allowlists do not subscribe anyone to notifications.

A notice shows the repository label and whether the check passed, failed or stalled. Timeouts
are failures. An interruption, including recovery on daemon startup, reports a stalled check.
The notice includes elapsed verification time when the daemon observed the check end. The result
and the outbox rows commit together. Each subscribed channel gets one outbox row per repository,
exact landed commit and reported status. A retry with the same commit and status reuses that
key even after delivery or restart. A different status, such as a pass after an interruption, gets
its own row. Subscriptions apply at completion, so subscribing later does not replay past checks.
Pending rows use the channel's usual delivery and retry policy.

## Private pilot on a Windows host

Run the pilot from the source checkout in PowerShell. The scenario creates its configuration,
databases, local board and repositories under disposable Windows temporary paths. It uses a
fake agent, a fake notification sink, a temporary loopback web listener and a private local
endpoint for stdio MCP. Both Git stores use synthetic origin URLs on `pilot.invalid` for the
identity check and disable Git's HTTPS transport. The fixture needs no live credentials or
configuration.

```powershell
cargo nextest run --locked -p bosund --features web -E 'test(/executor::tests::.*two_repository_pilot/)'
```

1. Start with two independent repositories, `demo` (A) and `sibling` (B), under the same
   operator identity. Record both starting tips and B's existing worktree inventory. Keep A's
   starting tip under the local `pilot-rollback` ref. A separate identity has its own database,
   one synthetic inbox card and a separate fake notification subscription.
2. Opt A in to a recipe that checks for the two fixture files and records the tested commit.
   Queue two one-file cards in A for local landing and pause B with one Ready card. Hold the
   second verdict open long enough to confirm the first landing has no check or notification.
   Release it and require one passing check of A's final tip while B's card is still Ready.
   Confirm B's tip and worktree inventory match the snapshot, and A's attempt worktrees have
   been removed.
3. Read Progress over the fixture's loopback web RPC. Select A to see its exact result and B
   to see its own tip with empty batch history. Check the same scoping with the local
   `status.batch_check` RPC. Call `board_page_cards` over the local stdio
   MCP host with each repository explicitly selected and compare the returned card IDs. The
   repository argument selects among the identity's repositories. The daemon reads from the
   named identity's store, and the MCP host fixes that identity at launch. Confirm the other
   identity's synthetic inbox card is visible in its own scope and unavailable in A and B's
   scope.
4. Resume B for one local landing with no recipe configured. Confirm B's worktree closes, its
   existing operator worktree survives, and the fake sink has only A's batch notice. Stop both
   loops after these observations. Stop at the first unexpected landing, check, notice, or
   worktree change before releasing any remaining queued work.

For rollback, stop the fixture loops and retain A's `pilot-rollback` tip and the recorded B
baseline for comparison. A fresh checkout from the rollback ref restores A's pre-batch files
inside the disposable fixture. Discard both temporary roots with their local board and stores
to reset the pilot completely.

The registered mutant reads A's batch history when a batch status request selects B. The
assertion that B's batch history is empty must fail with that mutant enabled.
