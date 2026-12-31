import { useCallback, useEffect, useRef, useState } from "react";
import { shouldClearShutdownUnconfirmed } from "@/lib/daemonState";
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

interface UseSettingsOptions {
  onApplied?: () => void;
  onNotify?: (
    tone: "success" | "error" | "info",
    title: string,
    detail?: string,
  ) => void;
}

export function useSettings(options: UseSettingsOptions = {}) {
  const { onApplied, onNotify } = options;
  const [snapshot, setSnapshot] = useState<SettingsSnapshotDto | null>(null);
  const [draft, setDraft] = useState<ConfigDto>(DEFAULT_DRAFT);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [togglingAutostart, setTogglingAutostart] = useState(false);
  const [sharingShutdownUnconfirmed, setSharingShutdownUnconfirmed] =
    useState(false);
  const [error, setError] = useState<string | null>(null);
  const latestConfigRef = useRef<ConfigDto>(DEFAULT_DRAFT);

  const load = useCallback(async (opts?: { preserveError?: boolean }) => {
    if (!isTauriRuntime()) {
      setLoading(false);
      return null;
    }
    setLoading(true);
    if (!opts?.preserveError) {
      setError(null);
    }
    try {
      const next = await configService.load();
      setSnapshot(next);
      setDraft(next.config);
      latestConfigRef.current = next.config;
      if (next.daemon_state === "stopped") {
        setSharingShutdownUnconfirmed(false);
      }
      return next;
    } catch (err) {
      if (!opts?.preserveError) {
        setError(extractErrorMessage(err));
      }
      return null;
    } finally {
      setLoading(false);
    }
  }, []);

  const reload = useCallback(() => load(), [load]);

  const syncDaemonStatus = useCallback((live: DaemonSnapshot) => {
    const nextRunning = Boolean(live.pid);
    const nextState = nextRunning ? "running" : "stopped";
    setSnapshot((prev) => {
      if (
        !prev ||
        (prev.daemon_state === nextState && prev.daemon_running === nextRunning)
      ) {
        return prev;
      }
      return {
        ...prev,
        daemon_running: nextRunning,
        daemon_state: nextState,
      };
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
      setSaving(true);
      setError(null);
      try {
        const expectedRevision =
          expectedRevisionOverride ?? snapshot?.config_revision ?? "";
        const result = await configService.save({
          config: targetConfig,
          expected_revision: expectedRevision,
          mode,
          restart_daemon: restartDaemon,
        });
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
        setSharingShutdownUnconfirmed(result.sharing_shutdown_unconfirmed);
        onApplied?.();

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
        const msg = extractErrorMessage(err);
        setError(msg);
        onNotify?.("error", "保存配置失败", msg);
        // Always reload real disk & daemon state after any rejection or failure
        // (e.g. stale_config, consent_required, or authorize_failed) without wiping `error`.
        await load({ preserveError: true });
        onApplied?.();
        return false;
      } finally {
        setSaving(false);
      }
    },
    [load, onApplied, onNotify, snapshot?.config_revision],
  );

  const save = useCallback(
    (mode: SaveMode, restartDaemon = true) =>
      saveConfig(draft, mode, restartDaemon),
    [draft, saveConfig],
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

  const applySharingPatch = useCallback(
    async (
      patch: Partial<Pick<ConfigDto, "clipboard" | "long_text" | "images" | "files">>,
      sessionSaved: boolean,
    ) => {
      if (loading || !snapshot) return false;

      const current = snapshot.config;
      const expectedRevision = snapshot.config_revision;
      const authorized = snapshot.sharing_authorized;

      const next: ConfigDto = { ...current, ...patch };
      if (!next.clipboard) {
        next.long_text = false;
        next.images = false;
        next.files = null;
      }

      if (!next.clipboard) {
        return saveConfig(next, "save_only", true, expectedRevision, true);
      }

      const isSubset =
        current.clipboard &&
        (!next.long_text || current.long_text) &&
        (!next.images || current.images) &&
        (next.files === null || next.files === current.files);

      const isDisablingOrNarrowing =
        (current.long_text && !next.long_text) ||
        (current.images && !next.images) ||
        (current.files !== null && next.files === null);

      if (isDisablingOrNarrowing && isSubset) {
        const mode: SaveMode = authorized ? "shrink_consent" : "save_only";
        return saveConfig(next, mode, true, expectedRevision, true);
      }

      if (!sessionSaved) {
        onNotify?.(
          "info",
          "请先登录小米账号",
          "完成扫码登录后即可开启剪贴板与文件共享。",
        );
        return false;
      }

      return saveConfig(next, "explicit_consent", true, expectedRevision, true);
    },
    [loading, onNotify, saveConfig, snapshot],
  );

  const pickFilesFolder = useCallback(
    async (sessionSaved: boolean) => {
      if (loading || !snapshot) return;
      if (!sessionSaved) {
        onNotify?.(
          "info",
          "请先登录小米账号",
          "完成扫码登录后即可开启文件共享。",
        );
        return;
      }
      try {
        const folder = await configService.pickDirectory(snapshot.config.files);
        if (folder) {
          await applySharingPatch({ clipboard: true, files: folder }, sessionSaved);
        }
      } catch (err) {
        onNotify?.("error", "无法打开目录选择器", extractErrorMessage(err));
      }
    },
    [applySharingPatch, loading, onNotify, snapshot],
  );

  return {
    snapshot,
    draft,
    loading,
    saving,
    togglingAutostart,
    sharingShutdownUnconfirmed,
    error,
    reload,
    syncDaemonStatus,
    updateDraft,
    resetDraft,
    save,
    saveConfig,
    applySharingPatch,
    toggleAutostart,
    toggleMinimizeToTray,
    toggleNotifications,
    openFilesFolder,
    pickFilesFolder,
  };
}
