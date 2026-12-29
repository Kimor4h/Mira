import type { DaemonAction } from "@/hooks/useDaemonStatus";
import type {
  ConfigDto,
  DaemonRuntimeState,
  DaemonSnapshot,
} from "@/types/mira";

/**
 * Computes whether daemon runtime status is currently unknown.
 * Once a live daemon IPC poll or control action succeeds (`daemon !== null && !ipcUnknown`),
 * it supersedes any older `unknown` value cached inside `settings.snapshot`.
 */
export function isDaemonStateUnknown(
  daemon: DaemonSnapshot | null,
  ipcUnknown: boolean,
  settingsDaemonState: DaemonRuntimeState | undefined,
): boolean {
  if (ipcUnknown) return true;
  if (daemon !== null) return false;
  return settingsDaemonState === "unknown";
}

/**
 * Returns `true` when the live running daemon still reports sharing flags that are disabled
 * in the persisted local config.
 */
export function hasStaleActiveSharing(
  daemon: DaemonSnapshot | null,
  config: ConfigDto,
): boolean {
  if (!daemon?.pid) return false;
  return (
    (daemon.clipboard && !config.clipboard) ||
    (daemon.long_text && !config.long_text) ||
    (daemon.images && !config.images) ||
    (daemon.files && !config.files)
  );
}

/**
 * Returns `true` once a fresh live IPC response confirms either that the daemon has stopped
 * or that it is running without any sharing capability disabled in `config`.
 */
export function shouldClearShutdownUnconfirmed(
  daemon: DaemonSnapshot | null,
  ipcUnknown: boolean,
  config: ConfigDto,
): boolean {
  if (ipcUnknown || daemon === null) return false;
  return !daemon.pid || !hasStaleActiveSharing(daemon, config);
}

/**
 * Stopping an already-running daemon uses IPC (`control::stop()`) and does not require locating
 * the companion `mira` executable; only starting a stopped daemon requires it.
 */
export function isDaemonToggleDisabled(
  running: boolean,
  daemon: DaemonSnapshot | null,
  daemonBusy: DaemonAction | null,
): boolean {
  if (daemonBusy !== null) return true;
  if (running) return false;
  return daemon?.daemon_exe_found === false;
}

/**
 * Restarting the daemon needs to spawn a fresh `mira` process, so it requires the companion exe.
 */
export function isDaemonRestartDisabled(
  daemon: DaemonSnapshot | null,
  daemonBusy: DaemonAction | null,
): boolean {
  return daemonBusy !== null || daemon?.daemon_exe_found === false;
}
