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
 * or that it has finished checking credentials without activating disabled sharing.
 */
export function shouldClearShutdownUnconfirmed(
  daemon: DaemonSnapshot | null,
  ipcUnknown: boolean,
  config: ConfigDto,
): boolean {
  if (ipcUnknown || daemon === null) return false;
  if (daemon.pid === null) return true;
  if (
    daemon.state === "starting" ||
    daemon.state === "waiting_credentials"
  ) {
    return false;
  }
  return !hasStaleActiveSharing(daemon, config);
}

/** Both connecting and reconnecting require the companion executable. */
export function isDaemonLaunchDisabled(
  daemon: DaemonSnapshot | null,
  daemonBusy: DaemonAction | null,
): boolean {
  return daemonBusy !== null || daemon?.daemon_exe_found === false;
}

export type SharingKind = "clipboard" | "long_text" | "images" | "files";

/** The last live flags remain actionable for revocation during an IPC outage. */
export function isSharingActive(
  kind: SharingKind,
  daemon: DaemonSnapshot | null,
  config: ConfigDto,
  authorized: boolean,
): boolean {
  return Boolean(daemon?.pid && daemon[kind]) ||
    Boolean(authorized && config.clipboard && config[kind]);
}
