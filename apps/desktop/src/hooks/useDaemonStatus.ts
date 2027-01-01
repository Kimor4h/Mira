import { useCallback, useEffect, useRef, useState } from "react";
import { extractErrorMessage, isTauriRuntime } from "@/services/bridge";
import { daemonService } from "@/services/daemon";
import type { DaemonSnapshot } from "@/types/mira";

export type DaemonAction = "start" | "stop" | "restart";

const POLL_INTERVAL_MS = 2000;

export function useDaemonStatus() {
  const [snapshot, setSnapshot] = useState<DaemonSnapshot | null>(null);
  const [ipcUnknown, setIpcUnknown] = useState(false);
  const [awaitingConfigStatus, setAwaitingConfigStatus] = useState(false);
  const [exitFailureId, setExitFailureId] = useState<number | null>(null);
  const latestFailure = useRef(0);
  const markExitUnconfirmed = useCallback((id: number) => {
    if (id <= latestFailure.current) return;
    latestFailure.current = id;
    setExitFailureId(id);
  }, []);
  const clearExitFailure = useCallback(() => setExitFailureId(null), []);
  const configEpoch = useRef(0);
  const configReloadPending = useRef(false);
  const [loading, setLoading] = useState(true);
  const [busyAction, setBusyAction] = useState<DaemonAction | null>(null);
  const [error, setError] = useState<string | null>(null);

  // Separate lifecycles so background polling can never invalidate or clobber
  // user-initiated start/stop/restart actions.
  const pollInFlight = useRef(false);
  const pollSeq = useRef(0);
  const actionInFlight = useRef(false);
  const actionEpoch = useRef(0);
  const deferredPollWhileBusy = useRef(false);
  const pendingExplicitRefresh = useRef(false);
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  const refresh = useCallback(async (silent = false) => {
    if (!isTauriRuntime()) {
      setLoading(false);
      return;
    }
    // Pause polling while a user control action is executing; remember whether
    // a follow-up refresh was requested so it can run safely after the action settles.
    if (actionInFlight.current) {
      if (silent) {
        deferredPollWhileBusy.current = true;
      } else {
        pendingExplicitRefresh.current = true;
      }
      return;
    }
    if (pollInFlight.current) {
      pendingExplicitRefresh.current = true;
      return;
    }

    pollInFlight.current = true;
    const seq = ++pollSeq.current;
    const exitAtStart = latestFailure.current;
    const epoch = actionEpoch.current;
    const configAtStart = configEpoch.current;
    try {
      const next = await daemonService.status();
      if (
        mounted.current &&
        !actionInFlight.current &&
        epoch === actionEpoch.current &&
        configAtStart === configEpoch.current &&
        seq === pollSeq.current
      ) {
        // A running process can resolve the warning only if the backend has
        // invalidated the failure (for example after a tray reconnect).
        if (next.exit_failure_id != null) {
          markExitUnconfirmed(next.exit_failure_id);
        } else if (
          exitAtStart === latestFailure.current &&
          (next.pid === null || next.exit_failure_id === null)
        ) {
          setExitFailureId(null);
        }
        if (!configReloadPending.current) setAwaitingConfigStatus(false);
        setSnapshot(next);
        setIpcUnknown(false);
        if (!silent) setError(null);
      }
    } catch {
      if (
        mounted.current &&
        !actionInFlight.current &&
        epoch === actionEpoch.current &&
        configAtStart === configEpoch.current &&
        seq === pollSeq.current
      ) {
        // Background probes (including startup events) use the inline IPC warning.
        // Only explicit start/stop/restart failures should trigger a control toast.
        setIpcUnknown(true);
      }
    } finally {
      pollInFlight.current = false;
      if (mounted.current) {
        setLoading(false);
      }
      if (
        mounted.current &&
        !actionInFlight.current &&
        pendingExplicitRefresh.current
      ) {
        pendingExplicitRefresh.current = false;
        void refresh(true);
      }
    }
  }, [markExitUnconfirmed]);

  useEffect(() => {
    void refresh(false);
    if (!isTauriRuntime()) return;

    const timer = window.setInterval(() => {
      if (document.visibilityState === "visible") {
        void refresh(true);
      }
    }, POLL_INTERVAL_MS);

    const onVisible = () => {
      if (document.visibilityState === "visible") {
        void refresh(true);
      }
    };
    document.addEventListener("visibilitychange", onVisible);

    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [refresh]);

  const runAction = useCallback(
    async (action: DaemonAction) => {
      if (actionInFlight.current) return;
      actionInFlight.current = true;
      const epoch = ++actionEpoch.current;
      const exitAtStart = latestFailure.current;
      const configAtStart = configEpoch.current;
      deferredPollWhileBusy.current = false;
      setBusyAction(action);
      setError(null);

      let succeeded = false;
      try {
        const next =
          action === "start"
            ? await daemonService.start()
            : action === "stop"
              ? await daemonService.stop()
              : await daemonService.restart();
        if (mounted.current && epoch === actionEpoch.current) {
          if (exitAtStart === latestFailure.current) setExitFailureId(null);
          if (
            (action === "stop" && next.pid === null) ||
            (!configReloadPending.current && configAtStart === configEpoch.current)
          ) {
            setAwaitingConfigStatus(false);
          }
          setSnapshot(next);
          setIpcUnknown(false);
        }
        succeeded = true;
      } catch (err) {
        if (mounted.current && epoch === actionEpoch.current) {
          setError(extractErrorMessage(err));
        }
      } finally {
        actionInFlight.current = false;
        if (mounted.current) {
          setBusyAction(null);
        }
        const needFollowUpRefresh =
          pendingExplicitRefresh.current ||
          (!succeeded && deferredPollWhileBusy.current);
        deferredPollWhileBusy.current = false;
        pendingExplicitRefresh.current = false;
        if (mounted.current && needFollowUpRefresh) {
          void refresh(true);
        }
      }
    },
    [refresh],
  );

  const clearError = useCallback(() => setError(null), []);
  const beginConfigSync = useCallback(() => {
    configReloadPending.current = true;
    configEpoch.current += 1;
    setAwaitingConfigStatus(true);
  }, []);
  // A refresh can be queued behind an older poll or control operation.
  // Only a successful request begun after the save can verify the new scope.
  const refreshAfterConfig = useCallback(() => {
    configReloadPending.current = false;
    configEpoch.current += 1;
    setAwaitingConfigStatus(true);
    void refresh(false);
  }, [refresh]);
  const publicRefresh = useCallback(() => refresh(false), [refresh]);
  const start = useCallback(() => runAction("start"), [runAction]);
  const stop = useCallback(() => runAction("stop"), [runAction]);
  const restart = useCallback(() => runAction("restart"), [runAction]);

  return {
    snapshot,
    ipcUnknown,
    loading,
    busyAction,
    error,
    clearError,
    refresh: publicRefresh,
    exitFailureId,
    clearExitFailure,
    markExitUnconfirmed,
    beginConfigSync,
    refreshAfterConfig,
    awaitingConfigStatus,
    start,
    stop,
    restart,
  };
}
