import { invokeCommand } from "@/services/bridge";
import type { DiscoveryReportDto } from "@/types/mira";

export const discoveryService = {
  discover: (timeoutSecs = 5) =>
    invokeCommand<DiscoveryReportDto>("discover_devices", {
      timeoutSecs,
    }),
};
