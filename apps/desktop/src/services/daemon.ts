import { invokeCommand, listenEvent } from "@/services/bridge";
import type {
  DaemonSnapshot,
  SyncActivityEventDto,
  TrayFeedbackDto,
} from "@/types/mira";

export const STATE_CHANGED_EVENT = "mira://state-changed";
export const SYNC_ACTIVITY_EVENT = "mira://sync-activity";
export const TRAY_FEEDBACK_EVENT = "mira://tray-feedback";

export const daemonService = {
  forceExitDesktop: (expectedFailureId: number) =>
    invokeCommand<void>("force_exit_desktop", { expectedFailureId }),
  status: () => invokeCommand<DaemonSnapshot>("daemon_status"),
  start: () => invokeCommand<DaemonSnapshot>("daemon_start"),
  stop: () => invokeCommand<DaemonSnapshot>("daemon_stop"),
  restart: () => invokeCommand<DaemonSnapshot>("daemon_restart"),
  onStateChanged: (handler: () => void) =>
    listenEvent<void>(STATE_CHANGED_EVENT, handler),
  onSyncActivity: (handler: (activity: SyncActivityEventDto) => void) =>
    listenEvent<SyncActivityEventDto>(SYNC_ACTIVITY_EVENT, handler),
  onTrayFeedback: (handler: (feedback: TrayFeedbackDto) => void) =>
    listenEvent<TrayFeedbackDto>(TRAY_FEEDBACK_EVENT, handler),
};
