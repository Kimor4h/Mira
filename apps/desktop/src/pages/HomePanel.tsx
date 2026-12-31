import {
  Activity,
  AlertTriangle,
  Clipboard,
  Cpu,
  ExternalLink,
  FileText,
  FolderOpen,
  Image as ImageIcon,
  Laptop,
  MoreHorizontal,
  QrCode,
  Radar,
  RotateCw,
  Settings,
  ShieldCheck,
  SlidersHorizontal,
  Smartphone,
  Sparkles,
  Tablet,
} from "lucide-react";
import miraLogo from "@/assets/mira-logo.png";
import { InkSwitch } from "@/components/motion/InkSwitch";
import { SlidingSegmented } from "@/components/motion/SlidingSegmented";
import { AppIcon } from "@/components/ui/Icon";
import type { DaemonAction } from "@/hooks/useDaemonStatus";
import {
  hasStaleActiveSharing,
  isDaemonRestartDisabled,
  isDaemonToggleDisabled,
} from "@/lib/daemonState";
import {
  describeSyncActivity,
  phaseMeta,
  type ConfigDto,
  type DaemonSnapshot,
  type DeviceDto,
  type NavTab,
  type SyncActivityDto,
} from "@/types/mira";

export type SharingToggle = "clipboard" | "long_text" | "images";

interface HomePanelProps {
  daemon: DaemonSnapshot | null;
  daemonUnknown: boolean;
  daemonBusy: DaemonAction | null;
  sessionSaved: boolean;
  deviceReady: boolean;
  config: ConfigDto;
  settingsLoading?: boolean;
  sharingAuthorized: boolean;
  sharingShutdownUnconfirmed: boolean;
  savingConfig: boolean;
  scanning: boolean;
  animateDockPop: boolean;
  newlyConnectedKeys: ReadonlySet<string>;
  onToggleDaemon: (start: boolean) => void;
  onRestartDaemon: () => void;
  onSwitchMode: (mode: "auto" | "named") => void;
  onQuickToggleSharing: (kind: SharingToggle, enabled: boolean) => void;
  latestActivity?: SyncActivityDto | null;
  onOpenFilesFolder?: () => void;
  onScan: () => void;
  onNavigate: (tab: NavTab) => void;
}

function DeviceBubbleIcon({ device }: { device: DeviceDto }) {
  if (device.device_type === 1) {
    return (
      <AppIcon
        icon={Smartphone}
        className="h-5 w-5 text-blue-600 dark:text-blue-400"
      />
    );
  }
  if (device.device_type === 2) {
    return (
      <AppIcon
        icon={Tablet}
        className="h-5 w-5 -rotate-90 text-violet-600 dark:text-violet-400"
      />
    );
  }
  if (device.device_type === 14) {
    return (
      <AppIcon
        icon={Laptop}
        className="h-5 w-5 text-emerald-600 dark:text-emerald-400"
      />
    );
  }
  return (
    <AppIcon
      icon={Cpu}
      className="h-5 w-5 text-slate-600 dark:text-slate-300"
    />
  );
}

export function HomePanel({
  daemon,
  daemonUnknown,
  daemonBusy,
  sessionSaved,
  deviceReady,
  config,
  settingsLoading = false,
  sharingAuthorized,
  sharingShutdownUnconfirmed,
  savingConfig,
  scanning,
  animateDockPop,
  newlyConnectedKeys,
  onToggleDaemon,
  onRestartDaemon,
  onSwitchMode,
  onQuickToggleSharing,
  latestActivity = null,
  onOpenFilesFolder,
  onScan,
  onNavigate,
}: HomePanelProps) {
  const running = Boolean(daemon?.pid) && !daemonUnknown;
  const meta = phaseMeta(daemon?.state ?? "stopped");
  const mode: "auto" | "named" = config.name !== null ? "named" : "auto";

  // Show only actually connected devices (up to 3 bubbles); hide the whole dock when empty.
  const connectedDevices = running ? (daemon?.devices ?? []).slice(0, 3) : [];
  const hasConnectedDevices = connectedDevices.length > 0;

  function sharingToggle(kind: SharingToggle) {
    const live = Boolean(running && daemon?.[kind]);
    const configured = config.clipboard && config[kind];
    const authorized = configured && sharingAuthorized;
    // An old daemon can still be sharing, or a saved grant can be waiting for credentials.
    const active = live || authorized;
    return {
      id: kind,
      active,
      awaitingActivation: running && authorized && !live,
      pending: daemonUnknown || (configured && !sharingAuthorized),
      disabled: savingConfig || settingsLoading,
      onClick: () => onQuickToggleSharing(kind, !active),
    };
  }

  const staleSharingActive = hasStaleActiveSharing(
    running ? daemon : null,
    config,
  );
  const toggleDisabled = isDaemonToggleDisabled(running, daemon, daemonBusy);
  const restartDisabled = isDaemonRestartDisabled(daemon, daemonBusy);

  const liveDaemonFiles = Boolean(running && daemon?.files);
  const filesOn =
    liveDaemonFiles ||
    Boolean(!running && config.clipboard && config.files && sharingAuthorized);

  const privacyWarning = sharingShutdownUnconfirmed
    ? "无法确认旧后台已停止共享，请手动停止后台或排查控制通道。"
    : staleSharingActive
      ? "后台仍在沿用旧共享配置，请重启或停止后台使其生效。"
      : daemonUnknown
        ? "无法查询后台运行状态，当前共享开关状态可能未与后台同步。"
        : null;

  const quickActions = [
    {
      ...sharingToggle("clipboard"),
      label: "剪贴板",
      icon: Clipboard,
    },
    {
      ...sharingToggle("long_text"),
      label: "长文本",
      icon: FileText,
    },
    {
      ...sharingToggle("images"),
      label: "图片同步",
      icon: ImageIcon,
    },
    {
      id: "files",
      label: "文件共享",
      icon: FolderOpen,
      active: filesOn,
      pending:
        Boolean(config.files && !sharingAuthorized) ||
        (liveDaemonFiles && !config.files) ||
        daemonUnknown,
      disabled: false,
      onClick: () => onNavigate("settings"),
    },
    {
      id: "account",
      label: sessionSaved ? "账号证书" : "扫码登录",
      icon: sessionSaved ? ShieldCheck : QrCode,
      active: sessionSaved && deviceReady,
      pending: !sessionSaved,
      disabled: false,
      onClick: () => onNavigate("account"),
    },
    {
      id: "scan",
      label: scanning ? "扫描中" : "发现设备",
      icon: Radar,
      active: scanning,
      pending: false,
      disabled: false,
      spin: scanning,
      onClick: () => {
        onScan();
        onNavigate("devices");
      },
    },
    {
      id: "doctor",
      label: "网络体检",
      icon: Activity,
      active: false,
      pending: false,
      disabled: false,
      onClick: () => onNavigate("doctor"),
    },
    {
      id: "settings",
      label: "更多设置",
      icon: Settings,
      active: false,
      pending: Boolean(daemon?.sharing_pending),
      disabled: false,
      onClick: () => onNavigate("settings"),
    },
  ];

  return (
    <div className="space-y-3.5 pt-0.5">
      {/* Row 1: HyperOS-style Identity Header */}
      <div className="flex items-center justify-between gap-3 px-0.5">
        <button
          type="button"
          onClick={() => onNavigate("account")}
          className="mira-pressable flex min-w-0 cursor-pointer items-center gap-3 rounded-2xl py-0.5 pr-2 text-left"
        >
          <img
            src={miraLogo}
            alt="Mira"
            draggable={false}
            className="h-11 w-11 shrink-0 rounded-full shadow-sm"
          />
          <div className="min-w-0">
            <div className="flex items-center gap-1.5">
              <span className="truncate text-[16px] font-semibold tracking-tight text-[var(--mira-text)]">
                Mira 互联
              </span>
              <span
                className={`h-2 w-2 shrink-0 rounded-full ${
                  daemonUnknown
                    ? "bg-amber-500"
                    : meta.tone === "emerald"
                      ? "bg-emerald-500"
                      : meta.tone === "blue"
                        ? "bg-blue-500"
                        : meta.tone === "amber"
                          ? "bg-amber-500"
                          : "bg-slate-400"
                }`}
              />
            </div>
            <p className="mt-0.5 truncate text-xs text-[var(--mira-text-muted)]">
              {!sessionSaved
                ? "未登录 · 点击扫码授权"
                : daemonUnknown
                  ? "后台状态未知 · 请检查控制通道"
                  : running
                    ? `${meta.label} · ${daemon?.connected_devices ?? 0} 台在线`
                    : "后台未运行 · 点击下方开启"}
            </p>
          </div>
        </button>

        <button
          type="button"
          title="编辑同步与系统设置"
          aria-label="编辑设置"
          onClick={() => onNavigate("settings")}
          className="mira-pressable flex h-9 w-9 shrink-0 cursor-pointer items-center justify-center rounded-full text-[var(--mira-text-secondary)] hover:bg-black/6 hover:text-[var(--mira-text)] dark:hover:bg-white/10"
        >
          <AppIcon icon={SlidersHorizontal} className="h-4 w-4" />
        </button>
      </div>

      {/* Privacy / Daemon-Unknown Warning Banner */}
      {privacyWarning && (
        <div className="flex items-start gap-2 rounded-2xl border border-amber-500/30 bg-amber-500/12 px-3 py-2 text-[11px] leading-snug text-amber-800 dark:text-amber-200">
          <AppIcon icon={AlertTriangle} className="mt-0.5 h-3.5 w-3.5 shrink-0" />
          <span>{privacyWarning}</span>
        </div>
      )}

      {/* Row 2: Pill Control Card (mirrors HyperOS Performance Mode card) */}
      <section className="mira-surface rounded-[22px] p-3.5">
        <div className="mb-3 flex items-center justify-between gap-2 px-0.5">
          <div className="min-w-0">
            <div className="text-[13px] font-semibold text-[var(--mira-text)]">
              跨设备互联模式
            </div>
            <div className="mt-0.5 truncate text-[11px] text-[var(--mira-text-muted)]">
              {daemonUnknown
                ? "当前无法读取后台运行状态"
                : running
                  ? daemon?.configured_name
                    ? `已限定「${daemon.configured_name}」`
                    : "后台保活运行中"
                  : "开启后关窗仍保持后台连接"}
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-1.5">
            {running && (
              <button
                type="button"
                title={
                  daemon?.daemon_exe_found === false
                    ? "未找到 mira 后台程序，无法重启"
                    : "重启后台"
                }
                aria-label="重启后台"
                disabled={restartDisabled}
                onClick={onRestartDaemon}
                className="mira-pressable flex h-7 w-7 cursor-pointer items-center justify-center rounded-full text-[var(--mira-text-muted)] hover:bg-black/6 hover:text-[var(--mira-text)] disabled:cursor-not-allowed disabled:opacity-40 dark:hover:bg-white/10"
              >
                <AppIcon
                  icon={RotateCw}
                  className={`h-3.5 w-3.5 ${daemonBusy === "restart" ? "animate-spin" : ""}`}
                />
              </button>
            )}
            <InkSwitch
              checked={running}
              disabled={toggleDisabled}
              onChange={onToggleDaemon}
              label="开关 Mira 后台服务"
            />
          </div>
        </div>

        <SlidingSegmented
          ariaLabel="互联连接模式"
          value={mode}
          onChange={onSwitchMode}
          options={[
            { value: "auto", label: "自动发现同账号" },
            { value: "named", label: "仅指定设备" },
          ]}
        />
      </section>

      {/* Row 3: Jelly-Pop Connected Device Dock (completely hidden when 0 devices connected) */}
      <div
        className="mira-dock-shell"
        data-open={hasConnectedDevices ? "true" : "false"}
        aria-hidden={!hasConnectedDevices}
      >
        <div className="overflow-hidden">
          {hasConnectedDevices && (
            <section
              className={`${animateDockPop ? "mira-jelly-in " : ""}mira-surface rounded-[22px] px-3.5 py-3`}
            >
              <div className="flex items-center justify-center gap-4">
                {connectedDevices.map((device, idx) => {
                  const key = `${device.name ?? "unnamed"}:${device.device_type}`;
                  const popBubble = animateDockPop || newlyConnectedKeys.has(key);
                  return (
                    <button
                      key={`${key}-${idx}`}
                      type="button"
                      title={`${device.name ?? "未公开名称"}（已连接）`}
                      onClick={() => onNavigate("devices")}
                      style={
                        popBubble ? { animationDelay: `${idx * 55}ms` } : undefined
                      }
                      className={`${popBubble ? "mira-jelly-bubble " : ""}mira-pressable group flex cursor-pointer flex-col items-center gap-1`}
                    >
                      <div className="relative flex h-12 w-12 items-center justify-center rounded-full bg-blue-500/12 ring-2 ring-emerald-500/50 transition-colors dark:bg-blue-500/18">
                        <DeviceBubbleIcon device={device} />
                        <span className="absolute right-0.5 bottom-0.5 h-2.5 w-2.5 rounded-full border-2 border-[var(--mira-surface)] bg-emerald-500" />
                      </div>
                      <span className="w-16 truncate text-center text-[10px] text-[var(--mira-text-secondary)] group-hover:text-[var(--mira-text)]">
                        {device.name ?? "设备"}
                      </span>
                    </button>
                  );
                })}

                <button
                  type="button"
                  title="查看全部在线与局域网设备"
                  onClick={() => onNavigate("devices")}
                  style={
                    animateDockPop
                      ? { animationDelay: `${connectedDevices.length * 55}ms` }
                      : undefined
                  }
                  className={`${animateDockPop ? "mira-jelly-bubble " : ""}mira-pressable group flex cursor-pointer flex-col items-center gap-1`}
                >
                  <div className="flex h-12 w-12 items-center justify-center rounded-full bg-[var(--mira-surface-subtle)] text-[var(--mira-text-secondary)] group-hover:bg-black/6 dark:group-hover:bg-white/10">
                    <AppIcon icon={MoreHorizontal} className="h-5 w-5" />
                  </div>
                  <span className="text-[10px] text-[var(--mira-text-muted)] group-hover:text-[var(--mira-text)]">
                    全部设备
                  </span>
                </button>
              </div>
            </section>
          )}
        </div>
      </div>

      {/* Row 3.5: Subtle Latest Sync Activity Strip (only shown after a sync event) */}
      {running && latestActivity && (() => {
        const info = describeSyncActivity(latestActivity);
        const timeStr = new Intl.DateTimeFormat("zh-CN", {
          hour: "2-digit",
          minute: "2-digit",
        }).format(new Date(latestActivity.unix_secs * 1000));
        const showOpenFolder =
          latestActivity.kind === "file_received" &&
          Boolean(config.files) &&
          Boolean(onOpenFilesFolder);
        return (
          <div className="mira-surface flex items-center justify-between gap-2 rounded-2xl px-3 py-2 text-[11px]">
            <div className="flex min-w-0 items-center gap-2">
              <span
                className={`flex h-6 w-6 shrink-0 items-center justify-center rounded-lg ${
                  info.tone === "error"
                    ? "bg-amber-500/12 text-amber-600 dark:text-amber-400"
                    : "bg-blue-500/10 text-blue-600 dark:text-blue-400"
                }`}
              >
                <AppIcon icon={Sparkles} className="h-3.5 w-3.5" />
              </span>
              <div className="min-w-0">
                <div className="truncate font-medium text-[var(--mira-text)]">
                  {info.title}
                </div>
                {info.detail && (
                  <div className="truncate text-[10px] text-[var(--mira-text-muted)]">
                    {timeStr} · {info.detail}
                  </div>
                )}
              </div>
            </div>
            {showOpenFolder && (
              <button
                type="button"
                onClick={onOpenFilesFolder}
                className="mira-pressable inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-lg border border-[var(--mira-border-strong)] bg-[var(--mira-surface-subtle)] px-2 py-1 text-[10px] font-medium text-[var(--mira-text)] hover:border-blue-500/40"
              >
                <ExternalLink className="h-3 w-3" />
                <span>打开目录</span>
              </button>
            )}
          </div>
        );
      })()}

      {/* Row 4: 4-Column Circular Quick-Action Grid (mirrors HyperOS icon grid) */}
      <div className="grid grid-cols-4 gap-x-2 gap-y-3.5 pt-1">
        {quickActions.map((item) => (
          <button
            key={item.id}
            type="button"
            aria-pressed={"awaitingActivation" in item ? item.active : undefined}
            disabled={item.disabled}
            onClick={item.onClick}
            className="mira-pressable group flex cursor-pointer flex-col items-center gap-1.5 disabled:cursor-not-allowed disabled:opacity-60"
          >
            <div
              className={`relative flex h-13.5 w-13.5 items-center justify-center rounded-full transition-all duration-200 ${
                item.active
                  ? "bg-blue-600 text-white shadow-[0_8px_20px_-8px_rgba(37,99,235,0.75)] dark:bg-blue-500"
                  : "mira-tile text-[var(--mira-text-secondary)] group-hover:text-[var(--mira-text)]"
              }`}
            >
              <AppIcon
                icon={item.icon}
                className={`h-5 w-5 ${item.spin ? "animate-spin" : ""}`}
              />
              {item.pending && !item.active && (
                <span className="absolute top-1 right-1 h-2 w-2 rounded-full bg-amber-500 ring-2 ring-[var(--mira-bg)]" />
              )}
            </div>
            <span className="text-[11px] font-medium text-[var(--mira-text-secondary)] group-hover:text-[var(--mira-text)]">
              {item.label}
              {"awaitingActivation" in item && item.awaitingActivation && (
                <span className="block text-amber-700 dark:text-amber-300">
                  待生效
                </span>
              )}
            </span>
          </button>
        ))}
      </div>
    </div>
  );
}
