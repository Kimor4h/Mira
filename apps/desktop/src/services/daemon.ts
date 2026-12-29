import { invokeCommand } from "@/services/bridge";
import type { DaemonSnapshot } from "@/types/mira";

export const daemonService = {
  status: () => invokeCommand<DaemonSnapshot>("daemon_status"),
  start: () => invokeCommand<DaemonSnapshot>("daemon_start"),
  stop: () => invokeCommand<DaemonSnapshot>("daemon_stop"),
  restart: () => invokeCommand<DaemonSnapshot>("daemon_restart"),
};
