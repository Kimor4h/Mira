import { Radar, Wifi } from "lucide-react";
import { OdometerNumber } from "@/components/motion/OdometerNumber";
import { Button } from "@/components/ui/Button";
import { Card, CardHeader } from "@/components/ui/Card";
import { DeviceCard } from "@/components/ui/DeviceCard";
import { EmptyState } from "@/components/ui/EmptyState";
import { AppIcon } from "@/components/ui/Icon";
import { StatusBadge } from "@/components/ui/StatusBadge";
import type { DaemonSnapshot, DiscoveryReportDto } from "@/types/mira";

interface DevicesPageProps {
  daemon: DaemonSnapshot | null;
  daemonUnknown?: boolean;
  discovery: DiscoveryReportDto | null;
  scanning: boolean;
  discoveryError: string | null;
  lastScannedAt: Date | null;
  onScan: () => void;
  onSelectTargetDevice: (name: string) => void;
}

export function DevicesPage({
  daemon,
  daemonUnknown = false,
  discovery,
  scanning,
  discoveryError,
  lastScannedAt,
  onScan,
  onSelectTargetDevice,
}: DevicesPageProps) {
  const running = Boolean(daemon?.pid) && !daemonUnknown;
  const connectedDevices = running ? (daemon?.devices ?? []) : [];

  return (
    <div className="space-y-2.5">
      <Card>
        <div className="mb-2.5 flex items-center justify-between gap-2">
          <div className="flex items-center gap-1.5">
            <h2 className="text-[13px] font-semibold text-[var(--mira-text)]">
              已连接设备
            </h2>
            <span className="inline-flex items-center rounded-full bg-blue-500/10 px-2 py-0.5 text-[11px] font-semibold text-blue-600 dark:text-blue-300">
              {daemonUnknown ? (
                "未知"
              ) : (
                <OdometerNumber value={running ? (daemon?.connected_devices ?? 0) : 0} />
              )}
            </span>
          </div>
          <span className="text-[11px] text-[var(--mira-text-muted)]">
            双向证书认证
          </span>
        </div>

        {connectedDevices.length > 0 ? (
          <div className="space-y-1.5">
            {connectedDevices.map((device, idx) => (
              <DeviceCard
                key={`${device.name ?? "unnamed"}-${device.device_type}-${idx}`}
                device={device}
                badge={<StatusBadge label="在线" tone="emerald" />}
              />
            ))}
          </div>
        ) : (
          <EmptyState
            icon={<AppIcon icon={Wifi} className="h-4 w-4" />}
            title={
              daemonUnknown
                ? "后台状态未知"
                : running
                  ? "等待设备上线"
                  : "连接已暂停"
            }
            description={
              daemonUnknown
                ? "当前无法连接本地控制通道，暂时无法确认已连接设备。"
                : running
                  ? "唤醒同局域网小米手机或平板后将自动认证连接。"
                  : "已登录时启动 Mira 桌面程序会自动连接。从托盘恢复窗口会保留当前状态，可在首页点「立即连接」。"
            }
          />
        )}
      </Card>

      <Card>
        <CardHeader
          title="局域网发现"
          subtitle={
            lastScannedAt
              ? `上次扫描 ${lastScannedAt.toLocaleTimeString("zh-CN")}`
              : "按需监听 5 秒 mDNS 广播"
          }
          action={
            <Button
              variant="secondary"
              size="sm"
              icon={
                <AppIcon
                  icon={Radar}
                  className={`h-3.5 w-3.5 ${scanning ? "animate-spin" : ""}`}
                />
              }
              onClick={onScan}
              disabled={scanning}
            >
              {scanning ? "扫描中" : "扫描"}
            </Button>
          }
        />

        {discoveryError && (
          <div className="mb-2 rounded-xl border border-rose-500/25 bg-rose-500/10 px-3 py-2 text-[11px] text-rose-700 dark:text-rose-300">
            {discoveryError}
          </div>
        )}

        {scanning ? (
          <div className="mira-surface-subtle flex items-center gap-3 rounded-xl px-3.5 py-3">
            <div className="relative flex h-9 w-9 shrink-0 items-center justify-center">
              <span className="mira-radar-ring absolute inset-0 rounded-full border border-blue-500/45" />
              <span className="mira-radar-ring-delayed absolute inset-0 rounded-full border border-blue-500/35" />
              <AppIcon
                icon={Radar}
                className="relative h-4 w-4 animate-spin text-blue-600 dark:text-blue-400"
              />
            </div>
            <div>
              <p className="text-xs font-medium text-[var(--mira-text)]">
                正在监听局域网设备广播...
              </p>
              <p className="mt-0.5 text-[11px] text-[var(--mira-text-muted)]">
                约 5 秒完成，建议保持手机亮屏
              </p>
            </div>
          </div>
        ) : discovery ? (
          discovery.devices.length > 0 ? (
            <div className="space-y-1.5">
              {discovery.devices.map((device, idx) => (
                <DeviceCard
                  key={`disc-${device.name ?? "unnamed"}-${device.device_type}-${idx}`}
                  device={device}
                  badge={<StatusBadge label="已发现" tone="blue" />}
                  action={
                    device.name ? (
                      <Button
                        variant="ghost"
                        size="sm"
                        onClick={() => onSelectTargetDevice(device.name!)}
                      >
                        设为指定
                      </Button>
                    ) : undefined
                  }
                />
              ))}
            </div>
          ) : (
            <EmptyState
              icon={<AppIcon icon={Radar} className="h-4 w-4" />}
              title="未发现局域网设备"
              description={
                discovery.hint || "请唤醒手机屏幕，确认处于同一局域网。"
              }
            />
          )
        ) : (
          <EmptyState
            icon={<AppIcon icon={Radar} className="h-4 w-4" />}
            title="按需扫描局域网设备"
            description="点击右上角「扫描」排查可见设备，不占常驻电量。"
          />
        )}
      </Card>
    </div>
  );
}
