#!/usr/bin/env node
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");

function updateCargoPackageVersion(relPath, nextVersion) {
  const fullPath = path.join(repoRoot, relPath);
  const raw = fs.readFileSync(fullPath, "utf8");
  const pkgIndex = raw.indexOf("[package]");
  if (pkgIndex === -1) {
    throw new Error(`Missing [package] section in ${relPath}`);
  }
  const nextSectionRel = raw.slice(pkgIndex + 9).search(/\r?\n\[/);
  const sectionEnd = nextSectionRel === -1 ? raw.length : pkgIndex + 9 + nextSectionRel;
  const section = raw.slice(pkgIndex, sectionEnd);
  if (!/^\s*version\s*=\s*"[^"]+"/m.test(section)) {
    throw new Error(`Missing package version in ${relPath}`);
  }
  const updatedSection = section.replace(
    /^(\s*version\s*=\s*")[^"]+(")/m,
    `$1${nextVersion}$2`,
  );
  fs.writeFileSync(
    fullPath,
    raw.slice(0, pkgIndex) + updatedSection + raw.slice(sectionEnd),
    "utf8",
  );
}

function updateJsonVersion(relPath, updater) {
  const fullPath = path.join(repoRoot, relPath);
  const raw = fs.readFileSync(fullPath, "utf8");
  const eol = raw.includes("\r\n") ? "\r\n" : "\n";
  const data = JSON.parse(raw);
  updater(data);
  const serialized = `${JSON.stringify(data, null, 2).replace(/\n/g, eol)}${eol}`;
  fs.writeFileSync(fullPath, serialized, "utf8");
}

function main() {
  const rawVersion = process.argv[2];
  if (!rawVersion || rawVersion === "-h" || rawVersion === "--help") {
    console.log("Usage: node scripts/bump-version.mjs <X.Y.Z|X.Y.Z-rc.1>");
    process.exit(rawVersion ? 0 : 1);
  }
  const nextVersion = rawVersion.startsWith("v") ? rawVersion.slice(1) : rawVersion;
  if (!/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/.test(nextVersion)) {
    throw new Error(`Invalid semver version: ${rawVersion}`);
  }

  updateCargoPackageVersion("crates/mira/Cargo.toml", nextVersion);
  updateCargoPackageVersion("apps/desktop/src-tauri/Cargo.toml", nextVersion);
  updateJsonVersion("apps/desktop/src-tauri/tauri.conf.json", (d) => {
    d.version = nextVersion;
  });
  updateJsonVersion("apps/desktop/package.json", (d) => {
    d.version = nextVersion;
  });
  updateJsonVersion("apps/desktop/package-lock.json", (d) => {
    d.version = nextVersion;
    if (d.packages && d.packages[""]) {
      d.packages[""].version = nextVersion;
    }
  });

  console.log(`Updated manifest versions to ${nextVersion}.`);
  console.log("Next, refresh Rust lockfiles before committing:");
  console.log("  cargo check --workspace");
  console.log("  cargo check --manifest-path apps/desktop/src-tauri/Cargo.toml");
  console.log("  node scripts/verify-version.mjs");
}

main();
