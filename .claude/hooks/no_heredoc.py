"""PreToolUse guard: refuse a Bash heredoc that writes a file or feeds an interpreter.

Ported from croft (its D-059, measured there 2026-11-19 and re-measured here 2026-11-29):
on Windows the Bash tool reaches Git Bash (MSYS2) through a Windows command line, and MSYS2's
parse of that line halves every run of backslashes before bash sees the text. `'a\\b'` in
single quotes arrives as `a\b`, and a quoted heredoc (`<<'EOF'`) is damaged the same way, so
no quoting prevents it. A Rust `"\\n"` or a regex `\\d` written through a heredoc lands with
one backslash less, compiles, and reads wrong. Card sessions edited sources through
`python - <<'EOF'` scripts hundreds of times (2026-11-26..29).

The Write and Edit tools are byte-exact. The hook matches the shape of the command, not its
backslashes: by the time it sees the command the halving may have happened already.

Exit code 2 refuses the call and shows stderr to the model; any parse failure allows it.
Run `python .claude/hooks/no_heredoc.py --self-test`.
"""

import json
import re
import sys

# `<<WORD`, `<<'WORD'`, `<<"WORD"`, `<<-WORD`; a here-string `<<<` is not one.
HEREDOC = re.compile(r"(?<!<)<<-?[ \t]*(['\"]?)[A-Za-z_][A-Za-z0-9_]*\1")

# A heredoc redirected into a file whose meaning depends on backslashes.
WRITTEN_FILE = re.compile(
    r">>?[ \t]*['\"]?[^ \t|;&'\"]*\.(rs|toml|json|jsonc|md|sh|ps1|py|ya?ml|txt|sql|ts|tsx|js|wgsl)\b"
)

# A heredoc read as a script by an interpreter, or written by `tee` into a file.
INTERPRETER = re.compile(
    r"\b(python3?|py|uv|node|deno|perl|ruby|sh|bash|zsh|jq|tee)\b[^|;&]*<<-?[ \t]*['\"]?[A-Za-z_]"
)

REFUSAL = """This Bash command writes a heredoc into a file or an interpreter. On this machine
the Bash channel (Git Bash, MSYS2) halves every run of backslashes before bash sees the text,
quoted heredocs (<<'EOF') included, so a "\\\\n" or a regex \\\\d lands with one backslash less.

Change files with the Edit or Write tool: both are byte-exact. A patch script that must run is
written with Write to a file outside the checkout (under the system temp directory) and run by
its path. A heredoc into git, gh or another command that does not keep backslashes
(`git commit -F - <<'EOF'`) is allowed."""


def verdict(command):
    if not isinstance(command, str) or not HEREDOC.search(command):
        return None
    if WRITTEN_FILE.search(command) or INTERPRETER.search(command):
        return REFUSAL
    return None


def main():
    try:
        event = json.load(sys.stdin)
        if event.get("tool_name") != "Bash":
            return 0
        reason = verdict((event.get("tool_input") or {}).get("command", ""))
    except Exception:
        return 0
    if reason:
        print(reason, file=sys.stderr)
        return 2
    return 0


def self_test():
    cases = [
        ("python - <<'EOF'\nopen('a.rs','w').write('x')\nEOF", True),
        ("python3 -I - <<EOF\nprint(1)\nEOF", True),
        ("cat > crates/x/src/lib.rs <<'EOF'\nfn a() {}\nEOF", True),
        ("cat >> docs/unattended.md <<EOF\n- a rule\nEOF", True),
        ("tee xtask/mutants/1.toml <<'EOF'\n[[mutant]]\nEOF", True),
        ("bash <<'EOF'\necho hi\nEOF", True),
        ("git commit -q -F - <<'EOF'\nSubject\n\nBody\nEOF", False),
        ("gh issue comment 1 -F - <<'EOF'\ntext\nEOF", False),
        ("grep -c x <<< \"$var\"", False),
        ("cargo nextest run -p bosund -E 'not test(/^executor::tests::/)'", False),
        ("python .claude/hooks/test_guard.py --self-test", False),
    ]
    bad = 0
    for command, refused in cases:
        if (verdict(command) is not None) != refused:
            bad += 1
            print(f"FAIL: {command.splitlines()[0]!r}: want refused={refused}")
    print(f"{len(cases) - bad}/{len(cases)} passed")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(self_test() if sys.argv[1:] == ["--self-test"] else main())
