#!/usr/bin/env node
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");

function parseArgs(argv) {
  let expectedTag = null;
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--tag") {
      expectedTag = argv[++i] ?? "";
    } else if (arg === "-h" || arg === "--help") {
      console.log("Usage: node scripts/verify-version.mjs [--tag vX.Y.Z]");
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  return { expectedTag };
}

function readCargoPackageVersion(relPath) {
  const raw = fs.readFileSync(path.join(repoRoot, relPath), "utf8");
  const section = raw.match(/\[package\][\s\S]*?(?=\n\[|$)/);
  if (!section) {
    throw new Error(`Missing [package] section in ${relPath}`);
  }
  const match = section[0].match(/^\s*version\s*=\s*"([^"]+)"/m);
  if (!match) {
    throw new Error(`Missing package version in ${relPath}`);
  }
  return match[1];
}

function readJsonVersion(relPath, getter) {
  const data = JSON.parse(fs.readFileSync(path.join(repoRoot, relPath), "utf8"));
  const version = getter(data);
  if (typeof version !== "string" || version.length === 0) {
    throw new Error(`Missing version in ${relPath}`);
  }
  return version;
}

function main() {
  const { expectedTag } = parseArgs(process.argv.slice(2));
  const entries = [
    ["crates/mira/Cargo.toml", readCargoPackageVersion("crates/mira/Cargo.toml")],
    [
      "apps/desktop/src-tauri/Cargo.toml",
      readCargoPackageVersion("apps/desktop/src-tauri/Cargo.toml"),
    ],
    [
      "apps/desktop/src-tauri/tauri.conf.json",
      readJsonVersion("apps/desktop/src-tauri/tauri.conf.json", (d) => d.version),
    ],
    [
      "apps/desktop/package.json",
      readJsonVersion("apps/desktop/package.json", (d) => d.version),
    ],
    [
      "apps/desktop/package-lock.json (version)",
      readJsonVersion("apps/desktop/package-lock.json", (d) => d.version),
    ],
    [
      "apps/desktop/package-lock.json (packages[''])",
      readJsonVersion("apps/desktop/package-lock.json", (d) => d.packages?.[""]?.version),
    ],
  ];

  let expected = entries[0][1];
  if (expectedTag !== null) {
    if (!expectedTag.startsWith("v") || expectedTag.length < 2) {
      throw new Error(`Release tag must start with 'v' (got: ${JSON.stringify(expectedTag)})`);
    }
    expected = expectedTag.slice(1);
    if (!/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/.test(expected)) {
      throw new Error(`Release tag version is not valid semver: ${expectedTag}`);
    }
  }

  const mismatches = entries.filter(([, version]) => version !== expected);
  if (mismatches.length > 0) {
    console.error(`Version mismatch (expected ${expected}):`);
    for (const [file, version] of entries) {
      const marker = version === expected ? "OK  " : "DIFF";
      console.error(`  [${marker}] ${file}: ${version}`);
    }
    process.exit(1);
  }

  console.log(`All package versions match: ${expected}`);
}

main();
