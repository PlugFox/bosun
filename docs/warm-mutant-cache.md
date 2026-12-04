# Shared mutant target diagnostic

Run the deterministic fixture from the repository root.

```sh
cargo test --locked -p xtask warm_mutant_cache_
```

The fixture injects Cargo results and clock readings. Its [expected report](../xtask/fixtures/warm-mutant-cache/expected.txt)
is synthetic. The tests also exercise a stale binary returning the previous mutant's red check,
a mutant leaking into the final baseline, and Cargo reporting an exit code without running the
expected tests.

## Optional offline measurement

With the pinned toolchain and locked dependencies already cached, build `xtask` and then invoke
its binary directly from the repository root. Let each command finish before starting the next.

```powershell
cargo build --offline --locked -p xtask
if ($LASTEXITCODE -eq 0) { .\target\debug\xtask.exe mutants --warm-cache }
```

On Unix, use `cargo build --offline --locked -p xtask && ./target/debug/xtask mutants --warm-cache`.
If Cargo is configured to build to another directory, use the `xtask` binary from that directory.

The diagnostic runs four sequential `cargo test --offline --locked` invocations in one fresh
temporary build root. The cold baseline runs both named checks. The first mutant makes the first
check red, the second mutant makes the second check red, and the warm baseline runs both checks
green again. This measures wall time including Cargo startup, compilation and the named tests.
The build root is removed when the diagnostic exits.

Dependency counts are Cargo `compiler-artifact` records for dependencies, grouped by the `fresh`
flag. One package can contribute multiple records. When Cargo supplies no dependency records,
the report marks that evidence unavailable. The deterministic fixture and the diagnostic leave
Cargo configuration and build artifacts outside the checked fixture directory.

The diagnostic succeeds only when the named verdicts, selected test counts and Cargo exits agree
at every step. A rejected run reports the observed evidence and exits with an error. The cold and
warm timings describe this run under its local build settings.
