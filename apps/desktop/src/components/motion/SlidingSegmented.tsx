import type { ReactNode } from "react";

export interface SegmentOption<T extends string> {
  value: T;
  label: string;
  icon?: ReactNode;
}

interface SlidingSegmentedProps<T extends string> {
  options: Array<SegmentOption<T>>;
  value: T;
  onChange: (value: T) => void;
  ariaLabel: string;
  compact?: boolean;
}

/**
 * Spring-sliding segmented control with a smoothly gliding indicator pill.
 */
export function SlidingSegmented<T extends string>({
  options,
  value,
  onChange,
  ariaLabel,
  compact = false,
}: SlidingSegmentedProps<T>) {
  const activeIndex = Math.max(
    0,
    options.findIndex((item) => item.value === value),
  );
  const count = Math.max(1, options.length);

  return (
    <div
      role="radiogroup"
      aria-label={ariaLabel}
      className="relative grid rounded-full bg-slate-200/70 p-1 dark:bg-white/7"
      style={{ gridTemplateColumns: `repeat(${count}, minmax(0, 1fr))` }}
    >
      {/* Gliding indicator */}
      <span
        aria-hidden
        className="mira-spring-transition pointer-events-none absolute top-1 bottom-1 left-1 rounded-full bg-[var(--mira-surface)] shadow-[0_1px_4px_rgba(15,23,42,0.12)]"
        style={{
          width: `calc((100% - 8px) / ${count})`,
          transform: `translateX(${activeIndex * 100}%)`,
          transition: "transform 300ms var(--ease-spring)",
        }}
      />

      {options.map((option) => {
        const selected = option.value === value;
        return (
          <button
            key={option.value}
            type="button"
            role="radio"
            aria-checked={selected}
            title={option.label}
            onClick={() => onChange(option.value)}
            className={`relative z-10 flex cursor-pointer items-center justify-center gap-1.5 rounded-lg font-medium transition-colors duration-150 ${
              compact ? "py-1.5 text-xs" : "px-3 py-1.5 text-xs"
            } ${
              selected
                ? "text-[var(--mira-text)]"
                : "text-[var(--mira-text-muted)] hover:text-[var(--mira-text)]"
            }`}
          >
            {option.icon}
            {!compact && <span className="truncate">{option.label}</span>}
          </button>
        );
      })}
    </div>
  );
}
