"""PreToolUse guard for test commands (#234).

Measured over 82 card sessions (2026-11-26..29): tests took 73 % of session time, the full
bosund suite alone 48 %, and 21 foreground test runs ended on the 600 s tool timeout without a
result. This hook refuses the commands behind that and names the command to run instead.

Refused, for the Bash and PowerShell tools:
- `cargo test` over bosund or the workspace without a test filter: it ignores nextest's
  `scenes` group (at most 4 scenes at once), so the scenes time out on their waits, and
  `--workspace` would run `crates/bosun-cli/tests/install.rs` (#117).
- the full bosund suite (`cargo nextest run -p bosund` or `--workspace` without a filter) in
  the foreground: it takes about 20 minutes, past the tool's 10-minute limit.
- a loop that sleeps while it waits on a background command's output file: the harness
  notifies when a background command ends.

Exit code 2 refuses the call and shows stderr to the model. Any parse failure allows the call:
the guard must never block work it does not understand. Run `python test_guard.py --self-test`.
"""

import json
import re
import shlex
import sys

# Flags of `cargo test` / `cargo nextest run` that take a value: their value is not a filter.
VALUE_FLAGS = {
    "-p", "--package", "--profile", "-j", "--jobs", "--test-threads", "--features", "-F",
    "--target", "--target-dir", "--bin", "--test", "--example", "--bench", "--color",
    "--message-format", "--manifest-path", "--config", "-Z", "--partition", "--retries",
    "--cargo-profile", "--exclude", "--tool-config-file", "--failure-output",
    "--success-output", "--status-level", "--final-status-level", "--hide-progress-bar",
}

FULL_SUITE = (
    "The full bosund suite takes about 20 minutes and is not run in a card session "
    "(docs/unattended.md). Run the fast layer, `cargo nextest run -p bosund -E "
    "'not test(/^executor::tests::/)'`, plus the scene modules you touched, `cargo nextest run "
    "-p bosund -E 'test(/^executor::tests::<module>::/)'`. Interactively, run the full suite "
    "with run_in_background and wait for its notification."
)
CARGO_TEST = (
    "`cargo test` over bosund or the workspace without a test filter runs the scenes without "
    "nextest's `scenes` group, so they time out on their waits; `--workspace` also runs "
    "bosun-cli's install.rs (#117). Use cargo nextest: `cargo nextest run -p bosund -E "
    "'not test(/^executor::tests::/)'` for the fast layer, or name the tests you need."
)
POLL = (
    "Do not poll a background command's output in a sleep loop: the harness notifies you when "
    "a background command ends. End the turn or do other work until the notification arrives, "
    "then read the output file once."
)


def segments(command):
    """The cargo test invocations of a shell command, each as a token list from `test`/`run`."""
    found = []
    for part in re.split(r"\|\||&&|[|;\n]", command):
        try:
            tokens = shlex.split(part, posix=True)
        except ValueError:
            tokens = part.split()
        for i, tok in enumerate(tokens):
            if tok in ("cargo", "cargo.exe") or tok.endswith(("/cargo", "\\cargo", "cargo.exe")):
                rest = tokens[i + 1:]
                while rest and rest[0].startswith("+"):
                    rest = rest[1:]
                if rest[:1] == ["test"]:
                    found.append(("test", rest[1:]))
                elif rest[:2] == ["nextest", "run"]:
                    found.append(("nextest", rest[2:]))
    return found


def scope(args):
    """(covers bosund or the workspace, has a test filter) for the arguments of one invocation."""
    packages, workspace, filtered = [], False, False
    i = 0
    after_dashes = False
    while i < len(args):
        a = args[i]
        if after_dashes:
            if a == "--skip" or not a.startswith("-"):
                filtered = True
            i += 1
            continue
        if a == "--":
            after_dashes = True
        elif a in ("--workspace", "--all"):
            workspace = True
        elif a in ("-E", "--filter-expr", "--filterset"):
            filtered = True
            i += 1
        elif a.startswith(("-E", "--filter-expr=", "--filterset=")) and a not in ("-E",):
            filtered = True
        elif a in ("-p", "--package"):
            if i + 1 < len(args):
                packages.append(args[i + 1])
            i += 1
        elif a.startswith("--package="):
            packages.append(a.split("=", 1)[1])
        elif a in VALUE_FLAGS:
            i += 1
        elif a.startswith("-"):
            pass
        elif a.startswith(("2>", ">", "<")) or "=" in a:
            pass
        else:
            filtered = True  # a positional test name filter
        i += 1
    return ("bosund" in packages or workspace), filtered


def verdict(tool_input):
    command = tool_input.get("command") or ""
    background = bool(tool_input.get("run_in_background"))
    for kind, args in segments(command):
        wide, filtered = scope(args)
        if not wide or filtered or {"--help", "-h", "--no-run"} & set(args):
            continue
        if kind == "test":
            return CARGO_TEST
        if not background:
            return FULL_SUITE
    loop = re.search(r"\b(until|while|for)\b", command) and re.search(
        r"\bsleep\b|Start-Sleep", command)
    waits_on_output = re.search(r"tasks[/\\]+\w+\.output|\.output\b|\.log\b", command)
    if loop and waits_on_output and not segments(command):
        return POLL
    return None


def main():
    try:
        event = json.load(sys.stdin)
        if event.get("tool_name") not in ("Bash", "PowerShell"):
            return 0
        reason = verdict(event.get("tool_input") or {})
    except Exception:
        return 0
    if reason:
        print(reason, file=sys.stderr)
        return 2
    return 0


def self_test():
    cases = [
        ("GIT_CONFIG_GLOBAL=/dev/null cargo test -q -p bosund 2>&1 | grep -E 'test result'", False, CARGO_TEST),
        ("cargo test -q -p bosund --bin bosund 2>&1 | tail", False, CARGO_TEST),
        ("cargo test --workspace", True, CARGO_TEST),
        ("cargo test -q -p bosund -- --skip executor::tests", False, None),
        ("cargo test -q -p bosund --bin bosund -- executor::tests::quarantine 2>&1", False, None),
        ("cargo test -q -p xtask 2>&1 | grep -E 'test result'", False, None),
        ("cargo test -p bosun-cli --bin bosun", False, None),
        ("cargo nextest run -p bosund 2>&1 | tail -8", False, FULL_SUITE),
        ("cargo nextest run -p bosund --profile agent", True, None),
        ("cargo nextest run --workspace", False, FULL_SUITE),
        ("cargo nextest run -p bosund -E 'not test(/^executor::tests::/)'", False, None),
        ("cargo nextest run -p bosund seven_items", False, None),
        ("cargo nextest run -p bosun-store -p bosun-heat", False, None),
        ("$env:GIT_CONFIG_GLOBAL='NUL'; cargo test -q -p bosund 2>&1 | Select-String 'test result'", False, CARGO_TEST),
        ("f=C:/x/tasks/b1.output; for i in $(seq 1 28); do grep -q exited $f && break; sleep 20; done; tail $f", False, POLL),
        ("until grep -q '^exit=' /tmp/bosund-full.log; do sleep 10; done", False, POLL),
        ("for i in $(seq 1 19); do bosun status | grep -q idle && break; sleep 30; done", False, None),
        ("grep -n sleep crates/bosund/src/executor/tests.rs", False, None),
        ("cargo xtask mutants mutant_x", False, None),
        ("cargo nextest run -p bosund --no-run", False, None),
        ("cargo nextest run -p bosund --help", False, None),
    ]
    bad = 0
    for command, background, want in cases:
        got = verdict({"command": command, "run_in_background": background})
        if got != want:
            bad += 1
            print(f"FAIL: {command!r} (background={background}): got {got and got[:40]!r}")
    print(f"{len(cases) - bad}/{len(cases)} passed")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(self_test() if sys.argv[1:] == ["--self-test"] else main())
