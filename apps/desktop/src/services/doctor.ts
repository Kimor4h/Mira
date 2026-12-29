import { invokeCommand } from "@/services/bridge";
import type { DoctorReportDto } from "@/types/mira";

export const doctorService = {
  run: (timeoutSecs = 5) =>
    invokeCommand<DoctorReportDto>("doctor_run", { timeoutSecs }),
};
