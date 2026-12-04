import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { run } from "./windows-upgrade-readiness.mjs";

const mutant = process.env.BOSUN_UPGRADE_FIXTURE_MUTANT;
const privateValue = "synthetic-private-connection-and-token";
const digest = (bytes, algorithm = "sha256") => createHash(algorithm).update(bytes).digest("hex");
const migrationDir = fileURLToPath(new URL("../crates/bosun-store/migrations/", import.meta.url));
const migrations = readdirSync(migrationDir).filter((name) => name.endsWith(".sql")).sort().map((name) => {
  const sql = readFileSync(join(migrationDir, name), "utf8");
  return { version: Number(name.split("_")[0]), sha384: digest(sql, "sha384"), sql };
});
const latest = migrations.at(-1).version;

function fixture(t, version = latest, imageName = "bosund.exe") {
  const root = mkdtempSync(join(tmpdir(), "bosun-readiness-fixture-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const pkg = join(root, "package");
  const app = join(root, "Synthetic Installed Program");
  mkdirSync(join(pkg, "web", "assets"), { recursive: true });
  mkdirSync(app);
  const executables = {};
  for (const name of ["bosund.exe", "bosun.exe", "bosun-mcp.exe", "bosun-shim.exe"]) {
    const bytes = "synthetic package executable " + name;
    writeFileSync(join(pkg, name), bytes);
    executables[name] = digest(bytes);
  }
  const assets = {};
  for (const [name, bytes] of Object.entries({
    "index.html": '<script src="/assets/app-a1.js"></script><link href="/assets/app-b2.css">',
    "assets/app-a1.js": "export {};",
    "assets/app-b2.css": "body {}",
  })) {
    writeFileSync(join(pkg, "web", name), bytes);
    assets[name] = digest(bytes);
  }
  const manifest = join(pkg, "manifest.json");
  const manifestData = { version: 1, executables, assets,
    migrations: migrations.map(({ version, sha384 }) => ({ version, sha384 })) };
  writeFileSync(manifest, JSON.stringify(manifestData));
  const installed = join(app, imageName);
  writeFileSync(installed, "synthetic previous release");
  writeFileSync(join(app, "settings.toml"), privateValue);
  const database = join(root, "synthetic-identity.db");
  const db = new DatabaseSync(database, { enableForeignKeyConstraints: false });
  try {
    db.exec("CREATE TABLE _sqlx_migrations (version INTEGER PRIMARY KEY, success INTEGER, checksum BLOB)");
    const record = db.prepare("INSERT INTO _sqlx_migrations VALUES (?, 1, ?)");
    for (const migration of migrations.filter((migration) => migration.version <= version)) {
      db.exec(migration.sql);
      record.run(migration.version, Buffer.from(migration.sha384, "hex"));
    }
  } finally {
    db.close();
  }
  const backup = join(root, "synthetic-backup.db");
  copyFileSync(database, backup);
  const task = { state: 4, wrapped: true, arguments: `--headless "${installed}" --endpoint ${privateValue}` };
  const daemon = { pid: 123, path: installed, started: "12345678" };
  const observation = { task, processes: [daemon], listeners: [daemon.pid] };
  const options = ["--manifest", manifest, "--installed-daemon", installed, "--database", database,
    "--web-port", "38055", "--backup", backup];
  return { root, pkg, manifest, options, database, backup, observation, imageName };
}

function snapshot(dir) {
  const result = {};
  function capture(path, prefix) {
    for (const entry of readdirSync(path, { withFileTypes: true })) {
      const name = prefix + entry.name;
      const child = join(path, entry.name);
      result[name] = entry.isDirectory() ? null : readFileSync(child);
      if (entry.isDirectory()) capture(child, name + "/");
    }
  }
  capture(dir, "");
  return result;
}

async function check(f, { options = f.options, inspect = () => f.observation, fails } = {}) {
  const before = snapshot(f.root);
  const out = [];
  const err = [];
  const status = await run(options, {
    mutant,
    inspect(taskName, port, imageName) {
      assert.equal(taskName, "bosun");
      assert.equal(port, 38055);
      assert.equal(imageName, f.imageName);
      return inspect();
    },
    out: (line) => out.push(line),
    err: (line) => err.push(line),
  });
  assert.deepEqual(snapshot(f.root), before, "fixture tree and file bytes must stay unchanged");
  const combined = [...out, ...err].join("\n");
  assert.ok(!combined.includes(f.root) && !combined.includes(privateValue), combined);
  if (fails) {
    assert.equal(status, 1, `expected refusal matching ${fails}\n${combined}`);
    assert.match(err.join("\n"), fails);
  } else {
    assert.equal(status, 0, combined);
    assert.deepEqual(err, []);
  }
  return out.join("\n");
}

test("safe idle and Windows task states", async (t) => {
  const f = fixture(t, latest - 1, "bosund-previous.exe");
  const idle = await check(f);
  assert.match(idle, /1 pending/);
  assert.match(idle, /Backup #1 verified .*SHA-256 [a-f0-9]{64}/);
  assert.match(idle, /scheduled task Running, bosund PID 123/);
  f.observation.listeners.push(456);
  await check(f, { fails: /unexpected process owns a listener/ });
  f.observation.listeners.pop();
  f.observation.task.state = 3;
  await check(f, { fails: /wrapper is stopped \(Ready\) but bosund is still running \(PID 123\)/ });
  f.observation.processes = [];
  await check(f, { fails: /unexpected process owns a listener/ });
  f.observation.listeners = [];
  assert.match(await check(f), /scheduled task Ready/);
  f.observation.task.state = 4;
  await check(f, { fails: /reports Running but the selected daemon process is missing/ });
  f.observation.task.wrapped = false;
  await check(f, { fails: /Scheduled task action does not point/ });
  f.observation.task = null;
  await check(f, { fails: /Scheduled task is missing/ });
});

test("Windows inspector projects stubbed task, process, and TCP reads", { skip: process.platform !== "win32" }, () => {
  const fixtureScript = fileURLToPath(new URL("../xtask/fixtures/windows-upgrade-inspect.ps1", import.meta.url));
  const result = spawnSync("powershell.exe", [
    "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", fixtureScript,
  ], { encoding: "utf8", windowsHide: true });
  assert.equal(result.status, 0, result.stderr);
  const observation = JSON.parse(result.stdout);
  assert.deepEqual(observation, {
    task: {
      state: 3,
      wrapped: true,
      arguments: '--headless "C:\\Synthetic Program\\bosund.exe" --endpoint synthetic-pipe',
    },
    processes: [{ pid: 123, path: "C:\\Synthetic Program\\bosund.exe", started: "1" }],
    listeners: [123],
  });
});

test("rejects active and Ready work including WAL contents", async (t) => {
  const f = fixture(t);
  const db = new DatabaseSync(f.database);
  try {
    db.exec("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0");
    db.exec(`
      INSERT INTO repo (id, path) VALUES (1, 'synthetic-repo');
      INSERT INTO item (item_key, repo_id, state, created_ms, updated_ms)
        VALUES ('fixture#1', 1, 'running', 1, 1);
    `);
    await check(f, { fails: /has active work/ });
    db.exec(`
      DELETE FROM item;
      INSERT INTO card (card_key, repo, title, body, column_name, rank, origin, created_ms, updated_ms)
        VALUES ('fixture#2', 'fixture', 'Synthetic Ready', 'Body', 'ready', 1, 'user', 1, 1);
    `);
    await check(f, { fails: /has Ready work/ });
    db.exec("UPDATE card SET archived_ms = 1");
    await check(f);
  } finally {
    db.close();
  }
});

test("rejects mismatched or missing package shim", async (t) => {
  const f = fixture(t);
  const shim = join(f.pkg, "bosun-shim.exe");
  const options = ["--manifest", f.manifest, "--package-only"];
  writeFileSync(shim, readFileSync(shim).toString().replace("package", "changed"));
  await check(f, { options, fails: /bosun-shim.exe SHA-256 differs/ });
  rmSync(shim);
  await check(f, { options, fails: /bosun-shim.exe is missing/ });
});

test("package-only CLI checks exact bytes without a daemon", async (t) => {
  const f = fixture(t);
  const options = ["--manifest", f.manifest, "--package-only"];
  const script = fileURLToPath(new URL("./windows-upgrade-readiness.mjs", import.meta.url));
  const probe = () => {
    const before = snapshot(f.root);
    const result = spawnSync(process.execPath, [script, ...options], { encoding: "utf8", cwd: f.root });
    assert.deepEqual(snapshot(f.root), before);
    assert.ok(!((result.stdout + result.stderr).includes(f.root)));
    return result;
  };
  f.observation = null;
  assert.equal(probe().status, 0);
  const asset = join(f.pkg, "web", "assets", "app-a1.js");
  writeFileSync(asset, "export [];");
  const result = probe();
  assert.equal(result.status, 1);
  assert.match(result.stderr, /web asset.*SHA-256 differs/);
  rmSync(asset);
  assert.match(probe().stderr, /web file inventory differs/);
  writeFileSync(asset, "export {};");
  writeFileSync(join(f.pkg, "web", "unexpected.js"), "extra");
  assert.match(probe().stderr, /web file inventory differs/);
});

test("rejects incompatible migrations and invalid backup", async (t) => {
  const f = fixture(t);
  const db = new DatabaseSync(f.database);
  try {
    db.exec(`UPDATE _sqlx_migrations SET success = 0 WHERE version = ${latest}`);
    await check(f, { fails: /migration .* did not complete/ });
    db.exec(`UPDATE _sqlx_migrations SET success = 1, checksum = zeroblob(48) WHERE version = ${latest}`);
    await check(f, { fails: /migration .* checksum differs/ });
    db.exec(`UPDATE _sqlx_migrations SET version = ${latest + 1} WHERE version = ${latest}`);
    await check(f, { fails: /SQLite is newer than the package/ });
    db.exec(`DELETE FROM _sqlx_migrations WHERE version IN (1, ${latest + 1})`);
    await check(f, { fails: /migration history is not a prefix/ });
    for (const { version, sha384 } of [migrations[0], migrations.at(-1)]) {
      db.prepare("INSERT INTO _sqlx_migrations VALUES (?, 1, ?)").run(version, Buffer.from(sha384, "hex"));
    }
  } finally {
    db.close();
  }
  writeFileSync(f.backup, privateValue);
  await check(f, { fails: /Backup #1.*Cannot verify the selected SQLite backup/ });
});
