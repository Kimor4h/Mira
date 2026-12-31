#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");
const tauriDir = path.join(repoRoot, "apps", "desktop", "src-tauri");

function parseArgs(argv) {
  const opts = {
    outDir: null,
    version: null,
    arch: "x64",
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--out-dir") {
      opts.outDir = argv[++i] ?? null;
    } else if (arg === "--version") {
      opts.version = argv[++i] ?? null;
    } else if (arg === "--arch") {
      opts.arch = argv[++i] ?? "x64";
    } else if (arg === "-h" || arg === "--help") {
      console.log(
        "Usage: node scripts/package-portable.mjs [--out-dir <dir>] [--version <X.Y.Z>] [--arch x64]",
      );
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  return opts;
}

function cargoTargetDir(cwd, fallback) {
  try {
    const output = execFileSync(
      "cargo",
      ["metadata", "--no-deps", "--format-version", "1"],
      { cwd, encoding: "utf8" },
    );
    const meta = JSON.parse(output);
    if (typeof meta.target_directory === "string" && meta.target_directory) {
      return meta.target_directory;
    }
  } catch {
    // Fall back to default Cargo target directory.
  }
  return fallback;
}

function findExistingFile(candidates, label, buildHint) {
  const seen = new Set();
  const checked = [];
  for (const candidate of candidates) {
    const resolved = path.resolve(candidate);
    if (seen.has(resolved)) continue;
    seen.add(resolved);
    checked.push(resolved);
    if (fs.existsSync(resolved) && fs.statSync(resolved).isFile()) {
      return resolved;
    }
  }
  throw new Error(
    `${label} not found (checked: ${checked.join(", ")}). Run \`${buildHint}\` first.`,
  );
}

function compressWindowsZip(stageDir, archivePath) {
  const shell = process.env.PWSH || "powershell.exe";
  const psCommand =
    "$ErrorActionPreference='Stop'; Compress-Archive -Path $env:MIRA_STAGE_DIR -DestinationPath $env:MIRA_ZIP_PATH -Force";
  execFileSync(shell, ["-NoProfile", "-Command", psCommand], {
    stdio: "inherit",
    env: {
      ...process.env,
      MIRA_STAGE_DIR: stageDir,
      MIRA_ZIP_PATH: archivePath,
    },
  });
}

function main() {
  if (process.platform !== "win32") {
    throw new Error("Portable desktop .zip packaging is currently supported on Windows only");
  }

  const opts = parseArgs(process.argv.slice(2));
  const pkg = JSON.parse(
    fs.readFileSync(path.join(repoRoot, "apps", "desktop", "package.json"), "utf8"),
  );
  const version = opts.version || pkg.version;

  const rootTargetDir = cargoTargetDir(repoRoot, path.join(repoRoot, "target"));
  const desktopTargetDir = cargoTargetDir(tauriDir, path.join(tauriDir, "target"));

  const cliExe = findExistingFile(
    [
      path.join(rootTargetDir, "release", "mira.exe"),
      path.join(repoRoot, "target", "release", "mira.exe"),
    ],
    "mira.exe",
    "cargo build --release --locked",
  );
  const desktopExe = findExistingFile(
    [
      path.join(tauriDir, "target", "release", "mira-desktop.exe"),
      path.join(desktopTargetDir, "release", "mira-desktop.exe"),
    ],
    "mira-desktop.exe",
    "npm --prefix apps/desktop run tauri:bundle",
  );

  const outDir = opts.outDir
    ? path.resolve(opts.outDir)
    : path.join(tauriDir, "target", "release", "bundle", "portable");
  fs.mkdirSync(outDir, { recursive: true });

  const folderName = `Mira_${version}_${opts.arch}-portable`;
  const archivePath = path.join(outDir, `${folderName}.zip`);

  const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "mira-portable-"));
  try {
    const stageDir = path.join(tmpRoot, folderName);
    fs.mkdirSync(stageDir, { recursive: true });
    fs.copyFileSync(desktopExe, path.join(stageDir, "mira-desktop.exe"));
    fs.copyFileSync(cliExe, path.join(stageDir, "mira.exe"));
    fs.copyFileSync(path.join(repoRoot, "README.md"), path.join(stageDir, "README.md"));
    fs.copyFileSync(path.join(repoRoot, "LICENSE"), path.join(stageDir, "LICENSE"));

    if (fs.existsSync(archivePath)) {
      fs.rmSync(archivePath, { force: true });
    }
    compressWindowsZip(stageDir, archivePath);
  } finally {
    fs.rmSync(tmpRoot, { recursive: true, force: true });
  }

  const bytes = fs.statSync(archivePath).size;
  console.log(`Built portable archive: ${archivePath} (${bytes} bytes)`);
}

main();
