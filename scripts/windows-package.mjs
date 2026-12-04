// Verify an unpacked Windows package against its release manifest.
import { createHash } from "node:crypto";
import { createReadStream, lstatSync, readdirSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const executables = ["bosund.exe", "bosun.exe", "bosun-mcp.exe", "bosun-shim.exe"];
const sha256 = /^[a-f0-9]{64}$/i;
const sha384 = /^[a-f0-9]{96}$/i;

export class ReadinessError extends Error {}

export function requireCheck(condition, message) {
  if (!condition) throw new ReadinessError(message);
}

export async function fileHash(path) {
  const hash = createHash("sha256");
  for await (const chunk of createReadStream(path)) hash.update(chunk);
  return hash.digest("hex");
}

const object = (value) => value !== null && typeof value === "object" && !Array.isArray(value);

function assetFiles(directory, prefix = "") {
  return readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    const name = prefix + entry.name;
    requireCheck(/^[a-z0-9_.-]+$/i.test(entry.name) && !entry.name.endsWith("."),
      "Package web directory contains an invalid asset name.");
    if (entry.isDirectory()) return assetFiles(join(directory, entry.name), name + "/");
    requireCheck(entry.isFile(), "Package web assets must be regular files and directories.");
    return [name];
  });
}

async function verifyFile(path, expected, label, allowMismatch = false) {
  let hash;
  try {
    if (lstatSync(path).isFile()) hash = await fileHash(path);
  } catch {
    // Use the public file role in diagnostics. Filesystem errors can include private paths.
  }
  requireCheck(hash, `${label} is missing or unreadable. Re-extract the complete package.`);
  requireCheck(allowMismatch || hash === expected.toLowerCase(),
    `${label} SHA-256 differs from the manifest. Re-extract it from the matching release.`);
}

export async function verifyPackage(manifestPath, mutant) {
  let manifest;
  try {
    manifest = JSON.parse(readFileSync(manifestPath, "utf8").replace(/^\uFEFF/, ""));
  } catch {
    throw new ReadinessError("Cannot read the package manifest as JSON.");
  }
  requireCheck(object(manifest) && manifest.version === 1, "Use a version 1 package manifest.");
  requireCheck(object(manifest.executables), "The package manifest needs executable hashes.");
  for (const name of executables) {
    const digest = manifest.executables[name];
    requireCheck(typeof digest === "string" && sha256.test(digest),
      `The package manifest needs a full SHA-256 for ${name}.`);
  }
  requireCheck(Object.keys(manifest.executables).length === executables.length,
    "The package manifest lists an unsupported executable.");
  requireCheck(object(manifest.assets) &&
    Object.values(manifest.assets).every((hash) => typeof hash === "string" && sha256.test(hash)),
  "The package manifest needs full SHA-256 hashes for web assets.");
  requireCheck(Array.isArray(manifest.migrations) && manifest.migrations.length > 0 &&
    manifest.migrations.every((entry, i, all) => object(entry) &&
      Number.isSafeInteger(entry.version) && entry.version > (i ? all[i - 1].version : 0) &&
      typeof entry.sha384 === "string" && sha384.test(entry.sha384)),
  "The package manifest needs an ascending SQLite migration list with SHA-384 checksums.");

  const root = dirname(resolve(manifestPath));
  for (const name of executables) {
    // Mutant (`mutant_more_upgrade_preflight_accepts_mismatched_shim`): check only that the shim exists.
    await verifyFile(join(root, name), manifest.executables[name], `Package ${name}`,
      name === "bosun-shim.exe" && mutant === "AcceptMismatchedShim");
  }

  const web = join(root, "web");
  let files;
  try {
    if (lstatSync(web).isDirectory()) files = assetFiles(web);
  } catch (error) {
    if (error instanceof ReadinessError) throw error;
  }
  requireCheck(files, "Package web directory is missing or unreadable.");
  requireCheck(new Set(files.map((name) => name.toLowerCase())).size === files.length &&
    files.length === Object.keys(manifest.assets).length &&
    files.every((name) => Object.hasOwn(manifest.assets, name)),
  "Package web file inventory differs from the manifest. Re-extract the complete web bundle.");
  requireCheck(files.includes("index.html"), "Package web bundle is missing index.html.");
  for (const [index, name] of files.sort().entries()) {
    await verifyFile(join(web, name), manifest.assets[name],
      name === "index.html" ? "Package index.html" : `Package web asset #${index + 1}`);
  }
  let html;
  try {
    html = readFileSync(join(web, "index.html"), "utf8");
  } catch {
    throw new ReadinessError("Package index.html is unreadable.");
  }
  const references = Array.from(html.matchAll(/<(?:script|link)\b[^>]*?\s(?:src|href)=["']\/(assets\/[\w-]+\.(?:m?js|css))["']/gi),
    ([, path]) => path);
  requireCheck(references.some((name) => /\.m?js$/.test(name)) &&
    references.some((name) => name.endsWith(".css")) &&
    references.every((name) => Object.hasOwn(manifest.assets, name)),
  "Package index.html must reference JavaScript and CSS from the verified web bundle.");

  return { migrations: manifest.migrations, assets: files.length, executables: executables.length };
}
