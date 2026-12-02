# Workspace cleanup inventory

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

An explicit cleanup would need a fresh ownership and activity check at the time of
removal, serialized with claims, recovery, and lease changes. It would also need to
revalidate the canonical workspace boundary and the identity of each filesystem
entry, verify matching checkout and admin records, and check both dirty state and
reachability against the current target. Any proposed ref removal would require its
own proof that the ref still has the verified value and that no retained work depends
on it. The report is a point-in-time observation and grants no authorization to remove
files or refs.
