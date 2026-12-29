import { ShieldAlert, ShieldCheck, X } from "lucide-react";
import { useEffect } from "react";
import { createPortal } from "react-dom";
import { HoldConfirmButton } from "@/components/motion/HoldConfirmButton";
import { Button } from "@/components/ui/Button";
import type { ConfigDto } from "@/types/mira";

interface SharingConsentModalProps {
  open: boolean;
  config: ConfigDto;
  busy: boolean;
  onCancel: () => void;
  onConfirmAuthorize: () => void;
}

export function SharingConsentModal({
  open,
  config,
  busy,
  onCancel,
  onConfirmAuthorize,
}: SharingConsentModalProps) {
  useEffect(() => {
    if (!open || busy) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        onCancel();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [busy, onCancel, open]);

  if (!open) return null;

  const capabilities: string[] = [];
  if (config.clipboard) capabilities.push("短文本剪贴板（≤ 3,072 字节）");
  if (config.long_text) capabilities.push("实验性长文本（≤ 60 KiB）");
  if (config.images) capabilities.push("实验性单张 PNG 图片（≤ 4 MiB）");
  if (config.files) capabilities.push(`实验性单文件收发（目录：${config.files}）`);

  return createPortal(
    <div
      role="dialog"
      aria-modal="true"
      aria-labelledby="mira-consent-title"
      className="fixed inset-0 z-50 flex items-center justify-center bg-slate-950/45 p-3.5 backdrop-blur-[3px]"
    >
      <div className="mira-page-enter mira-surface max-h-[calc(100vh-2rem)] w-full max-w-[396px] overflow-y-auto rounded-2xl p-4 shadow-2xl">
        <div className="flex items-start justify-between gap-3">
          <div className="flex items-center gap-2.5">
            <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-blue-500/12 text-blue-600 dark:text-blue-400">
              <ShieldCheck className="h-5 w-5" />
            </div>
            <div>
              <h2
                id="mira-consent-title"
                className="text-base font-semibold text-[var(--mira-text)]"
              >
                确认并授权后台共享范围
              </h2>
              <p className="text-xs text-[var(--mira-text-muted)]">
                核对以下共享边界后，长按按钮写入当前账号授权
              </p>
            </div>
          </div>
          <button
            type="button"
            aria-label="关闭弹窗"
            disabled={busy}
            onClick={onCancel}
            className="cursor-pointer rounded-lg p-1 text-[var(--mira-text-muted)] hover:bg-slate-500/10 hover:text-[var(--mira-text)]"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        <div className="mt-4 space-y-2.5 rounded-xl border border-[var(--mira-border)] bg-[var(--mira-surface-subtle)] p-3.5 text-xs">
          <div className="flex items-start justify-between gap-3">
            <span className="shrink-0 text-[var(--mira-text-muted)]">共享目标设备</span>
            <span className="text-right font-medium text-[var(--mira-text)]">
              {config.name?.trim()
                ? `仅指定设备「${config.name.trim()}」`
                : "所有已连接的同账号兼容设备"}
            </span>
          </div>
          <div className="border-t border-[var(--mira-border)] pt-2.5">
            <div className="text-[var(--mira-text-muted)]">将启用的同步内容</div>
            <ul className="mt-1.5 space-y-1 text-[var(--mira-text)]">
              {capabilities.map((item) => (
                <li key={item} className="flex items-start gap-1.5">
                  <span className="mt-1.5 h-1.5 w-1.5 shrink-0 rounded-full bg-blue-500" />
                  <span className="break-all">{item}</span>
                </li>
              ))}
            </ul>
          </div>
        </div>

        <div className="mt-3 flex items-start gap-2 rounded-xl border border-amber-500/25 bg-amber-500/10 px-3 py-2.5 text-[11px] leading-relaxed text-amber-800 dark:text-amber-200">
          <ShieldAlert className="mt-0.5 h-4 w-4 shrink-0" />
          <span>
            密码、验证码等敏感剪贴板内容也可能被同步。授权过程会短暂停止后台、写入配置与授权并自动重启。
          </span>
        </div>

        <div className="mt-5 flex items-center justify-end gap-2">
          <Button variant="ghost" size="sm" onClick={onCancel} disabled={busy}>
            暂不授权
          </Button>
          <HoldConfirmButton
            tone="primary"
            durationMs={950}
            label={busy ? "正在保存并授权..." : "长按确认并授权共享"}
            holdingLabel="继续按住写入授权..."
            icon={<ShieldCheck className="h-3.5 w-3.5" />}
            disabled={busy}
            onConfirm={onConfirmAuthorize}
          />
        </div>
      </div>
    </div>,
    document.body,
  );
}
