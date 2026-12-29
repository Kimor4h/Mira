//! LAN mDNS device discovery commands.
use crate::{
    dto::DiscoveryReportDto,
    error::{CommandError, CommandResult},
};
use std::time::Duration;

#[tauri::command]
pub async fn discover_devices(timeout_secs: Option<u64>) -> CommandResult<DiscoveryReportDto> {
    let clamped = timeout_secs.unwrap_or(5).clamp(1, 30);
    tauri::async_runtime::spawn_blocking(move || {
        let report = mira::discover(Duration::from_secs(clamped)).map_err(CommandError::from)?;
        Ok(DiscoveryReportDto::from(report))
    })
    .await
    .map_err(|_| CommandError::new("internal", "设备扫描任务中断"))?
}
