# Rules of an unattended card

A card on the board "AI" whose `## Rules` section says "The rules of `docs/unattended.md`
apply" runs under the rules below, as they stand at the commit its session starts from. The
card's own `## Rules` lines come after these and win over them. Before 2026-11-28 every card
carried these lines itself; one file means a change of a rule (the registration of mutants, for
example) is one commit, not an edit of every queued card.

- You cannot read GitHub from the session (`gh` answers 401 there by design, #139): everything the card depends on is quoted in it or in this file. Read the card in full first. Follow the style of the crate you touch (module docs, test names as sentences, `// Mutant (`name`): ...` comments at the mutated line).
- Register each mutant by creating `xtask/mutants/<the card's number>.toml` (one `[[mutant]]` per mutant; see `xtask/src/mutants.rs`'s module doc for the keys; `test`: the test that goes red; `platform` only when it is truly platform-only). Switch it on in the code with `cfg!(mutant = "<name>")` or `#[cfg(mutant = "<name>")]`; never edit `Cargo.toml` for a mutant. Then watch it go red: `cargo xtask mutants <name>`. The runner deletes the mutant's build, `target/mutants/<name>` (0.1-4 GB), once it is judged; `--keep` keeps it for a rerun.
- Before you finish: `cargo fmt --all`, `cargo clippy -p <each crate you touched> --all-targets -- -D warnings`, `cargo xtask check-deps`, `typos` (CI's policy job spells test names and keys too: write an intentionally unknown key as a real word, such as `efforts`, not a misspelling), `cargo test -p xtask`, and the tests of the crates you touched. For `bosund` that is the fast layer, `cargo nextest run -p bosund -E 'not test(/^executor::tests::/)'`, the scene modules you touched or added (`-E 'test(/^executor::tests::<module>::/)'`) and the red tests of your mutants, never the full suite: it takes about 20 minutes, and it runs on master after landing.
- Change files with the Edit or Write tool rather than a heredoc into a file or an interpreter (`python - <<'EOF'`, `cat > f.rs <<EOF`): Edit and Write are byte-exact and leave a reviewable diff. The Bash channel (Git Bash, MSYS2) halves every run of backslashes before bash sees the text; `.claude/hooks/bash_spool.py` runs any command that holds `\\` from a temp file so it arrives intact, and refuses the command if it cannot.
- Everything you read stays in the context of every later turn, and the context is most of a card's cost: read the lines the card cites (`Read` with `offset`/`limit` around "near line N", `grep -n` first), not whole files, and never `cat` a source file or `sed -n` hundreds of lines. Keep command output short (`| tail -n 30`, `-q`, `grep -E` for the result lines).
- A command that may take more than a few minutes runs with `run_in_background`; wait for its notification and read its output once. Never poll an output file in a sleep loop, and do not use `Monitor` to wait for it: the notification comes by itself. The repository's PreToolUse hook (`.claude/hooks/test_guard.py`) refuses an unfiltered `cargo test` over bosund or the workspace, the full suite in the foreground, and such loops.
- Tests: follow the `## Tests` section of `CLAUDE.md` (cargo-nextest, #234).
- For `bosun-cli` run only its unit tests: `cargo test -p bosun-cli --bin bosun`. Never run its `tests/install.rs` (it registers a real scheduled task, #117), and never run the whole workspace's tests without nextest's default filter.
- Tests work only in `tempfile` directories. Never touch `%LOCALAPPDATA%\bosun`, the default bosun endpoint, the OS credential store outside a test double, or another repository.
- Never run `git worktree`, `git branch`, `git stash`, `git config` or `git update-ref` in this checkout itself (only inside temp repositories your tests create): the daemon's guards treat a moved ref or a changed git config as tampering.
- Never kill a process by name; kill only pids your test spawned.
- `.github`, `deny.toml`, `rust-toolchain.toml` and `mise.toml` are protected: do not edit them. Use only dependencies already in `Cargo.lock`.
- After adding or changing any `sqlx::query!`/`query_as!`/`query_scalar!` or a migration: `mise exec -- cargo xtask sqlx-prepare`, and commit the cache (`--check` must pass). A change of a protocol type in `bosun-api` needs `cargo xtask gen-api` (`--check` must pass).
- Run the tests you touch as the verdict does: `GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 cargo test ...` (git then has no identity; a test that needs one sets it in its own temporary repository).
- The machine is low on memory: never run two cargo commands at once.
- Run cargo only from the repository root and never set `CARGO_TARGET_DIR`: a build below the root (a crate directory, a relative target dir) leaves a `target/` there, and the daemon refuses the attempt for new ignored files (#257's first attempt).
- Commit with a message that says what changed and why. One commit per numbered part is welcome.
- Check that each mutant is registered before you finish: `git grep -q "<name>" -- xtask` must
  find it (a card's verdict checks it that way).
