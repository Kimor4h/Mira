import { invokeCommand, listenEvent } from "@/services/bridge";
import type { DaemonSnapshot, SyncActivityDto } from "@/types/mira";

export const STATE_CHANGED_EVENT = "mira://state-changed";
export const SYNC_ACTIVITY_EVENT = "mira://sync-activity";

export const daemonService = {
  status: () => invokeCommand<DaemonSnapshot>("daemon_status"),
  start: () => invokeCommand<DaemonSnapshot>("daemon_start"),
  stop: () => invokeCommand<DaemonSnapshot>("daemon_stop"),
  restart: () => invokeCommand<DaemonSnapshot>("daemon_restart"),
  onStateChanged: (handler: () => void) =>
    listenEvent<void>(STATE_CHANGED_EVENT, handler),
  onSyncActivity: (handler: (activity: SyncActivityDto) => void) =>
    listenEvent<SyncActivityDto>(SYNC_ACTIVITY_EVENT, handler),
};
