#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");

function parseArgs(argv) {
  const opts = {
    profile: "release",
    target: null,
    bin: null,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--target") {
      opts.target = argv[++i] ?? null;
    } else if (arg === "--profile") {
      opts.profile = argv[++i] ?? "release";
    } else if (arg === "--debug") {
      opts.profile = "debug";
    } else if (arg === "--bin") {
      opts.bin = argv[++i] ?? null;
    } else if (arg === "-h" || arg === "--help") {
      console.log(
        "Usage: node scripts/stage-sidecar.mjs [--target <triple>] [--profile release|debug] [--bin <path>]",
      );
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  return opts;
}

function detectHostTriple() {
  const output = execFileSync("rustc", ["-vV"], { encoding: "utf8" });
  const match = output.match(/^host:\s*(\S+)$/m);
  if (!match) {
    throw new Error("Failed to determine Rust host target triple from `rustc -vV`");
  }
  return match[1];
}

function detectCargoTargetDir() {
  try {
    const output = execFileSync(
      "cargo",
      ["metadata", "--no-deps", "--format-version", "1"],
      { cwd: repoRoot, encoding: "utf8" },
    );
    const meta = JSON.parse(output);
    if (typeof meta.target_directory === "string" && meta.target_directory) {
      return meta.target_directory;
    }
  } catch {
    // Fall back to default workspace target directory.
  }
  return path.join(repoRoot, "target");
}

function resolveSourceBinary(opts) {
  if (opts.bin) {
    return path.resolve(opts.bin);
  }
  const ext = opts.target.includes("windows") ? ".exe" : "";
  const targetDirs = [detectCargoTargetDir(), path.join(repoRoot, "target")];
  const seen = new Set();
  const candidates = [];
  for (const dir of targetDirs) {
    const normalized = path.resolve(dir);
    if (seen.has(normalized)) continue;
    seen.add(normalized);
    if (opts.explicitTarget) {
      candidates.push(
        path.join(normalized, opts.target, opts.profile, `mira${ext}`),
      );
    }
    candidates.push(path.join(normalized, opts.profile, `mira${ext}`));
  }
  for (const candidate of candidates) {
    if (fs.existsSync(candidate) && fs.statSync(candidate).isFile()) {
      return candidate;
    }
  }
  const buildHint =
    opts.profile === "release"
      ? "cargo build --release --locked"
      : "cargo build --locked";
  throw new Error(
    `Companion mira binary not found (checked: ${candidates.join(", ")}). Run \`${buildHint}\` at the repo root first.`,
  );
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  opts.explicitTarget = Boolean(opts.target);
  opts.target = opts.target || detectHostTriple();

  const isWindows = opts.target.includes("windows");
  const src = resolveSourceBinary(opts);
  const destDir = path.join(repoRoot, "apps", "desktop", "src-tauri", "binaries");
  // Windows bundles mira via Tauri externalBin (requires -<triple>.exe suffix).
  // Linux bundles mira into /usr/bin/mira via deb.files/rpm.files to avoid a tauri-build 2.6.x
  // panic under Cargo's nested `target/<profile>/build/<pkg>/` layout where `mira` collides
  // with the `mira` library crate's build directory.
  const dest = path.join(
    destDir,
    isWindows ? `mira-${opts.target}.exe` : "mira",
  );

  fs.mkdirSync(destDir, { recursive: true });
  fs.copyFileSync(src, dest);
  if (!isWindows) {
    fs.chmodSync(dest, 0o755);
  }

  const bytes = fs.statSync(dest).size;
  console.log(
    `Staged sidecar: ${path.relative(repoRoot, src)} -> ${path.relative(repoRoot, dest)} (${bytes} bytes)`,
  );
}

main();
