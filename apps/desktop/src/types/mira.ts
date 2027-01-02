export type NavTab = "home" | "devices" | "account" | "settings" | "doctor";

export type ThemeMode = "system" | "light" | "dark";

export type DaemonPhase =
  | "starting"
  | "waiting_credentials"
  | "searching"
  | "connecting"
  | "connected"
  | "retry"
  | "stopping"
  | "stopped";

export interface DeviceDto {
  name: string | null;
  device_type: number;
}

export type SyncActivityKind =
  | "text_sent"
  | "text_received"
  | "image_sent"
  | "image_received"
  | "file_sent"
  | "file_received"
  | "inbox_full"
  | "unsupported"
  | "failed";

export interface SyncActivityDto {
  seq: number;
  kind: SyncActivityKind;
  bytes: number | null;
  unix_secs: number;
  direction?: string;
  stage?: string;
  reason?: string;
}

export interface SyncActivityEventDto extends SyncActivityDto {
  pid?: number | null;
}

export interface TrayFeedbackDto {
  tone: "success" | "error" | "info";
  title: string;
  detail: string;
  exit_shutdown_unconfirmed?: boolean;
  exit_failure_id?: number | null;
  sharing_shutdown_unconfirmed: boolean;
}

export interface DaemonSnapshot {
  exit_failure_id?: number | null;
  pid: number | null;
  state: DaemonPhase;
  connected_devices: number;
  devices: DeviceDto[];
  sharing_pending: boolean;
  clipboard: boolean;
  long_text: boolean;
  images: boolean;
  files: boolean;
  daemon_exe_found: boolean;
  activities?: SyncActivityDto[];
}

export interface DiscoveryReportDto {
  devices: DeviceDto[];
  interfaces: number;
  local: number;
  unresolved: number;
  mdns_ipv4: number;
  mdns_ipv6: number;
  mdns_error?: boolean;
  ble_available?: boolean;
  ble_extended?: boolean | null;
  ble_scan_mode?: "extended" | "legacy" | null;
  ble_observed?: number;
  ble_endpoints?: number;
  invalid: number;
  missing_endpoint: number;
  hint: string;
}

export interface AccountOverviewDto {
  session_saved: boolean;
  account_checked: boolean;
  device_ready: boolean;
  enrolled_now: boolean;
  valid_until_unix: number | null;
}

export interface QrMatrixDto {
  width: number;
  modules: number[];
  expires_in_secs: number;
}

export type LoginProgressEvent =
  | { attempt_id: number; stage: "requesting" }
  | { attempt_id: number; stage: "qr_ready"; qr: QrMatrixDto }
  | { attempt_id: number; stage: "enrolling" }
  | { attempt_id: number; stage: "starting_daemon" }
  | {
      attempt_id: number;
      stage: "completed";
      daemon_started: boolean;
      warning: string | null;
    }
  | { attempt_id: number; stage: "cancelled" }
  | { attempt_id: number; stage: "failed"; message: string };

export interface CommandError {
  code: string;
  message: string;
}

export type DaemonRuntimeState = "stopped" | "running" | "unknown";

export type SaveMode = "save_only" | "shrink_consent" | "explicit_consent";

export interface ConfigDto {
  idle_timeout: number;
  clipboard: boolean;
  long_text: boolean;
  images: boolean;
  files: string | null;
}

export interface PreferenceUpdateDto {
  enabled: boolean;
  version: number;
}

export interface SettingsSnapshotDto {
  preferences_version: number;
  autostart_version: number;
  legacy_migration_pending: boolean;
  config: ConfigDto;
  config_revision: string;
  config_path: string;
  sharing_authorized: boolean;
  autostart_enabled: boolean;
  autostart_supported: boolean;
  daemon_running: boolean;
  daemon_state: DaemonRuntimeState;
  minimize_to_tray: boolean;
  notifications_enabled?: boolean;
  tray_available: boolean;
}

export interface SaveConfigInput {
  config: ConfigDto;
  expected_revision: string;
  mode: SaveMode;
  restart_daemon: boolean;
  revoke_sharing?: boolean;
}

export interface SaveConfigResultDto {
  settings: SettingsSnapshotDto;
  daemon_restarted: boolean;
  sharing_shutdown_unconfirmed: boolean;
  warning: string | null;
}

export interface DoctorCheckItem {
  id: string;
  title: string;
  status: "ok" | "warn" | "error";
  summary: string;
}

export interface DoctorReportDto {
  discovery: DiscoveryReportDto;
  checks: DoctorCheckItem[];
}

export function sameSharingScope(a: ConfigDto, b: ConfigDto): boolean {
  // Preserve exact filesystem path characters (e.g. trailing spaces on Linux).
  const normPath = (value: string | null) =>
    value && value.length > 0 ? value : null;
  return (
    a.clipboard === b.clipboard &&
    a.long_text === b.long_text &&
    a.images === b.images &&
    normPath(a.files) === normPath(b.files)
  );
}

export function phaseMeta(phase: DaemonPhase): {
  label: string;
  tone: "emerald" | "blue" | "amber" | "slate";
  pulse: boolean;
} {
  switch (phase) {
    case "connected":
      return { label: "已连接", tone: "emerald", pulse: true };
    case "searching":
      return { label: "正在搜索设备", tone: "blue", pulse: true };
    case "connecting":
      return { label: "正在认证设备", tone: "blue", pulse: true };
    case "starting":
      return { label: "正在启动", tone: "blue", pulse: true };
    case "waiting_credentials":
      return { label: "等待凭据就绪", tone: "amber", pulse: true };
    case "retry":
      return { label: "等待重试", tone: "amber", pulse: false };
    case "stopping":
      return { label: "正在停止", tone: "slate", pulse: false };
    case "stopped":
      return { label: "未运行", tone: "slate", pulse: false };
  }
}

export function deviceKindLabel(deviceType: number): string {
  if (deviceType === 1) return "小米手机";
  if (deviceType === 2) return "小米平板";
  if (deviceType === 14) return "笔记本";
  return `互联设备 · 类型 ${deviceType}`;
}

export function formatUnixTimestamp(unixSecs: number | null): string {
  if (!unixSecs) return "暂无";
  return new Intl.DateTimeFormat("zh-CN", {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
  }).format(new Date(unixSecs * 1000));
}

export function formatBytesLabel(bytes: number | null): string | null {
  if (bytes === null || !Number.isFinite(bytes)) return null;
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${bytes} B`;
}

export function describeSyncActivity(activity: SyncActivityDto): {
  title: string;
  detail?: string;
  tone: "success" | "info" | "error";
  notifyInApp: boolean;
} {
  const size = formatBytesLabel(activity.bytes);
  switch (activity.kind) {
    case "text_received":
      return {
        title: "已收到剪贴板文本",
        detail: size ? `跨设备文本已写入剪贴板（${size}）` : "跨设备文本已写入剪贴板",
        tone: "success",
        notifyInApp: true,
      };
    case "text_sent":
      return {
        title: "已发送剪贴板文本",
        detail: size ? `已同步至已连接设备（${size}）` : "已同步至已连接设备",
        tone: "info",
        notifyInApp: false,
      };
    case "image_received":
      return {
        title: "已收到剪贴板图片",
        detail: size ? `PNG 图片已写入剪贴板（${size}）` : "PNG 图片已写入剪贴板",
        tone: "success",
        notifyInApp: true,
      };
    case "image_sent":
      return {
        title: "已发送剪贴板图片",
        detail: size ? `PNG 图片已同步（${size}）` : "PNG 图片已同步",
        tone: "info",
        notifyInApp: false,
      };
    case "file_received":
      return {
        title: "已收到共享文件",
        detail: size ? `已保存至共享目录（${size}）` : "已保存至共享目录",
        tone: "success",
        notifyInApp: true,
      };
    case "file_sent":
      return {
        title: "已发送共享文件",
        detail: size ? `文件已发送至设备（${size}）` : "文件已发送至设备",
        tone: "info",
        notifyInApp: false,
      };
    case "inbox_full":
      return {
        title: "文件接收目录已满",
        detail: "共享目录已有 32 个 Mira 子目录，请清理后继续接收。",
        tone: "error",
        notifyInApp: true,
      };
    case "unsupported":
      return {
        title: "部分剪贴板内容未同步",
        detail: "内容超出当前已开启范围或格式暂不支持。",
        tone: "info",
        notifyInApp: false,
      };
    case "failed":
      return {
        title: "剪贴板同步未完成",
        detail: "本次跨设备传输失败，请检查设备连接状态。",
        tone: "error",
        notifyInApp: true,
      };
  }
}
