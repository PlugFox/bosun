r"""PreToolUse rewrite: run a Bash command that holds a run of backslashes from a file.

On Windows the Bash tool reaches Git Bash (MSYS2) through a Windows command line, and MSYS2's
parse of that line halves every run of two or more backslashes before bash sees the text
(croft's D-059; re-measured here 2026-11-29: `printf '%s' 'a\\b'` prints `a\b`, while a lone
`\n` or `\d` survives). No quoting prevents it, `<<'EOF'` heredocs included, so a Rust `"\\n"`
or a regex `\\d` written through a heredoc landed with one backslash less.

The hook sees the command as the model wrote it: the event arrives on stdin, not on a command
line. When the command holds `\\`, the hook writes it byte-exact to a file under the system
temp directory and replaces the command with `. '<file>'`, which has no backslash run to halve.
Sourcing runs it in the same shell, so `cd`, exports and the exit status behave as before; the
file is removed after the run (and files older than a day on any later run).

A command without a backslash run passes unchanged. If the file cannot be written, the call is
refused (exit 2) rather than run damaged. Any other failure allows the call untouched.
Run `python .claude/hooks/bash_spool.py --self-test`.
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time

SPOOL = os.path.join(tempfile.gettempdir(), "bosun-bash-spool")
MAX_AGE_SECONDS = 24 * 3600

REFUSAL = """This Bash command holds a run of backslashes, which the Bash channel (Git Bash,
MSYS2) halves on this machine, and .claude/hooks/bash_spool.py could not write it to a file
to run it intact. Change files with the Edit or Write tool, or write the script with Write and
run it by its path."""


def needs_spool(command):
    return isinstance(command, str) and "\\\\" in command


def prune(spool):
    now = time.time()
    for name in os.listdir(spool):
        path = os.path.join(spool, name)
        try:
            if now - os.path.getmtime(path) > MAX_AGE_SECONDS:
                os.remove(path)
        except OSError:
            pass


def spool(command, spool_dir=SPOOL):
    """Write the command to a file and return the command that sources it."""
    os.makedirs(spool_dir, exist_ok=True)
    prune(spool_dir)
    fd, path = tempfile.mkstemp(prefix="cmd-", suffix=".sh", dir=spool_dir)
    with os.fdopen(fd, "wb") as f:
        # Bytes, not text mode: Windows text mode would turn every \n into \r\n.
        f.write(command.encode("utf-8"))
        f.write(b"\n")
    path = path.replace("\\", "/")
    if "'" in path or "\\" in path:
        os.remove(path)
        raise ValueError(f"unquotable spool path {path!r}")
    q = f"'{path}'"
    return f". {q}; __spool_rc=$?; rm -f {q}; (exit $__spool_rc)"


def main():
    try:
        event = json.load(sys.stdin)
        if event.get("tool_name") != "Bash":
            return 0
        tool_input = event.get("tool_input") or {}
        command = tool_input.get("command")
        if not needs_spool(command):
            return 0
    except Exception:
        return 0
    try:
        rewritten = spool(command)
    except Exception as error:
        print(f"{REFUSAL}\n({error})", file=sys.stderr)
        return 2
    updated = dict(tool_input)
    updated["command"] = rewritten
    print(json.dumps({
        "hookSpecificOutput": {"hookEventName": "PreToolUse", "updatedInput": updated}
    }))
    return 0


def git_bash():
    """The bash the Bash tool runs; on Windows not System32's bash.exe, which is WSL."""
    if os.name != "nt":
        return shutil.which("bash")
    configured = os.environ.get("CLAUDE_CODE_GIT_BASH_PATH")
    if configured and os.path.isfile(configured):
        return configured
    git = shutil.which("git")
    if git:
        root = os.path.dirname(os.path.dirname(os.path.realpath(git)))
        for candidate in (os.path.join(root, "bin", "bash.exe"),
                          os.path.join(os.path.dirname(root), "bin", "bash.exe")):
            if os.path.isfile(candidate):
                return candidate
    return None


def self_test():
    bad = 0

    def check(ok, label):
        nonlocal bad
        if not ok:
            bad += 1
            print(f"FAIL: {label}")

    check(not needs_spool("cargo nextest run -p bosund"), "plain command is left alone")
    check(not needs_spool("printf 'a\\nb'"), "a lone backslash is left alone")
    check(needs_spool("printf '%s' 'a\\\\b'"), "a backslash run is spooled")
    check(needs_spool("python - <<'EOF'\nprint('\\\\d')\nEOF"), "a heredoc with a run is spooled")

    bash = git_bash()
    cases = [
        # (command, expected stdout)
        ("printf '%s|' 'a\\\\b' 'c\\\\\\\\d'", "a\\\\b|c\\\\\\\\d|"),
        ("cat <<'EOF'\nlet s = \"\\\\n\"; re = r\"\\\\d+\"\nEOF", 'let s = "\\\\n"; re = r"\\\\d+"\n'),
        ("cd / && echo x\\\\y; false", "x\\y\n"),
    ]
    with tempfile.TemporaryDirectory() as spool_dir:
        for command, want in cases:
            rewritten = spool(command, spool_dir)
            check("\\\\" not in rewritten, f"rewritten command has no run: {rewritten!r}")
            if bash is None:
                continue
            run = subprocess.run([bash, "-c", rewritten], capture_output=True)
            got = run.stdout.decode("utf-8").replace("\r\n", "\n")
            check(got == want, f"{command.splitlines()[0]!r}: got {got!r}, want {want!r}")
            if command.endswith("false"):
                check(run.returncode == 1, f"exit status is kept: {run.returncode}")
        check(os.listdir(spool_dir) == [] or bash is None, "spool files are removed")
    if bash is None:
        print("bash not found: end-to-end cases skipped")
    print("ok" if bad == 0 else f"{bad} failed")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(self_test() if sys.argv[1:] == ["--self-test"] else main())
