import { Check } from "lucide-react";

interface StepTrackProps {
  steps: string[];
  activeStep: number; // 0-based; >= steps.length means all done
}

/**
 * Animated progress step track inspired by UI Moments ("Step Track").
 */
export function StepTrack({ steps, activeStep }: StepTrackProps) {
  const clamped = Math.max(0, Math.min(activeStep, steps.length));
  const ratio =
    steps.length > 1
      ? Math.min(1, clamped / (steps.length - 1))
      : clamped > 0
        ? 1
        : 0;

  return (
    <div className="w-full max-w-md">
      <div className="relative flex items-center justify-between">
        {/* Background track */}
        <div className="absolute right-4 left-4 top-3.5 h-[2px] rounded-full bg-slate-200 dark:bg-white/10" />
        {/* Animated fill track */}
        <div
          className="mira-spring-transition absolute left-4 top-3.5 h-[2px] origin-left rounded-full bg-blue-600 dark:bg-blue-400"
          style={{
            width: "calc(100% - 32px)",
            transform: `scaleX(${ratio})`,
            transition: "transform 420ms var(--ease-out-expo)",
          }}
        />

        {steps.map((label, index) => {
          const done = index < clamped;
          const active = index === clamped;
          return (
            <div
              key={label}
              className="relative z-10 flex flex-col items-center gap-1.5"
            >
              <div
                className={`mira-spring-transition flex h-7 w-7 items-center justify-center rounded-full border text-xs font-semibold ${
                  done
                    ? "border-blue-600 bg-blue-600 text-white dark:border-blue-500 dark:bg-blue-500"
                    : active
                      ? "border-blue-600 bg-[var(--mira-surface)] text-blue-600 shadow-[0_0_0_4px_rgba(37,99,235,0.16)] dark:border-blue-400 dark:text-blue-300"
                      : "border-[var(--mira-border-strong)] bg-[var(--mira-surface)] text-[var(--mira-text-muted)]"
                }`}
                style={{
                  transform: active ? "scale(1.08)" : "scale(1)",
                  transition: "transform 280ms var(--ease-spring), background-color 220ms ease",
                }}
              >
                {done ? <Check className="h-3.5 w-3.5" /> : index + 1}
              </div>
              <span
                className={`text-[11px] font-medium transition-colors ${
                  done || active
                    ? "text-[var(--mira-text)]"
                    : "text-[var(--mira-text-muted)]"
                }`}
              >
                {label}
              </span>
            </div>
          );
        })}
      </div>
    </div>
  );
}
