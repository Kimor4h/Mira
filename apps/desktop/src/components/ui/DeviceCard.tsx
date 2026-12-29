import { Cpu, Laptop, Smartphone, Tablet } from "lucide-react";
import type { ReactNode } from "react";
import { AppIcon } from "@/components/ui/Icon";
import { deviceKindLabel, type DeviceDto } from "@/types/mira";

interface DeviceCardProps {
  device: DeviceDto;
  badge?: ReactNode;
  action?: ReactNode;
  subtitle?: string;
}

function deviceVisual(deviceType: number) {
  if (deviceType === 1) {
    return {
      icon: Smartphone,
      iconClass: "h-4 w-4",
      tileClass: "bg-blue-500/12 text-blue-600 dark:text-blue-400",
    };
  }
  if (deviceType === 2) {
    return {
      icon: Tablet,
      // Landscape orientation makes tablets unmistakably distinct from phones.
      iconClass: "h-4 w-4 -rotate-90",
      tileClass: "bg-violet-500/12 text-violet-600 dark:text-violet-400",
    };
  }
  if (deviceType === 14) {
    return {
      icon: Laptop,
      iconClass: "h-4 w-4",
      tileClass: "bg-emerald-500/12 text-emerald-600 dark:text-emerald-400",
    };
  }
  return {
    icon: Cpu,
    iconClass: "h-4 w-4",
    tileClass: "bg-slate-500/12 text-slate-600 dark:text-slate-300",
  };
}

export function DeviceCard({
  device,
  badge,
  action,
  subtitle,
}: DeviceCardProps) {
  const { icon, iconClass, tileClass } = deviceVisual(device.device_type);
  const displayName = device.name ?? "未公开名称";

  return (
    <div className="mira-surface-subtle mira-card-hover flex items-center justify-between gap-2.5 rounded-xl px-3 py-2">
      <div className="flex min-w-0 flex-1 items-center gap-2.5">
        <div
          className={`flex h-8 w-8 shrink-0 items-center justify-center rounded-lg ${tileClass}`}
        >
          <AppIcon icon={icon} className={iconClass} />
        </div>
        <div className="min-w-0 flex-1">
          <div className="flex min-w-0 items-center gap-1.5">
            <span
              title={displayName}
              className="min-w-0 truncate text-[13px] font-medium text-[var(--mira-text)]"
            >
              {displayName}
            </span>
            {badge}
          </div>
          <p className="truncate text-[11px] text-[var(--mira-text-muted)]">
            {subtitle ?? deviceKindLabel(device.device_type)}
          </p>
        </div>
      </div>
      {action && <div className="shrink-0">{action}</div>}
    </div>
  );
}
