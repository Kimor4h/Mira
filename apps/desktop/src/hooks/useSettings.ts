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
        setDraft(result.settings.config);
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
            "共享授权已更新",
            result.daemon_restarted
              ? "配置已保存并授权，后台服务已自动重启生效。"
              : "配置已保存并完成当前账号共享授权。",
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

  const pickFilesFolder = useCallback(async () => {
    try {
      const folder = await configService.pickDirectory(draft.files);
      if (folder) {
        updateDraft({ clipboard: true, files: folder });
      }
    } catch (err) {
      onNotify?.("error", "无法打开目录选择器", extractErrorMessage(err));
    }
  }, [draft.files, onNotify, updateDraft]);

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
    toggleAutostart,
    toggleMinimizeToTray,
    pickFilesFolder,
  };
}
