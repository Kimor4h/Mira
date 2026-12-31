import {
  Activity,
  AlertTriangle,
  CheckCircle2,
  Radar,
  XCircle,
} from "lucide-react";
import { OdometerNumber } from "@/components/motion/OdometerNumber";
import { Button } from "@/components/ui/Button";
import { Card, CardHeader } from "@/components/ui/Card";
import { EmptyState } from "@/components/ui/EmptyState";
import { StatusBadge } from "@/components/ui/StatusBadge";
import type { DoctorReportDto } from "@/types/mira";

interface DoctorPageProps {
  report: DoctorReportDto | null;
  running: boolean;
  error: string | null;
  lastRunAt: Date | null;
  onRun: () => void;
}

export function DoctorPage({
  report,
  running,
  error,
  lastRunAt,
  onRun,
}: DoctorPageProps) {
  return (
    <div className="space-y-2.5">
      <Card>
        <CardHeader
          title="连接与网络体检"
          subtitle={
            lastRunAt
              ? `上次体检 ${lastRunAt.toLocaleTimeString("zh-CN")}`
              : "仅采集脱敏状态，不读取剪贴板或凭据"
          }
          action={
            <Button
              variant="primary"
              size="sm"
              icon={
                <Radar
                  className={`h-3.5 w-3.5 ${running ? "animate-spin" : ""}`}
                />
              }
              onClick={onRun}
              disabled={running}
            >
              {running ? "体检中" : "运行体检"}
            </Button>
          }
        />

        {error && (
          <div className="mb-2.5 flex items-center gap-2 rounded-xl border border-rose-500/25 bg-rose-500/10 px-3 py-2 text-[11px] text-rose-700 dark:text-rose-300">
            <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
            <span>{error}</span>
          </div>
        )}

        {running ? (
          <div className="mira-surface-subtle flex items-center gap-3 rounded-xl px-3.5 py-3">
            <div className="relative flex h-9 w-9 shrink-0 items-center justify-center">
              <span className="mira-radar-ring absolute inset-0 rounded-full border border-blue-500/45" />
              <span className="mira-radar-ring-delayed absolute inset-0 rounded-full border border-blue-500/35" />
              <Activity className="relative h-4 w-4 text-blue-600 dark:text-blue-400" />
            </div>
            <div>
              <p className="text-xs font-medium text-[var(--mira-text)]">
                正在检测网络接口、mDNS、BLE 与服务状态...
              </p>
              <p className="mt-0.5 text-[11px] text-[var(--mira-text-muted)]">
                约需 5 秒完成采样
              </p>
            </div>
          </div>
        ) : report ? (
          <div className="space-y-1.5">
            {report.checks.map((item) => {
              const Icon =
                item.status === "ok"
                  ? CheckCircle2
                  : item.status === "warn"
                    ? AlertTriangle
                    : XCircle;
              const tone =
                item.status === "ok"
                  ? "emerald"
                  : item.status === "warn"
                    ? "amber"
                    : "rose";
              const iconClass =
                item.status === "ok"
                  ? "text-emerald-500"
                  : item.status === "warn"
                    ? "text-amber-500"
                    : "text-rose-500";
              const label =
                item.status === "ok"
                  ? "正常"
                  : item.status === "warn"
                    ? "关注"
                    : "异常";

              return (
                <div
                  key={item.id}
                  className="mira-surface-subtle flex items-start justify-between gap-2.5 rounded-xl px-3 py-2"
                >
                  <div className="flex min-w-0 items-start gap-2">
                    <Icon className={`mt-0.5 h-3.5 w-3.5 shrink-0 ${iconClass}`} />
                    <div className="min-w-0">
                      <div className="text-xs font-medium text-[var(--mira-text)]">
                        {item.title}
                      </div>
                      <p className="mt-0.5 text-[11px] leading-snug text-[var(--mira-text-muted)]">
                        {item.summary}
                      </p>
                    </div>
                  </div>
                  <div className="shrink-0">
                    <StatusBadge label={label} tone={tone} />
                  </div>
                </div>
              );
            })}
          </div>
        ) : (
          <EmptyState
            icon={<Activity className="h-4 w-4" />}
            title="尚未运行体检"
            description="点击「运行体检」一次性检查网络、证书、后台与授权状态。"
          />
        )}
      </Card>

      {report && !running && (
        <Card>
          <CardHeader title="设备发现统计" />
          <div className="grid grid-cols-3 gap-1.5">
            {[
              { label: "网络接口", value: report.discovery.interfaces },
              { label: "mDNS IPv4", value: report.discovery.mdns_ipv4 },
              { label: "mDNS IPv6", value: report.discovery.mdns_ipv6 },
              { label: "发现设备", value: report.discovery.devices.length },
              { label: "未解析", value: report.discovery.unresolved },
              {
                label: "异常广播",
                value:
                  report.discovery.invalid + report.discovery.missing_endpoint,
              },
              {
                label: "BLE 扫描",
                value: !report.discovery.ble_available
                  ? "不可用"
                  : report.discovery.ble_extended === false
                    ? "仅传统 BLE"
                    : report.discovery.ble_scan_mode === "legacy"
                      ? "传统扫描（已回退）"
                      : "可用",
              },
              { label: "BLE 观测设备", value: report.discovery.ble_observed ?? 0 },
              { label: "BLE 同网端点", value: report.discovery.ble_endpoints ?? 0 },
            ].map((metric) => (
              <div
                key={metric.label}
                className="mira-surface-subtle rounded-xl px-2.5 py-2 text-center"
              >
                <div className="text-[10px] text-[var(--mira-text-muted)]">
                  {metric.label}
                </div>
                <div className="mt-0.5 text-sm font-semibold text-[var(--mira-text)]">
                  {typeof metric.value === "number" ? (
                    <OdometerNumber value={metric.value} />
                  ) : (
                    metric.value
                  )}
                </div>
              </div>
            ))}
          </div>
          {report.discovery.hint && (
            <p className="mt-2.5 rounded-xl border border-[var(--mira-border)] bg-[var(--mira-surface-subtle)] px-3 py-2 text-[11px] text-[var(--mira-text-secondary)]">
              {report.discovery.hint}
            </p>
          )}
        </Card>
      )}
    </div>
  );
}
