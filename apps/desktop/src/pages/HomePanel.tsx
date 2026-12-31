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
  isDaemonLaunchDisabled,
  isSharingActive,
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
  accountLoading: boolean;
  staleSharingActive: boolean;
  awaitingConfigStatus: boolean;
  invalidTarget: boolean;
  deviceReady: boolean;
  config: ConfigDto;
  settingsLoading?: boolean;
  sharingAuthorized: boolean;
  sharingShutdownUnconfirmed: boolean;
  savingConfig: boolean;
  scanning: boolean;
  animateDockPop: boolean;
  newlyConnectedKeys: ReadonlySet<string>;
  onStartDaemon: () => void;
  onStopDaemon: () => void;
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
  accountLoading,
  staleSharingActive,
  awaitingConfigStatus,
  invalidTarget,
  deviceReady,
  config,
  settingsLoading = false,
  sharingAuthorized,
  sharingShutdownUnconfirmed,
  savingConfig,
  scanning,
  animateDockPop,
  newlyConnectedKeys,
  onStartDaemon,
  onStopDaemon,
  onRestartDaemon,
  onSwitchMode,
  onQuickToggleSharing,
  latestActivity = null,
  onOpenFilesFolder,
  onScan,
  onNavigate,
}: HomePanelProps) {
  const running = Boolean(daemon?.pid) && !daemonUnknown;
  const missingExe = !daemonUnknown && !running && daemon?.daemon_exe_found === false;
  const meta = phaseMeta(daemon?.state ?? "stopped");
  const mode: "auto" | "named" = config.name !== null ? "named" : "auto";

  // Show only actually connected devices (up to 3 bubbles); hide the whole dock when empty.
  const connectedDevices = running ? (daemon?.devices ?? []).slice(0, 3) : [];
  const hasConnectedDevices = connectedDevices.length > 0;

  function sharingState(kind: SharingToggle | "files") {
    const live = Boolean(daemon?.pid && daemon[kind]);
    const configured = config.clipboard && Boolean(config[kind]);
    const authorized = configured && sharingAuthorized;
    // An old daemon can still be sharing, or a saved grant can be waiting for credentials.
    const active = isSharingActive(kind, daemon, config, sharingAuthorized);
    const awaitingActivation = running && authorized && !live;
    const staleFiles = staleSharingActive && kind === "files" && live && !config.files;
    const pending = daemonUnknown || (configured && !sharingAuthorized) || staleFiles;
    let status = active ? "已开启" : "已关闭";
    if (daemonUnknown) status = "状态未知";
    else if (staleFiles) status = "旧共享仍在运行";
    else if (awaitingActivation || (awaitingConfigStatus && live && !configured)) status = "待生效";
    else if (pending) status = "待授权";
    return {
      id: kind,
      active,
      live,
      awaitingActivation,
      pending,
      status,
      disabled: kind !== "files" && (
        savingConfig || settingsLoading || (!active && (daemonUnknown || accountLoading || invalidTarget))
      ),
    };
  }

  const hasPrivacyRisk = sharingShutdownUnconfirmed || staleSharingActive;
  const privacyWarning = sharingShutdownUnconfirmed
    ? "无法确认旧后台已停止共享，请手动停止后台或排查控制通道。"
    : staleSharingActive
      ? "后台仍在沿用旧共享配置，请重启或停止后台使其生效。"
      : daemonUnknown
        ? "无法查询后台运行状态，当前共享开关状态可能未与后台同步。"
        : null;

  // Reserve space for the emergency action when both optional rows are visible.
  const compact = Boolean(privacyWarning && hasConnectedDevices && latestActivity);
  const roomy = !privacyWarning && !latestActivity;
  const spacing = compact ? "space-y-1.5" : roomy ? "space-y-4 pt-2" : "space-y-2.5";
  const bubbleSize = compact ? "h-10 w-10" : "h-12 w-12";
  const toolSize = roomy ? "h-13.5 w-13.5" : "h-11 w-11";
  const clipboard = sharingState("clipboard");
  const extensions = [
    { ...sharingState("long_text"), label: "长文本", icon: FileText },
    { ...sharingState("images"), label: "图片同步", icon: ImageIcon },
    { ...sharingState("files"), label: "文件共享", icon: FolderOpen },
  ];

  function connectionSummary(header: boolean) {
    if (accountLoading) return "正在读取账号状态…";
    if (missingExe) return "未找到 mira 后台程序，无法自动连接";
    if (!sessionSaved) return header ? "未登录 · 点击扫码授权" : "登录后启动 Mira 自动连接设备";
    if (daemonUnknown) return header ? "连接状态未知 · 请检查控制通道" : "当前无法读取后台运行状态";
    if (!daemon) return "正在检查连接状态…";
    if (!running) return header ? "连接已暂停 · 点击下方立即连接" : "互联服务未运行，可手动重新连接";
    if (header) return `${meta.label} · ${daemon.connected_devices ?? 0} 台在线`;
    return daemon.configured_name
      ? `目标设备「${daemon.configured_name}」· 自动保活中`
      : "启动即自动连接 · 关窗保持在线";
  }

  function clipboardSummary() {
    if (sharingShutdownUnconfirmed) return "旧后台停止共享尚未确认";
    if (staleSharingActive) {
      if (daemonUnknown) return "旧共享状态未知 · 请重试停止";
      return daemon?.files && !config.files ? "文件共享 · 旧共享仍在运行" : "后台仍在使用旧共享配置";
    }
    if (daemonUnknown) return "同步状态未知 · 请检查控制通道";
    if (awaitingConfigStatus) return "正在核验同步状态…";
    if (accountLoading || settingsLoading) return "正在读取同步状态…";
    if (clipboard.live && !sessionSaved) return "未登录 · 后台仍在同步剪贴板";
    if (!sessionSaved) return "登录后可独立开启剪贴板同步";
    if (clipboard.awaitingActivation) {
      return extensions.some((item) => item.awaitingActivation)
        ? "已开启 · 剪贴板和扩展项待生效"
        : "已开启 · 等待后台生效";
    }
    if (extensions.some((item) => item.pending)) return "扩展项待授权 · 请按需开启";
    if (extensions.some((item) => item.awaitingActivation)) return "已开启 · 部分扩展项待生效";
    if (clipboard.pending && !clipboard.live) return "待授权 · 点击开关启用同步";
    if (!clipboard.active) return running ? "已关闭 · 仅保持设备互联" : "已关闭";
    if (!running) return "已开启 · 连接后生效";
    const formats = ["短文本"];
    if (daemon?.long_text) formats.push("长文本");
    if (daemon?.images) formats.push("图片");
    if (daemon?.files) formats.push("文件");
    if (formats.length === 1) return "已开启 · 短文本双向同步";
    return `已开启 · ${formats.join(" / ")}`;
  }

  const quickActions = [
    {
      id: "account",
      label: accountLoading ? "账号读取中" : sessionSaved ? "账号证书" : "扫码登录",
      icon: sessionSaved ? ShieldCheck : QrCode,
      active: sessionSaved && deviceReady,
      pending: !accountLoading && !sessionSaved,
      onClick: () => onNavigate("account"),
    },
    {
      id: "scan",
      label: scanning ? "扫描中" : "发现设备",
      icon: Radar,
      active: scanning,
      pending: false,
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
      onClick: () => onNavigate("doctor"),
    },
    {
      id: "settings",
      label: "更多设置",
      icon: Settings,
      active: false,
      pending: Boolean(daemon?.sharing_pending),
      onClick: () => onNavigate("settings"),
    },
  ];

  return (
    <div className={spacing}>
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
              {connectionSummary(true)}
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
        <div role="alert" className="flex items-center gap-2 rounded-2xl border border-amber-500/30 bg-amber-500/12 px-3 py-1.5 text-[11px] leading-snug text-amber-800 dark:text-amber-200">
          <AppIcon icon={AlertTriangle} className="h-3.5 w-3.5 shrink-0" />
          <span>{privacyWarning}</span>
          {hasPrivacyRisk && (
            <button
              type="button"
              disabled={daemonBusy !== null}
              onClick={onStopDaemon}
              className="mira-pressable shrink-0 cursor-pointer rounded-full bg-amber-800 px-2.5 py-1.5 font-medium text-white disabled:opacity-50 dark:bg-amber-200 dark:text-amber-950"
            >
              {daemonUnknown ? "重试停止后台" : "停止后台"}
            </button>
          )}
        </div>
      )}

      {/* Row 2: Pill Control Card (mirrors HyperOS Performance Mode card) */}
      <section className={`mira-surface rounded-[22px] px-3.5 ${compact ? "py-2" : "py-3.5"}`}>
        <div className="mb-2.5 flex items-center justify-between gap-2 px-0.5">
          <div className="min-w-0">
            <div className="text-[13px] font-semibold text-[var(--mira-text)]">
              跨设备互联
            </div>
            <div className="mt-0.5 truncate text-[11px] text-[var(--mira-text-muted)]">
              {connectionSummary(false)}
            </div>
          </div>

          {accountLoading ? null : !sessionSaved ? (
            <button
              type="button"
              onClick={() => onNavigate("account")}
              className="mira-pressable shrink-0 cursor-pointer rounded-full bg-blue-500/10 px-3 py-2 text-xs font-medium text-blue-600 dark:text-blue-300"
            >
              去登录
            </button>
          ) : running ? (
            <button
              type="button"
              title={daemon?.daemon_exe_found === false ? "未找到 mira 后台程序" : "重新连接"}
              aria-label="重新连接"
              disabled={savingConfig || isDaemonLaunchDisabled(daemon, daemonBusy)}
              onClick={onRestartDaemon}
              className="mira-pressable flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center rounded-full bg-blue-500/10 text-blue-600 hover:bg-blue-500/20 disabled:cursor-not-allowed disabled:opacity-40 dark:text-blue-300"
            >
              <AppIcon
                icon={RotateCw}
                className={`h-4 w-4 ${daemonBusy === "restart" ? "animate-spin" : ""}`}
              />
            </button>
          ) : daemon && !daemonUnknown && (
            <button
              type="button"
              title={daemon?.daemon_exe_found === false ? "未找到 mira 后台程序" : undefined}
              disabled={savingConfig || isDaemonLaunchDisabled(daemon, daemonBusy)}
              onClick={onStartDaemon}
              className="mira-pressable shrink-0 cursor-pointer rounded-full bg-blue-600 px-3 py-2 text-xs font-medium text-white disabled:cursor-not-allowed disabled:opacity-40 dark:bg-blue-500"
            >
              立即连接
            </button>
          )}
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
        className="mira-dock-shell data-[open=false]:mb-0!"
        data-open={hasConnectedDevices ? "true" : "false"}
        aria-hidden={!hasConnectedDevices}
      >
        <div className="overflow-hidden">
          {hasConnectedDevices && (
            <section
              className={`${animateDockPop ? "mira-jelly-in " : ""}mira-surface rounded-[22px] px-3.5 ${compact ? "py-1.5" : "py-2"}`}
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
                      <div className={`relative flex ${bubbleSize} items-center justify-center rounded-full bg-blue-500/12 ring-2 ring-emerald-500/50 transition-colors dark:bg-blue-500/18`}>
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
                  <div className={`flex ${bubbleSize} items-center justify-center rounded-full bg-[var(--mira-surface-subtle)] text-[var(--mira-text-secondary)] group-hover:bg-black/6 dark:group-hover:bg-white/10`}>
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
          <div className="mira-surface flex items-center justify-between gap-2 rounded-2xl px-3 py-1.5 text-[11px]">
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

      <section className="mira-surface rounded-[22px] p-3.5" aria-labelledby="clipboard-title">
        <div className="flex items-center gap-2.5">
          <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-blue-500/10 text-blue-600 dark:text-blue-400">
            <AppIcon icon={Clipboard} className="h-5 w-5" />
          </span>
          <div className="min-w-0 flex-1">
            <h2 id="clipboard-title" className="text-[13px] font-semibold">
              剪贴板内容同步
            </h2>
            <p id="clipboard-summary" className="mt-0.5 truncate text-[11px] text-[var(--mira-text-muted)]" aria-live="polite">
              {clipboardSummary()}
            </p>
          </div>
          <InkSwitch
            checked={clipboard.active}
            disabled={clipboard.disabled}
            onChange={(checked) => onQuickToggleSharing("clipboard", checked)}
            label="开关剪贴板内容同步"
            describedBy="clipboard-summary"
          />
        </div>
        <div className="mt-2.5 grid grid-cols-3 gap-1.5">
          {extensions.map((item) => (
            <button
              key={item.id}
              type="button"
              aria-pressed={item.id === "files" ? undefined : item.active}
              aria-description={item.status}
              title={`${item.label} · ${item.status}`}
              disabled={item.disabled}
              onClick={() => {
                if (item.id === "files") onNavigate("settings");
                else onQuickToggleSharing(item.id, !item.active);
              }}
              className={`mira-pressable flex h-8 cursor-pointer items-center justify-center gap-1 rounded-full text-[11px] font-medium transition-colors disabled:cursor-not-allowed disabled:opacity-60 ${
                item.active
                  ? "bg-blue-600 text-white dark:bg-blue-500"
                  : "bg-[var(--mira-surface-subtle)] text-[var(--mira-text-secondary)] hover:bg-blue-500/10"
              }`}
            >
              <AppIcon icon={item.icon} className="h-3.5 w-3.5" />
              {item.label}
              {(item.pending || item.awaitingActivation) && (
                <span aria-hidden="true" className="h-1.5 w-1.5 rounded-full bg-amber-400" />
              )}
            </button>
          ))}
        </div>
      </section>

      <div className="grid grid-cols-4 gap-x-2">
        {quickActions.map((item) => (
          <button
            key={item.id}
            type="button"
            onClick={item.onClick}
            className="mira-pressable group flex cursor-pointer flex-col items-center gap-1.5"
          >
            <div
              className={`relative flex ${toolSize} items-center justify-center rounded-full transition-all duration-200 ${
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
            </span>
          </button>
        ))}
      </div>
    </div>
  );
}
