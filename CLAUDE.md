# bosun

A per-user daemon that runs coding agents unattended against a kanban queue of fully specified
tasks, across repositories, providers (Claude, Codex, agy) and identities (personal and work).
Rust monorepo: the daemon core, the CLI and the ratatui TUI first; the TypeScript + SolidJS web
dashboard and the MCP server later.

Talk to the user in Russian in an interactive session. Code, comments, docs, issues, commits,
and everything a card session writes (its summary, questions and notes to the board): English.

**Status: design.** The design is the GitHub issues, not files in this tree: #1 is the vision and
the architecture (pinned), #2–#5 and #12 are the cross-cutting contracts, #6–#11 are stages 0–5.
Read the issue a task touches (`gh issue view N`) before changing code; when a decision changes,
edit the issue body or comment on it, so the issues stay the single copy of the design.

The work queue is the private board "AI" (a GitHub Projects v2 user project). Columns: Backlog,
Ready (only the user moves cards here), In progress, Verify, Done, Needs you.

## Rules
- `AGENTS.md` exists for Codex and only points back here and to `docs/unattended.md`: change a
  rule here or there, never by copying it into `AGENTS.md`.
- The repository is public: no real transcripts, paths, issue text from other repositories,
  tokens, or personal data in code, fixtures or docs. Fixtures are synthetic or scrubbed.
- Identity isolation is a design invariant (#2), and it applies to working on bosun too: act on
  GitHub only as the identity that owns this repository (see CLAUDE.local.md).
- A green check is green for the wrong reason until you have watched it go red: every acceptance
  item has a mutant (see the issues).
- Consult Fable for architecture and plan decisions; verify what it claims.
- Windows is the development machine and the first platform a feature must work on.
- A card's unattended session follows `docs/unattended.md`; a change to those rules is a commit
  there, never an edit of every queued card.
- Finished work lands on master after the local checks pass; GitHub CI runs after the fact and is
  not waited for. Its result (the only Linux coverage) is read before the next run.

## Editing on Windows
The Bash tool reaches Git Bash through a Windows command line, and MSYS2 halves every run of
backslashes on the way (measured 2026-11-29: `'a\\b'` arrives as `a\b`, a `<<'EOF'` heredoc
too; croft's D-059). `.claude/hooks/bash_spool.py` (a PreToolUse hook) repairs it: a Bash
command that holds `\\` is written byte-exact to a temp file and sourced from there, so heredocs
and backslashes arrive intact (`python .claude/hooks/bash_spool.py --self-test`). Files still
change through Edit or Write by preference: they are byte-exact and reviewable as diffs.

## Tests
The runner is cargo-nextest, configured in `.config/nextest.toml`: the bosund scenario tests
(`executor::tests::*`) share the bounded group `scenes`, and the helper binaries are built once
per run.
- Iterate on the touched module's tests only. The fast layer is
  `cargo nextest run -p bosund -E 'not test(/^executor::tests::/)'` (or
  `cargo test -p bosund -- --skip executor::tests`).
- The full bosund suite (`cargo nextest run -p bosund`, about 20 minutes) never runs in a card
  session (`docs/unattended.md`). It runs on master once per batch of landed cards, while no
  card runs, in the background (`run_in_background`, then wait for the notification), and its
  result is read before the next run, as CI's is. On red, rerun only the failed tests at each
  commit of the batch.
- `.claude/hooks/test_guard.py` (a PreToolUse hook) refuses an unfiltered `cargo test` over
  bosund or the workspace, the full suite in the foreground, and sleep loops polling a
  background command's output; `python .claude/hooks/test_guard.py --self-test` tests it.
- A scenario test that fails on a timed-out wait is rerun alone first, not the whole suite.
- Never run `crates/bosun-cli/tests/install.rs`: it registers a real scheduled task (#117).
  nextest's default filter leaves it out of `cargo nextest run --workspace`.
