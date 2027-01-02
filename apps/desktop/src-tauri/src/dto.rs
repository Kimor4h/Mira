//! Desensitized DTOs crossing the Rust <-> WebView boundary.
use mira::{
    BleScanMode, Device, Report,
    account::cert,
    control::{Config, Phase, Status, SyncActivity, SyncActivityKind},
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize)]
pub struct DeviceDto {
    pub name: Option<String>,
    pub device_type: u8,
}

impl From<Device> for DeviceDto {
    fn from(device: Device) -> Self {
        Self {
            name: device.name,
            device_type: device.device_type,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncActivityDto {
    pub seq: u64,
    pub kind: SyncActivityKind,
    pub bytes: Option<usize>,
    pub unix_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncActivityEventDto {
    pub pid: Option<u32>,
    #[serde(flatten)]
    pub activity: SyncActivityDto,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrayFeedbackDto {
    pub tone: &'static str,
    pub title: String,
    pub detail: String,
    pub exit_shutdown_unconfirmed: bool,
    pub exit_failure_id: Option<u64>,
    pub sharing_shutdown_unconfirmed: bool,
}

impl From<SyncActivity> for SyncActivityDto {
    fn from(activity: SyncActivity) -> Self {
        Self {
            seq: activity.seq,
            kind: activity.kind,
            bytes: activity.bytes,
            unix_secs: activity.unix_secs,
            direction: activity.direction,
            stage: activity.stage,
            reason: activity.reason,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DaemonSnapshot {
    pub exit_failure_id: Option<u64>,
    pub pid: Option<u32>,
    pub state: Phase,
    pub connected_devices: usize,
    pub devices: Vec<DeviceDto>,
    pub sharing_pending: bool,
    pub clipboard: bool,
    pub long_text: bool,
    pub images: bool,
    pub files: bool,
    pub daemon_exe_found: bool,
    pub activities: Vec<SyncActivityDto>,
}

impl DaemonSnapshot {
    pub fn from_parts(
        status: Status,
        daemon_exe_found: bool,
        exit_failure_id: Option<u64>,
    ) -> Self {
        Self {
            exit_failure_id,
            pid: status.pid,
            state: status.state,
            connected_devices: status.connected_devices,
            devices: status.devices.into_iter().map(DeviceDto::from).collect(),
            sharing_pending: status.sharing_pending,
            clipboard: status.clipboard,
            long_text: status.long_text,
            images: status.images,
            files: status.files,
            daemon_exe_found,
            activities: status
                .activities
                .into_iter()
                .map(SyncActivityDto::from)
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DiscoveryReportDto {
    pub devices: Vec<DeviceDto>,
    pub interfaces: usize,
    pub local: usize,
    pub unresolved: usize,
    pub mdns_ipv4: usize,
    pub mdns_ipv6: usize,
    pub mdns_error: bool,
    pub ble_available: bool,
    pub ble_extended: Option<bool>,
    pub ble_scan_mode: Option<BleScanMode>,
    pub ble_observed: usize,
    pub ble_endpoints: usize,
    pub invalid: usize,
    pub missing_endpoint: usize,
    pub hint: String,
}

impl From<Report> for DiscoveryReportDto {
    fn from(report: Report) -> Self {
        let hint = report.hint().to_owned();
        Self {
            devices: report.devices.into_iter().map(DeviceDto::from).collect(),
            interfaces: report.interfaces,
            local: report.local,
            unresolved: report.unresolved,
            mdns_ipv4: report.mdns_ipv4,
            mdns_ipv6: report.mdns_ipv6,
            mdns_error: report.mdns_error,
            ble_available: report.ble_available,
            ble_extended: report.ble_extended,
            ble_scan_mode: report.ble_scan_mode,
            ble_observed: report.ble_observed,
            ble_endpoints: report.ble_endpoints,
            invalid: report.invalid,
            missing_endpoint: report.missing_endpoint,
            hint,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct AccountOverviewDto {
    pub session_saved: bool,
    pub account_checked: bool,
    pub device_ready: bool,
    pub enrolled_now: bool,
    pub valid_until_unix: Option<u64>,
}

impl From<cert::Status> for AccountOverviewDto {
    fn from(status: cert::Status) -> Self {
        Self {
            session_saved: status.session_saved,
            account_checked: status.account_checked,
            device_ready: status.device_ready,
            enrolled_now: status.enrolled_now,
            valid_until_unix: status.valid_until_unix,
        }
    }
}

/// Pure boolean QR matrix so raw login URLs never enter WebView JS memory.
#[derive(Debug, Clone, Serialize)]
pub struct QrMatrixDto {
    pub width: usize,
    pub modules: Vec<u8>,
    pub expires_in_secs: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum LoginProgressEvent {
    Requesting,
    QrReady {
        qr: QrMatrixDto,
    },
    Enrolling,
    StartingDaemon,
    Completed {
        daemon_started: bool,
        warning: Option<String>,
    },
    Cancelled,
    Failed {
        message: String,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct LoginProgressPayload {
    pub attempt_id: u64,
    #[serde(flatten)]
    pub event: LoginProgressEvent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DaemonRuntimeState {
    Stopped,
    Running,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveMode {
    SaveOnly,
    ShrinkConsent,
    ExplicitConsent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigDto {
    pub idle_timeout: u64,
    pub clipboard: bool,
    pub long_text: bool,
    pub images: bool,
    pub files: Option<String>,
}

impl From<&Config> for ConfigDto {
    fn from(config: &Config) -> Self {
        Self {
            idle_timeout: config.idle_timeout,
            clipboard: config.clipboard,
            long_text: config.long_text,
            images: config.images,
            files: config
                .files
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
        }
    }
}

impl ConfigDto {
    pub fn into_config(self) -> Config {
        // Preserve filesystem paths verbatim (e.g. trailing spaces on Linux).
        // Only treat an empty string as "unset".
        let files = self
            .files
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        Config {
            name: None,
            idle_timeout: self.idle_timeout,
            clipboard: self.clipboard,
            long_text: self.long_text,
            images: self.images,
            files,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PreferenceUpdateDto {
    pub enabled: bool,
    pub version: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SettingsSnapshotDto {
    pub preferences_version: u64,
    pub autostart_version: u64,
    pub legacy_migration_pending: bool,
    pub config: ConfigDto,
    pub config_revision: String,
    pub config_path: String,
    pub sharing_authorized: bool,
    pub autostart_enabled: bool,
    pub autostart_supported: bool,
    pub daemon_running: bool,
    pub daemon_state: DaemonRuntimeState,
    pub minimize_to_tray: bool,
    pub notifications_enabled: bool,
    pub tray_available: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveConfigInput {
    pub config: ConfigDto,
    pub expected_revision: String,
    #[serde(default = "default_save_mode")]
    pub mode: SaveMode,
    #[serde(default)]
    pub restart_daemon: bool,
    #[serde(default)]
    pub revoke_sharing: bool,
}

fn default_save_mode() -> SaveMode {
    SaveMode::SaveOnly
}

#[derive(Debug, Clone, Serialize)]
pub struct SaveConfigResultDto {
    pub settings: SettingsSnapshotDto,
    pub daemon_restarted: bool,
    pub sharing_shutdown_unconfirmed: bool,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DoctorCheckItem {
    pub id: &'static str,
    pub title: &'static str,
    pub status: &'static str,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReportDto {
    pub discovery: DiscoveryReportDto,
    pub checks: Vec<DoctorCheckItem>,
}
