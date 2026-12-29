interface StatusBadgeProps {
  label: string;
  tone: "emerald" | "blue" | "amber" | "slate" | "rose";
  pulse?: boolean;
}

const TONE_STYLES = {
  emerald: {
    pill: "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border-emerald-500/25",
    dot: "bg-emerald-500",
  },
  blue: {
    pill: "bg-blue-500/12 text-blue-700 dark:text-blue-300 border-blue-500/25",
    dot: "bg-blue-500",
  },
  amber: {
    pill: "bg-amber-500/14 text-amber-800 dark:text-amber-300 border-amber-500/25",
    dot: "bg-amber-500",
  },
  slate: {
    pill: "bg-slate-500/10 text-slate-600 dark:text-slate-300 border-slate-500/20",
    dot: "bg-slate-400",
  },
  rose: {
    pill: "bg-rose-500/12 text-rose-700 dark:text-rose-300 border-rose-500/25",
    dot: "bg-rose-500",
  },
} as const;

export function StatusBadge({
  label,
  tone,
  pulse = false,
}: StatusBadgeProps) {
  const style = TONE_STYLES[tone];
  return (
    <span
      className={`inline-flex shrink-0 items-center gap-1.5 whitespace-nowrap rounded-full border px-2 py-0.5 text-[11px] font-medium ${style.pill}`}
    >
      <span className="relative flex h-2 w-2">
        {pulse && (
          <span
            className={`absolute inline-flex h-full w-full animate-ping rounded-full opacity-70 ${style.dot}`}
          />
        )}
        <span className={`relative inline-flex h-2 w-2 rounded-full ${style.dot}`} />
      </span>
      {label}
    </span>
  );
}
