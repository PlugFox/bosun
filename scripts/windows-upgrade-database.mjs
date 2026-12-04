// SQLite may create a WAL index even when opened read-only. Open only a private,
// stable copy, including the WAL, and let SQLite rebuild its index there.
import { copyFileSync, lstatSync, mkdtempSync, realpathSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { isAbsolute, join, relative, sep } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileHash, ReadinessError, requireCheck } from "./windows-package.mjs";

function nonempty(path) {
  const entry = lstatSync(path, { throwIfNoEntry: false });
  requireCheck(!entry || entry.isFile(), "SQLite sidecars must be regular files.");
  return Boolean(entry?.size);
}

async function copyStable(source, target, backup) {
  requireCheck(lstatSync(source).isFile(), "Select an existing regular SQLite file.");
  const wal = source + "-wal";
  const journal = source + "-journal";
  const hasWal = nonempty(wal);
  requireCheck(!nonempty(journal), "SQLite has a rollback journal. Retry after SQLite closes it normally.");
  requireCheck(!backup || !hasWal, "The backup has a live WAL. Select a standalone SQLite backup.");
  copyFileSync(source, target);
  if (hasWal) copyFileSync(wal, target + "-wal");
  const hash = await fileHash(target);
  requireCheck(hash === await fileHash(source) && hasWal === nonempty(wal) &&
    (!hasWal || await fileHash(target + "-wal") === await fileHash(wal)) &&
    !nonempty(journal), "SQLite changed during inspection. Retry once writes have settled.");
  return hash;
}

function checkMigrations(db, migrations) {
  const applied = db.prepare(
    "SELECT version, success, checksum FROM _sqlx_migrations ORDER BY version",
  ).all();
  requireCheck(applied.length > 0, "SQLite has no applied Bosun migrations.");
  const supported = migrations.at(-1).version;
  for (const [i, row] of applied.entries()) {
    requireCheck(Number.isSafeInteger(row.version) && row.version > 0,
      "SQLite migration history contains an invalid version.");
    requireCheck(row.version <= supported, `SQLite is newer than the package (supports migration ${supported}).`);
    requireCheck(row.success === 1, `SQLite migration ${row.version} did not complete. Check the database before upgrading.`);
    const expected = migrations[i];
    requireCheck(expected?.version === row.version, "SQLite migration history is not a prefix of the package history.");
    requireCheck(row.checksum instanceof Uint8Array &&
      Buffer.from(row.checksum).toString("hex") === expected.sha384.toLowerCase(),
    `SQLite migration ${row.version} checksum differs from the package. Use a matching release.`);
  }
  return { version: applied.at(-1).version, pending: migrations.length - applied.length };
}

function inspectWork(db, version, mutant) {
  // These tables were introduced at migrations 5, 13, 39 and 48 respectively.
  // The version gates keep a valid older database eligible for an upgrade.
  const has = (query) => Boolean(db.prepare(`SELECT EXISTS(${query}) AS found`).get().found);
  const active =
    (version >= 5 && (has("SELECT 1 FROM item WHERE state IN ('claimed', 'running', 'parked', 'verifying', 'landing')") ||
      has("SELECT 1 FROM run WHERE ended_ms IS NULL") || has("SELECT 1 FROM verdict_run WHERE ended_ms IS NULL"))) ||
    (version >= 13 && has("SELECT 1 FROM process WHERE gone_ms IS NULL")) ||
    (version >= 39 && has("SELECT 1 FROM card WHERE archived_ms IS NULL AND column_name IN ('in_progress', 'verify')")) ||
    (version >= 48 && has("SELECT 1 FROM batch_check_record WHERE state IN ('queued', 'in_progress')"));
  const ready =
    (version >= 5 && has("SELECT 1 FROM item WHERE state = 'ready'")) ||
    (version >= 39 && has("SELECT 1 FROM card WHERE archived_ms IS NULL AND column_name = 'ready'"));
  // Mutant (`mutant_more_upgrade_preflight_misses_active_work`): ignore active work when deciding readiness.
  return { active: active && mutant !== "MissActiveWork", ready };
}

export async function inspectDatabase(path, migrations, { backup, installedDirectory, mutant }) {
  let scratch;
  let db;
  try {
    const temp = realpathSync(tmpdir());
    const rel = relative(installedDirectory, temp);
    requireCheck(rel === ".." || rel.startsWith(".." + sep) || isAbsolute(rel),
      "Set the temporary directory outside the installed program directory.");
    const source = realpathSync(path);
    scratch = mkdtempSync(join(temp, "bosun-upgrade-"));
    const target = join(scratch, "snapshot.db");
    const hash = await copyStable(source, target, backup);
    db = new DatabaseSync(target, { readOnly: true });
    const status = checkMigrations(db, migrations);
    if (backup) {
      const result = db.prepare("PRAGMA integrity_check(1)").get();
      requireCheck(result?.integrity_check === "ok", "SQLite backup failed its integrity check.");
      return { ...status, hash };
    }
    return { ...status, ...inspectWork(db, status.version, mutant) };
  } catch (error) {
    if (error instanceof ReadinessError) throw error;
    throw new ReadinessError(backup
      ? "Cannot verify the selected SQLite backup. Supply a readable Bosun backup."
      : "Cannot read the SQLite migration or work state. Check the selected identity database and retry.");
  } finally {
    try {
      db?.close();
    } finally {
      if (scratch) rmSync(scratch, { recursive: true, force: true });
    }
  }
}
