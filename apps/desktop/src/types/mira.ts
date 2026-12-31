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

export interface DaemonSnapshot {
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
  configured_name: string | null;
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
  name: string | null;
  idle_timeout: number;
  clipboard: boolean;
  long_text: boolean;
  images: boolean;
  files: string | null;
}

export interface SettingsSnapshotDto {
  config: ConfigDto;
  config_revision: string;
  config_path: string;
  sharing_authorized: boolean;
  autostart_enabled: boolean;
  autostart_supported: boolean;
  daemon_running: boolean;
  daemon_state: DaemonRuntimeState;
  minimize_to_tray: boolean;
  tray_available: boolean;
}

export interface SaveConfigInput {
  config: ConfigDto;
  expected_revision: string;
  mode: SaveMode;
  restart_daemon: boolean;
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
  const normName = (value: string | null) => {
    const trimmed = value?.trim() ?? "";
    return trimmed.length > 0 ? trimmed : null;
  };
  // Preserve exact filesystem path characters (e.g. trailing spaces on Linux).
  const normPath = (value: string | null) =>
    value && value.length > 0 ? value : null;
  return (
    normName(a.name) === normName(b.name) &&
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
