import { AlertTriangle, CheckCircle2, Info, X } from "lucide-react";

export interface ToastItem {
  id: number;
  tone: "success" | "error" | "info";
  title: string;
  detail?: string;
}

interface ToastStackProps {
  items: ToastItem[];
  onDismiss: (id: number) => void;
}

/**
 * Depth-stacked spring toast notifications inspired by UI Moments ("Toast").
 */
export function ToastStack({ items, onDismiss }: ToastStackProps) {
  if (items.length === 0) return null;

  const visible = items.slice(-3).reverse();

  return (
    <div
      aria-live="polite"
      className="pointer-events-none fixed right-3 bottom-3 left-3 z-50 mx-auto flex max-w-[436px] flex-col items-end gap-1.5"
    >
      {visible.map((item, depth) => {
        const Icon =
          item.tone === "success"
            ? CheckCircle2
            : item.tone === "error"
              ? AlertTriangle
              : Info;
        const iconTone =
          item.tone === "success"
            ? "text-emerald-500"
            : item.tone === "error"
              ? "text-rose-500"
              : "text-blue-500";

        return (
          <div
            key={item.id}
            className="mira-toast-enter mira-surface mira-spring-transition pointer-events-auto flex w-full items-start gap-2.5 rounded-2xl px-3.5 py-3 shadow-[0_12px_30px_-14px_rgba(15,23,42,0.35)]"
            style={{
              transform: `scale(${1 - depth * 0.035})`,
              opacity: 1 - depth * 0.14,
              transition: "transform 280ms var(--ease-spring), opacity 220ms ease",
            }}
          >
            <Icon className={`mt-0.5 h-4 w-4 shrink-0 ${iconTone}`} />
            <div className="min-w-0 flex-1">
              <p className="text-xs font-semibold text-[var(--mira-text)]">
                {item.title}
              </p>
              {item.detail && (
                <p className="mt-0.5 text-[11px] leading-relaxed text-[var(--mira-text-muted)]">
                  {item.detail}
                </p>
              )}
            </div>
            <button
              type="button"
              aria-label="关闭提示"
              onClick={() => onDismiss(item.id)}
              className="cursor-pointer rounded-md p-0.5 text-[var(--mira-text-muted)] hover:bg-slate-500/10 hover:text-[var(--mira-text)]"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
        );
      })}
    </div>
  );
}
