import { useCallback, useEffect, useRef, useState } from "react";
import { extractErrorMessage } from "@/services/bridge";
import { discoveryService } from "@/services/discovery";
import type { DiscoveryReportDto } from "@/types/mira";

export function useDiscovery() {
  const [report, setReport] = useState<DiscoveryReportDto | null>(null);
  const [scanning, setScanning] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [lastScannedAt, setLastScannedAt] = useState<Date | null>(null);

  const scanningRef = useRef(false);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const scan = useCallback(async (timeoutSecs = 5) => {
    if (scanningRef.current) return;
    scanningRef.current = true;
    setScanning(true);
    setError(null);
    try {
      const next = await discoveryService.discover(timeoutSecs);
      if (mountedRef.current) {
        setReport(next);
        setLastScannedAt(new Date());
      }
    } catch (err) {
      if (mountedRef.current) {
        setError(extractErrorMessage(err));
      }
    } finally {
      scanningRef.current = false;
      if (mountedRef.current) {
        setScanning(false);
      }
    }
  }, []);

  return {
    report,
    scanning,
    error,
    lastScannedAt,
    scan,
  };
}
