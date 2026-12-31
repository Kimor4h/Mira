#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const desktopDir = path.resolve(__dirname, "..");
const repoRoot = path.resolve(desktopDir, "..", "..");

function run(cmd, args, cwd) {
  const result = spawnSync(cmd, args, {
    cwd,
    stdio: "inherit",
  });
  if (result.error) {
    throw result.error;
  }
  if (result.status !== 0) {
    process.exit(result.status ?? 1);
  }
}

function platformOverlayConfig() {
  if (process.platform === "win32") {
    return "src-tauri/tauri.bundle.windows.conf.json";
  }
  if (process.platform === "linux") {
    return "src-tauri/tauri.bundle.linux.conf.json";
  }
  throw new Error(`Unsupported desktop bundle platform: ${process.platform}`);
}

function defaultBundlesForPlatform() {
  if (process.platform === "win32") {
    return "nsis";
  }
  if (process.platform === "linux") {
    return "deb,rpm";
  }
  throw new Error(`Unsupported desktop bundle platform: ${process.platform}`);
}

function main() {
  const passthrough = process.argv.slice(2);
  const stageArgs = [path.join(repoRoot, "scripts", "stage-sidecar.mjs")];

  let hasBundles = false;
  for (let i = 0; i < passthrough.length; i += 1) {
    const arg = passthrough[i];
    if (arg === "--target" || arg === "-t") {
      const value = passthrough[i + 1];
      if (value) {
        stageArgs.push("--target", value);
      }
    } else if (arg.startsWith("--target=")) {
      stageArgs.push("--target", arg.slice("--target=".length));
    } else if (arg === "--debug" || arg === "-d") {
      stageArgs.push("--debug");
    } else if (
      arg === "--bundles" ||
      arg === "-b" ||
      arg.startsWith("--bundles=") ||
      arg.startsWith("-b=")
    ) {
      hasBundles = true;
    }
  }

  run(process.execPath, stageArgs, repoRoot);

  const tauriCli = path.join(
    desktopDir,
    "node_modules",
    "@tauri-apps",
    "cli",
    "tauri.js",
  );
  const tauriArgs = [
    tauriCli,
    "build",
    "--config",
    "src-tauri/tauri.bundle.conf.json",
    "--config",
    platformOverlayConfig(),
  ];
  if (!hasBundles) {
    tauriArgs.push("--bundles", defaultBundlesForPlatform());
  }
  tauriArgs.push(...passthrough);

  run(process.execPath, tauriArgs, desktopDir);
}

main();
