import { useCallback, useState } from "react";
import { extractErrorMessage } from "@/services/bridge";
import { doctorService } from "@/services/doctor";
import type { DoctorReportDto } from "@/types/mira";

export function useDoctor() {
  const [report, setReport] = useState<DoctorReportDto | null>(null);
  const [running, setRunning] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [lastRunAt, setLastRunAt] = useState<Date | null>(null);

  const run = useCallback(async (timeoutSecs = 5) => {
    setRunning(true);
    setError(null);
    try {
      const next = await doctorService.run(timeoutSecs);
      setReport(next);
      setLastRunAt(new Date());
    } catch (err) {
      setError(extractErrorMessage(err));
    } finally {
      setRunning(false);
    }
  }, []);

  return {
    report,
    running,
    error,
    lastRunAt,
    run,
  };
}
