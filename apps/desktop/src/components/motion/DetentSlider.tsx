import { OdometerNumber } from "@/components/motion/OdometerNumber";

interface DetentSliderProps {
  value: number;
  min: number;
  max: number;
  detents: number[];
  unit?: string;
  onChange: (value: number) => void;
  disabled?: boolean;
}

/**
 * Tactile detent slider inspired by UI Moments ("Detent Slider").
 * Supports smooth dragging across [min, max] plus crisp quick-snap preset detents.
 */
export function DetentSlider({
  value,
  min,
  max,
  detents,
  unit = "秒",
  onChange,
  disabled = false,
}: DetentSliderProps) {
  const clamped = Math.max(min, Math.min(max, value));
  const percent = ((clamped - min) / (max - min)) * 100;

  return (
    <div className="space-y-3">
      <div className="flex items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-1.5">
          {detents.map((point) => {
            const active = clamped === point;
            return (
              <button
                key={point}
                type="button"
                disabled={disabled}
                onClick={() => onChange(point)}
                className={`mira-pressable cursor-pointer rounded-lg border px-2 py-0.5 tabular-nums text-[11px] font-medium ${
                  active
                    ? "border-blue-600/50 bg-blue-600/12 text-blue-600 dark:border-blue-400/50 dark:bg-blue-500/20 dark:text-blue-300"
                    : "border-[var(--mira-border)] bg-[var(--mira-surface-subtle)] text-[var(--mira-text-muted)] hover:text-[var(--mira-text)]"
                }`}
              >
                {point}s
              </button>
            );
          })}
        </div>
        <div className="flex items-baseline gap-1 text-sm font-semibold text-[var(--mira-text)]">
          <OdometerNumber value={clamped} />
          <span className="text-xs font-normal text-[var(--mira-text-muted)]">
            {unit}
          </span>
        </div>
      </div>

      <div className="relative flex h-6 items-center">
        {/* Track */}
        <div className="relative h-1.5 w-full overflow-hidden rounded-full bg-slate-200 dark:bg-white/10">
          <div
            className="mira-spring-transition h-full rounded-full bg-blue-600 dark:bg-blue-400"
            style={{
              width: `${percent}%`,
              transition: "width 160ms var(--ease-out-expo)",
            }}
          />
        </div>

        {/* Detent tick dots */}
        <div className="pointer-events-none absolute inset-x-0 flex items-center">
          {detents.map((point) => {
            const pos = ((point - min) / (max - min)) * 100;
            const passed = clamped >= point;
            return (
              <span
                key={point}
                className={`absolute h-1.5 w-1.5 -translate-x-1/2 rounded-full ${
                  passed
                    ? "bg-white/85 dark:bg-slate-900/80"
                    : "bg-slate-400/55 dark:bg-white/25"
                }`}
                style={{ left: `${pos}%` }}
              />
            );
          })}
        </div>

        {/* Native accessible range input */}
        <input
          type="range"
          min={min}
          max={max}
          step={1}
          value={clamped}
          disabled={disabled}
          onChange={(e) => onChange(Number(e.target.value))}
          aria-label="空闲超时时间（秒）"
          className="peer absolute inset-0 h-full w-full cursor-pointer opacity-0 disabled:cursor-not-allowed"
        />

        {/* Visual thumb */}
        <span
          aria-hidden
          className="mira-spring-transition pointer-events-none absolute h-4 w-4 -translate-x-1/2 rounded-full border-2 border-blue-600 bg-white shadow-sm peer-focus-visible:ring-2 peer-focus-visible:ring-blue-500/60 peer-focus-visible:ring-offset-2 peer-focus-visible:ring-offset-[var(--mira-surface)] dark:border-blue-400 dark:bg-slate-900"
          style={{
            left: `${percent}%`,
            transition: "left 140ms var(--ease-out-expo)",
          }}
        />
      </div>
    </div>
  );
}
