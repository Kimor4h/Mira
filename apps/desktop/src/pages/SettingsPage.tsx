import {
  AlertTriangle,
  AppWindow,
  Bell,
  Clipboard,
  ExternalLink,
  FileText,
  FolderOpen,
  Image as ImageIcon,
  Monitor,
  Moon,
  Power,
  RotateCcw,
  Save,
  Sparkles,
  Sun,
  X,
} from "lucide-react";
import { useMemo } from "react";
import { DetentSlider } from "@/components/motion/DetentSlider";
import { InkSwitch } from "@/components/motion/InkSwitch";
import { SlidingSegmented } from "@/components/motion/SlidingSegmented";
import { Button } from "@/components/ui/Button";
import { Card, CardHeader } from "@/components/ui/Card";
import { AppIcon } from "@/components/ui/Icon";
import { StatusBadge } from "@/components/ui/StatusBadge";
import {
  sameSharingScope,
  type ConfigDto,
  type DeviceDto,
  type SaveMode,
  type SettingsSnapshotDto,
  type ThemeMode,
} from "@/types/mira";

interface SettingsPageProps {
  snapshot: SettingsSnapshotDto | null;
  draft: ConfigDto;
  sessionSaved: boolean;
  loading: boolean;
  saving: boolean;
  pickingFolder: boolean;
  togglingAutostart: boolean;
  error: string | null;
  knownDevices: DeviceDto[];
  theme: ThemeMode;
  reducedMotion: boolean;
  onThemeChange: (mode: ThemeMode) => void;
  onToggleReducedMotion: () => void;
  onUpdateDraft: (patch: Partial<ConfigDto>) => void;
  onResetDraft: () => void;
  onSave: (mode: SaveMode, restartDaemon: boolean) => Promise<boolean>;
  onApplySharingPatch: (
    patch: Partial<Pick<ConfigDto, "clipboard" | "long_text" | "images" | "files">>,
  ) => void;
  onNotify: (
    tone: "success" | "error" | "info",
    title: string,
    detail?: string,
  ) => void;
  onToggleAutostart: (enabled: boolean) => void;
  onToggleMinimizeToTray: (enabled: boolean) => void;
  onToggleNotifications: (enabled: boolean) => void;
  onOpenFilesFolder: () => void;
  onPickFilesFolder: () => void;
}

const NEXT_THEME: Record<ThemeMode, ThemeMode> = {
  system: "light",
  light: "dark",
  dark: "system",
};

const THEME_TEXT: Record<ThemeMode, string> = {
  system: "跟随系统",
  light: "浅色",
  dark: "深色",
};

type TargetMode = "auto" | "named";

const IDLE_DETENTS = [30, 60, 120, 180, 300, 600];

function folderDisplayName(path: string | null): string {
  if (!path) return "点击选择目录";
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? path;
}

function normalizeTargetName(value: string | null): string | null {
  const trimmed = value?.trim() ?? "";
  return trimmed.length > 0 ? trimmed : null;
}

export function SettingsPage({
  snapshot,
  draft,
  sessionSaved,
  loading,
  saving,
  pickingFolder,
  togglingAutostart,
  error,
  knownDevices,
  theme,
  reducedMotion,
  onThemeChange,
  onToggleReducedMotion,
  onUpdateDraft,
  onResetDraft,
  onSave,
  onApplySharingPatch,
  onNotify,
  onToggleAutostart,
  onToggleMinimizeToTray,
  onToggleNotifications,
  onOpenFilesFolder,
  onPickFilesFolder,
}: SettingsPageProps) {
  const targetMode: TargetMode = draft.name !== null ? "named" : "auto";

  const uniqueDeviceNames = useMemo(() => {
    const names = new Set<string>();
    for (const device of knownDevices) {
      if (device.name?.trim()) names.add(device.name.trim());
    }
    return Array.from(names);
  }, [knownDevices]);

  const isDirty = useMemo(() => {
    if (!snapshot) return false;
    const saved = snapshot.config;
    return (
      !sameSharingScope(draft, saved) || draft.idle_timeout !== saved.idle_timeout
    );
  }, [draft, snapshot]);

  const needsAuthorization = useMemo(() => {
    if (!draft.clipboard) return false;
    if (!snapshot) return true;
    return !snapshot.sharing_authorized || !sameSharingScope(draft, snapshot.config);
  }, [draft, snapshot]);

  const hasUnsavedTargetChange = useMemo(() => {
    if (!snapshot) return false;
    return (
      normalizeTargetName(draft.name) !==
      normalizeTargetName(snapshot.config.name)
    );
  }, [draft.name, snapshot]);

  const handleModeChange = (mode: TargetMode) => {
    if (mode === "auto") {
      onUpdateDraft({ name: null });
    } else {
      onUpdateDraft({
        name: draft.name ?? uniqueDeviceNames[0] ?? "",
      });
    }
  };

  const handlePrimarySave = async () => {
    if (needsAuthorization && !sessionSaved) {
      onNotify(
        "info",
        "请先登录小米账号",
        "完成扫码登录后即可启用剪贴板与文件共享。",
      );
      return;
    }
    await onSave(needsAuthorization ? "explicit_consent" : "save_only", true);
  };

  const guardTargetBeforeEnable = (enabling: boolean): boolean => {
    if (!enabling || !hasUnsavedTargetChange) return true;
    onNotify(
      "info",
      "请先保存目标设备变更",
      "你已修改连接目标设备尚未保存，请先点击底部「保存」确认目标范围后再开启共享。",
    );
    return false;
  };

  const handleSharingPatch = (
    patch: Partial<Pick<ConfigDto, "clipboard" | "long_text" | "images" | "files">>,
  ) => {
    const enabling =
      patch.clipboard === true ||
      patch.long_text === true ||
      patch.images === true ||
      (patch.files !== undefined && patch.files !== null);
    if (!guardTargetBeforeEnable(enabling)) {
      return;
    }
    onApplySharingPatch(patch);
  };

  const handlePickFilesFolder = () => {
    if (!guardTargetBeforeEnable(true)) {
      return;
    }
    onPickFilesFolder();
  };

  const sharingDisabled = saving || loading || snapshot === null;
  const savedSharing = snapshot?.config ?? draft;

  const sharingBadge = savedSharing.clipboard
    ? snapshot?.sharing_authorized
      ? { label: "已启用", tone: "emerald" as const }
      : { label: "待生效", tone: "amber" as const }
    : { label: "已关闭", tone: "slate" as const };

  const showSaveBar = isDirty || needsAuthorization;

  return (
    <div className="space-y-2.5">
      {error && (
        <div className="flex items-center gap-2 rounded-2xl border border-rose-500/25 bg-rose-500/10 px-3 py-2 text-xs text-rose-700 dark:text-rose-300">
          <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
          <span>{error}</span>
        </div>
      )}

      {/* Connection Policy Card */}
      <Card>
        <div className="mb-2 flex items-center justify-between gap-2">
          <h2 className="text-[13px] font-semibold text-[var(--mira-text)]">
            连接与保活
          </h2>
          <div className="w-44">
            <SlidingSegmented
              ariaLabel="选择设备连接模式"
              value={targetMode}
              onChange={handleModeChange}
              options={[
                { value: "auto", label: "自动发现" },
                { value: "named", label: "指定设备" },
              ]}
            />
          </div>
        </div>

        {targetMode === "named" && (
          <div className="mira-surface-subtle mb-2.5 space-y-1.5 rounded-xl p-2">
            <input
              type="text"
              value={draft.name ?? ""}
              onChange={(e) => onUpdateDraft({ name: e.target.value })}
              placeholder="设备广播全名，例如 Redmi K40 Gaming"
              maxLength={255}
              className="w-full rounded-lg border border-[var(--mira-border-strong)] bg-[var(--mira-surface)] px-2.5 py-1 text-xs text-[var(--mira-text)] outline-none focus:border-blue-500"
            />
            {uniqueDeviceNames.length > 0 && (
              <div className="flex flex-wrap items-center gap-1">
                {uniqueDeviceNames.map((name) => (
                  <button
                    key={name}
                    type="button"
                    onClick={() => onUpdateDraft({ name })}
                    className="mira-pressable cursor-pointer rounded-md border border-[var(--mira-border)] bg-[var(--mira-surface)] px-2 py-0.5 text-[11px] text-[var(--mira-text-secondary)] hover:border-blue-500/40 hover:text-blue-600 dark:hover:text-blue-300"
                  >
                    {name}
                  </button>
                ))}
              </div>
            )}
          </div>
        )}

        <DetentSlider
          value={draft.idle_timeout}
          min={10}
          max={600}
          detents={IDLE_DETENTS}
          onChange={(idle_timeout) => onUpdateDraft({ idle_timeout })}
          disabled={saving}
        />
      </Card>

      {/* 2x2 Bento Sharing Tiles */}
      <Card>
        <CardHeader
          title="剪贴板与文件共享"
          action={<StatusBadge label={sharingBadge.label} tone={sharingBadge.tone} />}
        />

        {hasUnsavedTargetChange && (
          <div className="mb-2 rounded-xl border border-amber-500/25 bg-amber-500/10 px-2.5 py-1.5 text-[11px] text-amber-800 dark:text-amber-200">
            目标设备变更尚未保存；开启或扩展共享前请先点击底部「保存」确认生效范围。
          </div>
        )}

        <div className="grid grid-cols-2 gap-2">
          {/* Short text */}
          <div className="mira-surface-subtle flex flex-col justify-between gap-2 rounded-xl p-2.5">
            <div className="flex items-center justify-between gap-2">
              <div className="flex h-7 w-7 items-center justify-center rounded-lg bg-blue-500/10 text-blue-600 dark:text-blue-400">
                <Clipboard className="h-3.5 w-3.5" />
              </div>
              <InkSwitch
                checked={savedSharing.clipboard}
                onChange={(clipboard) => handleSharingPatch({ clipboard })}
                disabled={sharingDisabled}
                label="启用短文本剪贴板双向同步"
              />
            </div>
            <div>
              <div className="text-xs font-medium text-[var(--mira-text)]">
                短文本
              </div>
              <div className="text-[10px] text-[var(--mira-text-muted)]">
                UTF-8 ≤ 3 KiB
              </div>
            </div>
          </div>

          {/* Long text */}
          <div className="mira-surface-subtle flex flex-col justify-between gap-2 rounded-xl p-2.5">
            <div className="flex items-center justify-between gap-2">
              <div className="flex h-7 w-7 items-center justify-center rounded-lg bg-blue-500/10 text-blue-600 dark:text-blue-400">
                <FileText className="h-3.5 w-3.5" />
              </div>
              <InkSwitch
                checked={savedSharing.long_text}
                onChange={(long_text) =>
                  handleSharingPatch(
                    long_text
                      ? { clipboard: true, long_text: true }
                      : { long_text: false },
                  )
                }
                disabled={sharingDisabled}
                label="启用实验性长文本同步"
              />
            </div>
            <div>
              <div className="text-xs font-medium text-[var(--mira-text)]">
                长文本
              </div>
              <div className="text-[10px] text-[var(--mira-text-muted)]">
                实验性 ≤ 60 KiB
              </div>
            </div>
          </div>

          {/* Images */}
          <div className="mira-surface-subtle flex flex-col justify-between gap-2 rounded-xl p-2.5">
            <div className="flex items-center justify-between gap-2">
              <div className="flex h-7 w-7 items-center justify-center rounded-lg bg-blue-500/10 text-blue-600 dark:text-blue-400">
                <ImageIcon className="h-3.5 w-3.5" />
              </div>
              <InkSwitch
                checked={savedSharing.images}
                onChange={(images) =>
                  handleSharingPatch(
                    images
                      ? { clipboard: true, images: true }
                      : { images: false },
                  )
                }
                disabled={sharingDisabled}
                label="启用实验性单张图片同步"
              />
            </div>
            <div>
              <div className="text-xs font-medium text-[var(--mira-text)]">
                单张图片
              </div>
              <div className="text-[10px] text-[var(--mira-text-muted)]">
                PNG ≤ 4 MiB
              </div>
            </div>
          </div>

          {/* Files Folder */}
          <div className="mira-surface-subtle flex flex-col justify-between gap-2 rounded-xl p-2.5">
            <div className="flex items-center justify-between gap-1.5">
              <div className="flex h-7 w-7 items-center justify-center rounded-lg bg-blue-500/10 text-blue-600 dark:text-blue-400">
                <FolderOpen className="h-3.5 w-3.5" />
              </div>
              <div className="flex items-center gap-1">
                {savedSharing.files && (
                  <>
                    <button
                      type="button"
                      title="打开接收目录"
                      aria-label="打开接收目录"
                      onClick={onOpenFilesFolder}
                      disabled={sharingDisabled}
                      className="mira-pressable flex h-6 w-6 cursor-pointer items-center justify-center rounded-lg text-[var(--mira-text-muted)] hover:bg-blue-500/10 hover:text-blue-600 dark:hover:text-blue-400"
                    >
                      <ExternalLink className="h-3.5 w-3.5" />
                    </button>
                    <button
                      type="button"
                      title="关闭文件共享"
                      aria-label="关闭文件共享"
                      onClick={() => handleSharingPatch({ files: null })}
                      disabled={sharingDisabled}
                      className="mira-pressable flex h-6 w-6 cursor-pointer items-center justify-center rounded-lg text-[var(--mira-text-muted)] hover:bg-rose-500/10 hover:text-rose-500"
                    >
                      <X className="h-3.5 w-3.5" />
                    </button>
                  </>
                )}
                <button
                  type="button"
                  onClick={handlePickFilesFolder}
                  disabled={sharingDisabled || pickingFolder}
                  className="mira-pressable cursor-pointer rounded-lg border border-[var(--mira-border-strong)] bg-[var(--mira-surface)] px-2 py-1 text-[11px] font-medium text-[var(--mira-text)] hover:border-blue-500/40 disabled:cursor-not-allowed disabled:opacity-50"
                >
                  {pickingFolder ? "选择中" : savedSharing.files ? "更换" : "选目录"}
                </button>
              </div>
            </div>
            <div className="min-w-0">
              <div className="text-xs font-medium text-[var(--mira-text)]">
                文件目录
              </div>
              <div
                title={savedSharing.files ?? undefined}
                className="truncate text-[10px] text-[var(--mira-text-muted)]"
              >
                {folderDisplayName(savedSharing.files)}
              </div>
            </div>
          </div>
        </div>
      </Card>

      {/* Compact 2x2 System & Appearance Tiles */}
      <div className="grid grid-cols-2 gap-2">
        <div className="mira-surface flex items-center justify-between gap-2 rounded-2xl px-3 py-2">
          <div className="flex min-w-0 items-center gap-2">
            <div className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg bg-slate-500/10 text-[var(--mira-text-secondary)]">
              <AppIcon icon={Power} className="h-3.5 w-3.5" />
            </div>
            <div className="min-w-0">
              <div className="truncate text-xs font-medium text-[var(--mira-text)]">
                桌面自启
              </div>
              <div className="truncate text-[10px] text-[var(--mira-text-muted)]">
                {snapshot?.autostart_supported === false ? "未找到 mira" : "自启后台"}
              </div>
            </div>
          </div>
          <InkSwitch
            checked={Boolean(snapshot?.autostart_enabled)}
            onChange={onToggleAutostart}
            disabled={
              togglingAutostart || snapshot?.autostart_supported === false
            }
            label="登录桌面时自动启动 Mira 后台"
          />
        </div>

        <div className="mira-surface flex items-center justify-between gap-2 rounded-2xl px-3 py-2">
          <div className="flex min-w-0 items-center gap-2">
            <div className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg bg-slate-500/10 text-[var(--mira-text-secondary)]">
              <AppIcon icon={AppWindow} className="h-3.5 w-3.5" />
            </div>
            <div className="min-w-0">
              <div className="truncate text-xs font-medium text-[var(--mira-text)]">
                关窗托盘
              </div>
              <div className="truncate text-[10px] text-[var(--mira-text-muted)]">
                {snapshot?.tray_available === false ? "托盘不可用" : "最小化到托盘"}
              </div>
            </div>
          </div>
          <InkSwitch
            checked={Boolean(
              snapshot?.tray_available !== false && snapshot?.minimize_to_tray,
            )}
            onChange={onToggleMinimizeToTray}
            disabled={snapshot?.tray_available === false}
            label="关闭窗口时最小化到系统托盘"
          />
        </div>

        <button
          type="button"
          onClick={() => onThemeChange(NEXT_THEME[theme])}
          className="mira-surface mira-pressable flex cursor-pointer items-center justify-between gap-2 rounded-2xl px-3 py-2 text-left"
        >
          <div className="flex min-w-0 items-center gap-2">
            <div className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg bg-slate-500/10 text-[var(--mira-text-secondary)]">
              <AppIcon
                icon={theme === "light" ? Sun : theme === "dark" ? Moon : Monitor}
                className="h-3.5 w-3.5"
              />
            </div>
            <div className="min-w-0">
              <div className="truncate text-xs font-medium text-[var(--mira-text)]">
                界面主题
              </div>
              <div className="truncate text-[10px] text-[var(--mira-text-muted)]">
                {THEME_TEXT[theme]}
              </div>
            </div>
          </div>
          <span className="shrink-0 rounded-lg bg-slate-500/10 px-2 py-0.5 text-[10px] font-medium text-[var(--mira-text-secondary)]">
            切换
          </span>
        </button>

        <div className="mira-surface flex items-center justify-between gap-2 rounded-2xl px-3 py-2">
          <div className="flex min-w-0 items-center gap-2">
            <div className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg bg-slate-500/10 text-[var(--mira-text-secondary)]">
              <AppIcon icon={Sparkles} className="h-3.5 w-3.5" />
            </div>
            <div className="min-w-0">
              <div className="truncate text-xs font-medium text-[var(--mira-text)]">
                微动效
              </div>
              <div className="truncate text-[10px] text-[var(--mira-text-muted)]">
                {reducedMotion ? "已减弱" : "已开启"}
              </div>
            </div>
          </div>
          <InkSwitch
            checked={!reducedMotion}
            onChange={onToggleReducedMotion}
            label="切换界面微动效"
          />
        </div>

        <div className="mira-surface col-span-2 flex items-center justify-between gap-2 rounded-2xl px-3 py-2">
          <div className="flex min-w-0 items-center gap-2">
            <div className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg bg-slate-500/10 text-[var(--mira-text-secondary)]">
              <AppIcon icon={Bell} className="h-3.5 w-3.5" />
            </div>
            <div className="min-w-0">
              <div className="truncate text-xs font-medium text-[var(--mira-text)]">
                同步 Toast 提示
              </div>
              <div className="truncate text-[10px] text-[var(--mira-text-muted)]">
                收到剪贴板文本、图片或文件时在窗口内弹出轻量提示
              </div>
            </div>
          </div>
          <InkSwitch
            checked={snapshot?.notifications_enabled ?? true}
            onChange={onToggleNotifications}
            label="开启实时同步 Toast 提示"
          />
        </div>
      </div>

      {/* Inline Save Bar (no overlap, no scroll needed) */}
      {showSaveBar && (
        <div className="mira-toast-enter mira-surface flex items-center justify-between gap-2 rounded-2xl px-3 py-2">
          <span className="text-xs font-medium text-[var(--mira-text-secondary)]">
            {isDirty ? "有未保存的配置" : "共享配置待生效"}
          </span>
          <div className="flex items-center gap-1.5">
            {isDirty && (
              <Button
                variant="ghost"
                size="sm"
                icon={<RotateCcw className="h-3.5 w-3.5" />}
                onClick={onResetDraft}
                disabled={saving}
              >
                还原
              </Button>
            )}
            <Button
              variant="primary"
              size="sm"
              icon={<Save className="h-3.5 w-3.5" />}
              onClick={() => void handlePrimarySave()}
              disabled={loading || saving}
            >
              {saving ? "保存中" : isDirty ? "保存" : "立即启用"}
            </Button>
          </div>
        </div>
      )}
    </div>
  );
}
