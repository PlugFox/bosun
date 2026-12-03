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
