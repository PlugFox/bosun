# Windows packaged upgrade preflight

Run the preflight from a checkout with the Windows scripts and the same Node toolchain used
by the [packaged smoke](../README.md#windows-packaged-smoke). A successful preflight is an
observation of package integrity and installation readiness at the time of the check.

```powershell
node scripts/windows-upgrade-readiness.mjs --manifest 'C:/staging/bosun/manifest.json' --package-only

node scripts/windows-upgrade-readiness.mjs `
  --manifest 'C:/staging/bosun/manifest.json' `
  --installed-daemon 'C:/programs/bosun/bosund.exe' `
  --task-name bosun --web-port 8055 `
  --database 'C:/data/bosun/identity.db' `
  --backup 'C:/backups/bosun/identity.db'
```

Use the absolute path to the installed daemon and the root task name used by
`bosun install`. The name defaults to `bosun`. Supply `--web-port` when the installation
enables web HTTP. The inspector checks the owner of each listener on that port and the
daemon image named by the task's `conhost.exe --headless` action. A Ready or Disabled
task with a running daemon is reported with the daemon's PID. A running task with the
expected daemon and listener can pass while work is idle.

Repeat `--database` for each identity database selected by the installation's
`identity.<name>.database` settings. The preflight checks persisted work, pending batch
checks, and Ready cards on the built-in board. For repositories using GitHub Projects
or a local-file queue, confirm Ready state on that queue as well.

SQLite reads happen on a disposable copy of the database and its WAL in the user's
temporary directory. An applied migration history must be a successful, checksum-matching
prefix of the package's expected history. Each database reports its current migration version
and the number of pending migrations. A changing database or a rollback journal produces a refusal.

Optionally repeat `--backup` for each standalone SQLite backup to verify. Each supplied
backup gets an integrity check, migration compatibility check, and SHA-256 report.
Results identify databases and backups by argument order. Package-only mode reads the
manifest and package bytes and works with the daemon offline.

## Release manifest

The version 1 JSON manifest lives beside `bosund.exe`, `bosun.exe`, `bosun-mcp.exe`,
`bosun-shim.exe`, and the `web` directory. Copy the built Vite distribution into `web`.
Generate the manifest from the release's exact staged bytes and the SQL sources used to
build that release. Supply it from the trusted release output.

```powershell
$package = (Resolve-Path 'C:/staging/bosun').Path
$web = Join-Path $package 'web'
$executables = [ordered]@{}
foreach ($name in 'bosund.exe', 'bosun.exe', 'bosun-mcp.exe', 'bosun-shim.exe') {
    $executables[$name] = (Get-FileHash -LiteralPath (Join-Path $package $name) -Algorithm SHA256).Hash
}
$assets = [ordered]@{}
Get-ChildItem -LiteralPath $web -File -Recurse -Force | ForEach-Object {
    $relative = $_.FullName.Substring($web.Length + 1).Replace('\', '/')
    $assets[$relative] = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash
}
$migrations = @(Get-ChildItem crates/bosun-store/migrations/*.sql | Sort-Object Name | ForEach-Object {
    @{
        version = [int]($_.Name.Split('_')[0])
        sha384 = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA384).Hash
    }
})
@{ version = 1; executables = $executables; assets = $assets; migrations = $migrations } |
    ConvertTo-Json -Depth 5 | Set-Content -Encoding UTF8 (Join-Path $package 'manifest.json')
```

The manifest covers every file under `web`. Asset numbers in diagnostics use the
sorted package-relative names. Use `-PackageManifest` with `scripts/board-smoke.ps1`
to run the same package verification before the isolated daemon smoke.
