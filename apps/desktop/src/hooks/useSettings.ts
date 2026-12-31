import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { isDaemonStateUnknown, shouldClearShutdownUnconfirmed } from "@/lib/daemonState";
import { extractErrorMessage, isTauriRuntime } from "@/services/bridge";
import { configService } from "@/services/config";
import type {
  ConfigDto,
  DaemonSnapshot,
  SaveMode,
  SettingsSnapshotDto,
} from "@/types/mira";

const DEFAULT_DRAFT: ConfigDto = {
  name: null,
  idle_timeout: 120,
  clipboard: false,
  long_text: false,
  images: false,
  files: null,
};

export type SharingPatch = Partial<
  Pick<ConfigDto, "clipboard" | "long_text" | "images" | "files">
>;

function sharingChange(snapshot: SettingsSnapshotDto, patch: SharingPatch) {
  const { config, sharing_authorized: authorized } = snapshot;
  const enabling = Boolean(patch.clipboard || patch.long_text || patch.images || patch.files);
  const next = { ...config };
  // An old scope is not consent from this account. Add only the requested grant.
  if (enabling && !authorized) {
    next.long_text = false;
    next.images = false;
    next.files = null;
  }
  Object.assign(next, patch);
  if (enabling) next.clipboard = true;
  if (!next.clipboard) {
    next.long_text = false;
    next.images = false;
    next.files = null;
  }

  let mode: SaveMode = "save_only";
  if (enabling) {
    mode = "explicit_consent";
  } else if (next.clipboard && authorized && (
    (config.long_text && !next.long_text) ||
    (config.images && !next.images) ||
    (config.files !== null && next.files === null)
  )) {
    mode = "shrink_consent";
  }
  return { next, mode };
}

interface LoadOptions {
  preserveError?: boolean;
  preserveConnectionDraft?: boolean;
}

interface PendingReload {
  opts: LoadOptions;
  resolvers: Array<(snapshot: SettingsSnapshotDto | null) => void>;
}

interface UseSettingsOptions {
  daemon: DaemonSnapshot | null;
  ipcUnknown: boolean;
  onApplied?: () => void;
  onNotify?: (
    tone: "success" | "error" | "info",
    title: string,
    detail?: string,
  ) => void;
}

export function useSettings(options: UseSettingsOptions) {
  const { onApplied, onNotify } = options;
  const [snapshot, setSnapshot] = useState<SettingsSnapshotDto | null>(null);
  const [draft, setDraft] = useState<ConfigDto>(DEFAULT_DRAFT);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [pickingFolder, setPickingFolder] = useState(false);
  const [togglingAutostart, setTogglingAutostart] = useState(false);
  const [sharingShutdownUnconfirmed, setSharingShutdownUnconfirmed] =
    useState(false);
  const [error, setError] = useState<string | null>(null);
  const latestConfigRef = useRef<ConfigDto>(DEFAULT_DRAFT);
  const snapshotRef = useRef<SettingsSnapshotDto | null>(null);
  const configGeneration = useRef(0);
  const saveInFlightRef = useRef(false);
  const pendingReloadRef = useRef<PendingReload | null>(null);
  const pickingFolderRef = useRef(false);
  const daemonUnknown = isDaemonStateUnknown(
    options.daemon,
    options.ipcUnknown,
    snapshot?.daemon_state,
  );
  const invalidTarget = draft.name !== null && draft.name.trim().length === 0;
  const hasUnsavedTargetChange = invalidTarget || Boolean(
    snapshot && (draft.name?.trim() || "") !== (snapshot.config.name?.trim() || ""),
  );
  // A native directory picker can stay open across polls, edits and tray reloads.
  const guard = useRef({ daemonUnknown, hasUnsavedTargetChange, loading, saving });
  useLayoutEffect(() => {
    guard.current = { daemonUnknown, hasUnsavedTargetChange, loading, saving };
  }, [daemonUnknown, hasUnsavedTargetChange, loading, saving]);

  const load = useCallback(
    async (opts?: LoadOptions) => {
      if (!isTauriRuntime()) {
        setLoading(false);
        return null;
      }
      if (saveInFlightRef.current) {
        // Share one post-save read without superseding the write in progress.
        return new Promise<SettingsSnapshotDto | null>((resolve) => {
          const pending = pendingReloadRef.current ??= { opts: {}, resolvers: [] };
          pending.opts.preserveError ||= opts?.preserveError;
          pending.opts.preserveConnectionDraft ||= opts?.preserveConnectionDraft;
          pending.resolvers.push(resolve);
        });
      }
      const generation = ++configGeneration.current;
      setLoading(true);
      if (!opts?.preserveError) {
        setError(null);
      }
      try {
        const next = await configService.load();
        if (generation !== configGeneration.current) return null;
        const preserveDraft = opts?.preserveConnectionDraft && snapshotRef.current !== null;
        snapshotRef.current = next;
        setSnapshot(next);
        setDraft((prev) =>
          preserveDraft
            ? {
                ...next.config,
                name: prev.name,
                idle_timeout: prev.idle_timeout,
              }
            : next.config,
        );
        latestConfigRef.current = next.config;
        return next;
      } catch (err) {
        if (generation === configGeneration.current && !opts?.preserveError) {
          setError(extractErrorMessage(err));
        }
        return null;
      } finally {
        if (generation === configGeneration.current) setLoading(false);
      }
    },
    [],
  );

  const reload = useCallback(
    (opts?: { preserveConnectionDraft?: boolean }) => load(opts),
    [load],
  );

  const markSharingShutdownUnconfirmed = useCallback(() => {
    setSharingShutdownUnconfirmed(true);
  }, []);

  const syncDaemonStatus = useCallback((live: DaemonSnapshot) => {
    const nextRunning = Boolean(live.pid);
    const nextState: SettingsSnapshotDto["daemon_state"] = nextRunning
      ? "running"
      : "stopped";
    setSnapshot((prev) => {
      if (
        !prev ||
        (prev.daemon_state === nextState && prev.daemon_running === nextRunning)
      ) {
        return prev;
      }
      const updated = {
        ...prev,
        daemon_running: nextRunning,
        daemon_state: nextState,
      };
      snapshotRef.current = updated;
      return updated;
    });
    if (shouldClearShutdownUnconfirmed(live, false, latestConfigRef.current)) {
      setSharingShutdownUnconfirmed(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const updateDraft = useCallback((patch: Partial<ConfigDto>) => {
    setDraft((prev) => {
      const merged = { ...prev, ...patch };
      // Keep dependent sharing flags consistent when clipboard is disabled.
      if (!merged.clipboard) {
        merged.long_text = false;
        merged.images = false;
        merged.files = null;
      }
      return merged;
    });
  }, []);

  const resetDraft = useCallback(() => {
    if (snapshot) {
      setDraft(snapshot.config);
    }
    setError(null);
  }, [snapshot]);

  const saveConfig = useCallback(
    async (
      targetConfig: ConfigDto,
      mode: SaveMode,
      restartDaemon = true,
      expectedRevisionOverride?: string,
      preserveConnectionDraft = false,
    ) => {
      if (saveInFlightRef.current) return false;
      saveInFlightRef.current = true;
      configGeneration.current += 1;
      let saveFailed = false;
      setLoading(false);
      setSaving(true);
      setError(null);
      try {
        const expectedRevision =
          expectedRevisionOverride ?? snapshotRef.current?.config_revision ?? "";
        const result = await configService.save({
          config: targetConfig,
          expected_revision: expectedRevision,
          mode,
          restart_daemon: restartDaemon,
        });
        if (result.sharing_shutdown_unconfirmed) setSharingShutdownUnconfirmed(true);
        snapshotRef.current = result.settings;
        setSnapshot(result.settings);
        setDraft((prev) =>
          preserveConnectionDraft
            ? {
                ...result.settings.config,
                name: prev.name,
                idle_timeout: prev.idle_timeout,
              }
            : result.settings.config,
        );
        latestConfigRef.current = result.settings.config;
        // A queued tray reload owns verification until it has a fresh config.
        if (!pendingReloadRef.current) onApplied?.();

        if (result.sharing_shutdown_unconfirmed) {
          onNotify?.(
            "error",
            "共享关闭尚未确认",
            result.warning ?? "无法确认后台已停止旧共享，请手动检查后台进程。",
          );
        } else if (result.warning) {
          onNotify?.("info", "配置已保存", result.warning);
        } else if (mode !== "save_only") {
          onNotify?.(
            "success",
            "共享设置已更新",
            result.daemon_restarted
              ? "配置已保存，后台服务已自动重启生效。"
              : "配置已保存，共享设置已就绪。",
          );
        } else {
          onNotify?.(
            "success",
            "配置已保存",
            result.daemon_restarted
              ? "后台服务已按新配置重新加载。"
              : "已原子写入 config.toml。",
          );
        }
        return true;
      } catch (err) {
        saveFailed = true;
        const msg = extractErrorMessage(err);
        setError(msg);
        onNotify?.("error", "保存配置失败", msg);
        return false;
      } finally {
        saveInFlightRef.current = false;
        const pending = pendingReloadRef.current;
        pendingReloadRef.current = null;
        // Merge failure recovery with queued reads only after releasing the save gate.
        if (pending || saveFailed) {
          const reloaded = load({
            preserveError: saveFailed || pending?.opts.preserveError,
            preserveConnectionDraft:
              (saveFailed && preserveConnectionDraft) || pending?.opts.preserveConnectionDraft,
          });
          if (pending) {
            void reloaded.then((next) => {
              for (const resolve of pending.resolvers) resolve(next);
            });
          } else if (await reloaded) {
            onApplied?.();
          }
        }
        setSaving(false);
      }
    },
    [load, onApplied, onNotify],
  );

  const save = useCallback(
    (mode: SaveMode, restartDaemon = true) =>
      invalidTarget ? Promise.resolve(false) : saveConfig(draft, mode, restartDaemon),
    [draft, invalidTarget, saveConfig],
  );

  const toggleAutostart = useCallback(
    async (enabled: boolean) => {
      setTogglingAutostart(true);
      setError(null);
      try {
        const current = await configService.setAutostart(enabled);
        setSnapshot((prev) =>
          prev ? { ...prev, autostart_enabled: current } : prev,
        );
        onNotify?.(
          "success",
          current ? "已启用桌面自启" : "已关闭桌面自启",
          current
            ? "登录系统后将自动拉起 Mira 后台连接。"
            : "已移除当前用户的 Mira 桌面自启项。",
        );
      } catch (err) {
        const msg = extractErrorMessage(err);
        setError(msg);
        onNotify?.("error", "更新自启失败", msg);
      } finally {
        setTogglingAutostart(false);
      }
    },
    [onNotify],
  );

  const toggleMinimizeToTray = useCallback(
    async (enabled: boolean) => {
      try {
        const current = await configService.setMinimizeToTray(enabled);
        setSnapshot((prev) =>
          prev ? { ...prev, minimize_to_tray: current } : prev,
        );
      } catch (err) {
        onNotify?.("error", "更新托盘行为失败", extractErrorMessage(err));
      }
    },
    [onNotify],
  );

  const toggleNotifications = useCallback(
    async (enabled: boolean) => {
      try {
        const current = await configService.setNotificationsEnabled(enabled);
        setSnapshot((prev) =>
          prev ? { ...prev, notifications_enabled: current } : prev,
        );
      } catch (err) {
        onNotify?.("error", "更新通知设置失败", extractErrorMessage(err));
      }
    },
    [onNotify],
  );

  const openFilesFolder = useCallback(async () => {
    try {
      await configService.openFilesFolder();
    } catch (err) {
      onNotify?.("error", "无法打开接收目录", extractErrorMessage(err));
    }
  }, [onNotify]);

  const canEnableSharing = useCallback((sessionSaved: boolean) => {
    if (guard.current.daemonUnknown) {
      onNotify?.("info", "连接状态未知", "请恢复控制通道后再开启共享。");
      return false;
    }
    if (guard.current.hasUnsavedTargetChange) {
      onNotify?.("info", "请先保存目标设备变更", "请前往设置页保存目标设备，再开启共享。");
      return false;
    }
    if (!sessionSaved) {
      onNotify?.("info", "请先登录小米账号", "完成扫码登录后即可开启剪贴板与文件共享。");
      return false;
    }
    return true;
  }, [onNotify]);

  const applySharingPatch = useCallback(
    async (patch: SharingPatch, sessionSaved: boolean) => {
      const latest = snapshotRef.current;
      if (guard.current.loading || guard.current.saving || !latest) return false;
      const { next, mode } = sharingChange(latest, patch);
      if (mode === "explicit_consent" && !canEnableSharing(sessionSaved)) return false;
      return saveConfig(next, mode, true, latest.config_revision, true);
    },
    [canEnableSharing, saveConfig],
  );

  const pickFilesFolder = useCallback(
    async (sessionSaved: boolean) => {
      const latest = snapshotRef.current;
      if (loading || !latest || pickingFolderRef.current || !canEnableSharing(sessionSaved)) return;
      pickingFolderRef.current = true;
      setPickingFolder(true);
      try {
        const folder = await configService.pickDirectory(latest.config.files);
        if (folder) {
          await applySharingPatch({ clipboard: true, files: folder }, sessionSaved);
        }
      } catch (err) {
        onNotify?.("error", "无法打开目录选择器", extractErrorMessage(err));
      } finally {
        pickingFolderRef.current = false;
        setPickingFolder(false);
      }
    },
    [applySharingPatch, canEnableSharing, loading, onNotify],
  );

  return {
    snapshot,
    draft,
    daemonUnknown,
    hasUnsavedTargetChange,
    invalidTarget,
    loading,
    saving,
    pickingFolder,
    togglingAutostart,
    sharingShutdownUnconfirmed,
    error,
    reload,
    syncDaemonStatus,
    markSharingShutdownUnconfirmed,
    updateDraft,
    resetDraft,
    save,
    applySharingPatch,
    toggleAutostart,
    toggleMinimizeToTray,
    toggleNotifications,
    openFilesFolder,
    pickFilesFolder,
  };
}
