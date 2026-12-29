interface OdometerNumberProps {
  value: number;
  className?: string;
}

const DIGITS = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];

/**
 * Vertical rolling digit counter inspired by UI Moments ("Odometer Stepper").
 */
export function OdometerNumber({
  value,
  className = "",
}: OdometerNumberProps) {
  const safe = Number.isFinite(value) ? Math.max(0, Math.floor(value)) : 0;
  const chars = String(safe).split("");

  return (
    <span
      className={`inline-flex items-baseline tabular-nums leading-none ${className}`}
      aria-label={String(safe)}
    >
      {chars.map((char, idx) => {
        const digit = Number(char);
        return (
          <span
            key={`${chars.length - idx}`}
            className="relative inline-block h-[1em] w-[0.64em] overflow-hidden align-baseline"
          >
            <span
              aria-hidden
              className="mira-spring-transition flex flex-col"
              style={{
                transform: `translateY(-${digit * 10}%)`,
                transition: "transform 340ms var(--ease-spring)",
              }}
            >
              {DIGITS.map((d) => (
                <span
                  key={d}
                  className="flex h-[1em] items-center justify-center leading-none"
                >
                  {d}
                </span>
              ))}
            </span>
          </span>
        );
      })}
    </span>
  );
}
