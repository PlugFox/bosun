// Assemble a fresh synthetic Windows package from one checkout's release outputs.
import { createHash } from "node:crypto";
import { copyFileSync, cpSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { fileHash, verifyPackage } from "./windows-package.mjs";

const [release, destination] = process.argv.slice(2);
if (!release || !destination) throw new Error("Usage: node scripts/stage-board-smoke.mjs RELEASE_DIR NEW_PACKAGE_DIR");
const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const dist = join(root, "target", "web", "dist");
const migrations = join(root, "crates", "bosun-store", "migrations");
const executables = {};
for (const name of ["bosund.exe", "bosun.exe", "bosun-mcp.exe", "bosun-shim.exe"]) {
  executables[name] = await fileHash(join(release, name));
}
const assets = {};
const paths = readdirSync(dist, { recursive: true, withFileTypes: true }).filter((entry) => entry.isFile())
  .map((entry) => relative(dist, join(entry.parentPath, entry.name)).replaceAll("\\", "/")).sort();
for (const name of paths) assets[name] = await fileHash(join(dist, name));
const history = readdirSync(migrations).filter((name) => /^\d+_.*\.sql$/.test(name)).sort().map((name) => ({
  version: Number(name.split("_")[0]),
  sha384: createHash("sha384").update(readFileSync(join(migrations, name))).digest("hex"),
}));

mkdirSync(destination);
for (const name of Object.keys(executables)) copyFileSync(join(release, name), join(destination, name));
cpSync(dist, join(destination, "web"), { recursive: true, errorOnExist: true, force: false });
const manifest = join(destination, "manifest.json");
writeFileSync(manifest, JSON.stringify({ version: 1, executables, assets, migrations: history }, null, 2) + "\n", { flag: "wx" });
await verifyPackage(manifest);
console.log(`Staged and verified ${manifest}`);
