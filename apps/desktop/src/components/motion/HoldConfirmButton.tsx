import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";

interface HoldConfirmButtonProps {
  label: string;
  holdingLabel?: string;
  durationMs?: number;
  icon?: ReactNode;
  disabled?: boolean;
  onConfirm: () => void;
  tone?: "danger" | "primary";
}

/**
 * Press-and-hold confirmation button inspired by UI Moments ("Hold to Confirm").
 * Prevents accidental destructive or high-privilege actions with tactile fill feedback.
 */
export function HoldConfirmButton({
  label,
  holdingLabel = "继续按住确认...",
  durationMs = 1000,
  icon,
  disabled = false,
  onConfirm,
  tone = "danger",
}: HoldConfirmButtonProps) {
  const [holding, setHolding] = useState(false);
  const [progress, setProgress] = useState(0);
  const rafRef = useRef<number | null>(null);
  const startRef = useRef<number>(0);
  const firedRef = useRef(false);

  const stopHold = useCallback(() => {
    setHolding(false);
    if (rafRef.current !== null) {
      cancelAnimationFrame(rafRef.current);
      rafRef.current = null;
    }
    setProgress(0);
    firedRef.current = false;
  }, []);

  useEffect(() => stopHold, [stopHold]);

  useEffect(() => {
    if (disabled) {
      stopHold();
    }
  }, [disabled, stopHold]);

  const startHold = () => {
    if (disabled) return;
    firedRef.current = false;
    setHolding(true);
    startRef.current = performance.now();

    const tick = (now: number) => {
      const elapsed = now - startRef.current;
      const pct = Math.min(1, elapsed / durationMs);
      setProgress(pct);
      if (pct >= 1) {
        if (!firedRef.current) {
          firedRef.current = true;
          stopHold();
          onConfirm();
        }
        return;
      }
      rafRef.current = requestAnimationFrame(tick);
    };
    rafRef.current = requestAnimationFrame(tick);
  };

  const palette =
    tone === "danger"
      ? {
          base: "border-rose-500/30 bg-rose-500/10 text-rose-600 dark:text-rose-400",
          fill: "bg-rose-600/25 dark:bg-rose-500/30",
        }
      : {
          base: "border-blue-500/35 bg-blue-500/12 text-blue-700 dark:text-blue-300",
          fill: "bg-blue-600/25 dark:bg-blue-400/30",
        };

  return (
    <button
      type="button"
      disabled={disabled}
      onPointerDown={(e) => {
        if (e.button !== 0) return;
        startHold();
      }}
      onPointerUp={stopHold}
      onPointerLeave={stopHold}
      onPointerCancel={stopHold}
      onBlur={stopHold}
      onKeyDown={(e) => {
        if ((e.key === " " || e.key === "Enter") && !e.repeat) {
          e.preventDefault();
          startHold();
        }
      }}
      onKeyUp={(e) => {
        if (e.key === " " || e.key === "Enter") {
          e.preventDefault();
          stopHold();
        }
      }}
      className={`mira-pressable relative inline-flex h-8 cursor-pointer items-center justify-center gap-1.5 overflow-hidden rounded-xl border px-3 text-xs font-medium select-none disabled:cursor-not-allowed disabled:opacity-50 ${palette.base}`}
    >
      <span
        aria-hidden
        className={`pointer-events-none absolute inset-y-0 left-0 origin-left ${palette.fill}`}
        style={{
          width: "100%",
          transform: `scaleX(${progress})`,
          transition: holding ? "none" : "transform 200ms var(--ease-out-expo)",
        }}
      />
      <span className="relative z-10 inline-flex items-center gap-1.5">
        {icon}
        <span>{holding ? holdingLabel : label}</span>
      </span>
    </button>
  );
}
