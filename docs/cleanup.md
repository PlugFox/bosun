# Workspace cleanup

Run `bosun --identity NAME cleanup` to inventory the configured worktree roots of one
identity. Use `--repo NAME` to limit the report to one repository. If you supply only
`--repo`, the CLI uses the identity bound to that repository in the local configuration.
Use `--format json` for structured output. Local clients can use `cleanup.inventory`
with an identity and an optional repository name.

The inventory is a dry run. It reports the age and assessment of each path and shows the
last size recorded in the ownership ledger when available. Age is measured from the
recorded end or creation time, or the filesystem modification time when there is no
record. It checks the immediate entries of the configured workspace and its clone's
worktree admin directory. It checks files only in ledger-owned checkouts with matching
Git admin metadata, using the index to limit directory traversal. A build output or
other extra file in such a checkout makes it dirty. Shared build roots, user checkouts
and neighboring configured workspaces are excluded.

A candidate is a clean checkout whose commit is reachable from the current local
landing target, a stale Git admin entry meeting the same history check with a clean
index and missing checkout, or an empty directory corroborated by the quarantine
marker and ledger. Active or retained work, leases, local changes, unmerged commits,
and paths whose ownership or boundaries cannot be established are protected. The
inventory reads the user's landing ref and compares its commit in the clone. If this
comparison cannot be made from local evidence, the entry is protected.

On Windows, inventory can show an ID for an empty quarantined directory backed by a
retained ownership row and a matching quarantine marker. Apply one ID from the preview:

```sh
bosun --identity NAME cleanup --repo REPO --candidate ID --apply
```

`--apply` confirms removal. The local method `cleanup.apply` takes `identity`, `repo`,
`candidate_id` and `confirm` (which defaults to `false`). The result reports removal
or a refusal for that one candidate. IDs are stable for an unchanged observation until
the daemon restarts. Run inventory again after a restart.

The daemon rechecks the ownership row, activity, leases, process registrations, Git
history, the workspace boundary and the directory and marker identities under the
workspace's claim and sweep locks. Windows removes the verified directory by handle
only if it is empty. The ledger records the removal and the quarantine marker is
retained. A consumed or replaced candidate ID is refused. Git admin entries and clean
worktrees remain visible in inventory. This command applies only to empty quarantine
directories. On other platforms, inventory remains available and apply is refused.

In the dashboard, open **Workspace cleanup** from the selected repository, or use
**Cleanup** and choose a repository. Select eligible entries to add them to a read-only
plan. The summary totals the recorded bytes of the selected entries and counts selected
entries with unknown sizes separately. The inventory still shows every entry and groups
the exclusions by reason. Recorded sizes are ledger observations and can predate
quarantine. Removing an empty directory frees only its filesystem allocation.

Use **View plan preview** to review the selection and **Copy plan** to copy the text.
The dashboard shows when it last refreshed the inventory. Switching repositories clears
the plan. If a refresh fails or a selected candidate changes, the plan expires and the
selection is cleared. A successful refresh preserves selections whose path and candidate ID
still match.

On a Windows daemon, **Preview removal** shows the path, age and recorded size of a
verified empty quarantine directory. **Confirm removal** submits that observation's
opaque ID for the selected repository through an authenticated browser session. The
daemon repeats the same checks as the local command. If the observation changed, close
the preview and refresh the inventory. After removal, the dashboard refreshes that
repository's inventory.
