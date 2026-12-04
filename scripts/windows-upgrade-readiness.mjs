// Read-only readiness check for a supplied package and an explicitly selected installation.
import { spawnSync } from "node:child_process";
import { realpathSync, statSync } from "node:fs";
import { basename, dirname, isAbsolute, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { parseArgs } from "node:util";
import { ReadinessError, requireCheck, verifyPackage } from "./windows-package.mjs";

const usage = `Usage:
  node scripts/windows-upgrade-readiness.mjs --manifest FILE --package-only
  node scripts/windows-upgrade-readiness.mjs --manifest FILE --installed-daemon FILE
    --database FILE [--database FILE ...] [--task-name NAME] [--web-port PORT]
    [--backup FILE ...]`;

function parse(argv) {
  let options;
  try {
    ({ values: options } = parseArgs({ args: argv, options: {
      manifest: { type: "string" },
      "package-only": { type: "boolean" },
      "installed-daemon": { type: "string" },
      database: { type: "string", multiple: true },
      "task-name": { type: "string" },
      "web-port": { type: "string" },
      backup: { type: "string", multiple: true },
    } }));
  } catch {
    throw new ReadinessError(usage);
  }
  const { manifest, database, backup, "package-only": packageOnly, "task-name": taskName,
    "web-port": port, "installed-daemon": installed } = options;
  requireCheck(manifest, usage);
  if (packageOnly) {
    requireCheck(Object.keys(options).length === 2, "--package-only takes only --manifest.");
  } else {
    requireCheck(installed && database?.length && database.every(Boolean), usage);
    requireCheck(taskName === undefined || /^[a-z0-9_-][a-z0-9_.-]{0,63}$/i.test(taskName),
      "Select a valid root scheduled task with --task-name.");
    requireCheck(port === undefined || (/^[0-9]{1,5}$/.test(port) && +port > 0 && +port <= 65535),
      "Set --web-port to the installation's configured TCP port (1 to 65535).");
    requireCheck(!backup || backup.every(Boolean), "Each --backup needs a SQLite backup file.");
  }
  return { manifest, database, backup: backup ?? [], packageOnly, installed,
    taskName: taskName ?? "bosun", webPort: Number(port ?? 0) };
}

function inspectWindows(taskName, webPort, imageName) {
  requireCheck(process.platform === "win32", "Installation inspection requires Windows. Use --package-only for the package.");
  const powershell = join(process.env.SystemRoot, "System32", "WindowsPowerShell", "v1.0", "powershell.exe");
  const result = spawnSync(powershell, [
    "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File",
    fileURLToPath(new URL("./windows-upgrade-inspect.ps1", import.meta.url)),
  ], { encoding: "utf8", windowsHide: true, timeout: 30_000, env: {
    ...process.env,
    BOSUN_PREFLIGHT_TASK_NAME: taskName,
    BOSUN_PREFLIGHT_WEB_PORT: String(webPort),
    BOSUN_PREFLIGHT_IMAGE_NAME: imageName,
  } });
  requireCheck(result.status === 0,
    "Cannot inspect Windows task, process, or listener state. Check that the current user can read them.");
  try {
    return JSON.parse(result.stdout);
  } catch {
    throw new ReadinessError("Windows installation inspection returned incomplete data.");
  }
}

function canonicalExecutable(path) {
  try {
    if (isAbsolute(path)) return realpathSync(path);
  } catch {
    // Report the failed path comparison without revealing the input.
  }
  return null;
}

function sameExecutable(actual, expected) {
  return process.platform === "win32"
    ? actual?.toLowerCase() === expected.toLowerCase()
    : actual === expected;
}

function installationState(observation, executable, webPort) {
  const { task, processes, listeners } = observation;
  requireCheck(task, "Scheduled task is missing. Check --task-name.");
  const state = ["Unknown", "Disabled", "Queued", "Ready", "Running"][task.state];
  requireCheck(state && !["Unknown", "Queued"].includes(state),
    "Scheduled task is queued or its state is unknown. Recheck Task Scheduler.");
  const action = /^\s*--headless[ \t]+(?:"([^"]+)"|([^ \t"]+))(?=[ \t]|$)/.exec(task.arguments);
  requireCheck(task.wrapped && action && sameExecutable(canonicalExecutable(action[1] ?? action[2]), executable),
    "Scheduled task action does not point to --installed-daemon through the expected conhost wrapper.");
  requireCheck(Array.isArray(processes) && processes.every(({ pid, path, started }) =>
    Number.isInteger(pid) && pid > 0 && typeof path === "string" && path && typeof started === "string" && started),
  "Cannot resolve a bosund process identity. Check process visibility for the current user.");
  const matching = processes.filter(({ path }) => {
    const actual = canonicalExecutable(path);
    requireCheck(actual, "Cannot resolve a bosund executable. Check the running image and retry.");
    return sameExecutable(actual, executable);
  });
  requireCheck(matching.length <= 1, "Multiple daemons use the selected executable. Resolve the duplicate processes.");
  const daemon = matching[0];
  requireCheck(state === "Running" || !daemon,
    `Scheduled-task wrapper is stopped (${state}) but bosund is still running (PID ${daemon?.pid}). Confirm it has exited before replacing files.`);
  requireCheck(state !== "Running" || daemon,
    "Scheduled-task wrapper reports Running but the selected daemon process is missing. Check the task action and running image.");
  if (webPort) {
    requireCheck(Array.isArray(listeners) && listeners.every((pid) => Number.isInteger(pid) && pid > 0),
      "Cannot identify the TCP listener owner. Recheck Windows listener state.");
    requireCheck(listeners.every((pid) => pid === daemon?.pid),
      `An unexpected process owns a listener on TCP port ${webPort}. Check the port owner and --web-port.`);
    requireCheck(!daemon || listeners.length > 0,
      `Running bosund does not own a listener on TCP port ${webPort}. Check --web-port and the daemon's web state.`);
  }
  return { state, pid: daemon?.pid, started: daemon?.started };
}

export async function run(argv, { inspect = inspectWindows, mutant, out = console.log, err = console.error } = {}) {
  try {
    const options = parse(argv);
    const pkg = await verifyPackage(options.manifest, mutant);
    out(`Package verified (${pkg.executables} executables, ${pkg.assets} web assets, SQLite migration ${pkg.migrations.at(-1).version}).`);
    if (options.packageOnly) return 0;

    const installed = canonicalExecutable(options.installed);
    requireCheck(installed && /\.exe$/i.test(installed) && statSync(installed).isFile(),
      "Select the existing daemon executable by absolute path with --installed-daemon.");
    const inspectInstallation = () =>
      installationState(inspect(options.taskName, options.webPort, basename(installed)), installed, options.webPort);
    const before = inspectInstallation();
    // Load SQLite only for installation checks, so package verification has no SQLite or daemon dependency.
    const { inspectDatabase } = await import("./windows-upgrade-database.mjs");
    const dbOptions = { installedDirectory: dirname(installed), mutant };
    const issues = [];
    for (const [i, path] of options.database.entries()) {
      const label = `Database #${i + 1}`;
      try {
        const db = await inspectDatabase(path, pkg.migrations, dbOptions);
        if (db.active) issues.push(`${label} has active work. Let active work settle before upgrading.`);
        if (db.ready) issues.push(`${label} has Ready work. Drain the Ready queue before upgrading.`);
        out(`${label} has compatible SQLite migration ${db.version} (${db.pending} pending).`);
      } catch (error) {
        if (!(error instanceof ReadinessError)) throw error;
        issues.push(`${label}. ${error.message}`);
      }
    }
    for (const [i, path] of options.backup.entries()) {
      const label = `Backup #${i + 1}`;
      try {
        const backup = await inspectDatabase(path, pkg.migrations, { ...dbOptions, backup: true });
        out(`${label} verified (SQLite migration ${backup.version}, SHA-256 ${backup.hash}).`);
      } catch (error) {
        if (!(error instanceof ReadinessError)) throw error;
        issues.push(`${label}. ${error.message}`);
      }
    }
    if (!options.backup.length) out("No SQLite backup supplied for verification.");
    requireCheck(!issues.length, issues.join("\n"));
    const after = inspectInstallation();
    requireCheck(before.state === after.state && before.pid === after.pid && before.started === after.started,
      "Scheduled-task or daemon state changed during inspection. Run preflight again.");
    out(`Upgrade preflight passed (scheduled task ${after.state}${after.pid ? `, bosund PID ${after.pid}` : ""}, selected work queues idle).`);
    return 0;
  } catch (error) {
    err(error instanceof ReadinessError ? error.message : "Preflight could not complete. Check the selected files and inspection prerequisites.");
    return 1;
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  process.exitCode = await run(process.argv.slice(2));
}
