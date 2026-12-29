import { invokeCommand, listenEvent } from "@/services/bridge";
import type { AccountOverviewDto, LoginProgressEvent } from "@/types/mira";

export const LOGIN_PROGRESS_EVENT = "mira://login-progress";

export const accountService = {
  overview: () => invokeCommand<AccountOverviewDto>("account_overview"),
  checkCert: () => invokeCommand<AccountOverviewDto>("cert_check"),
  enrollCert: () => invokeCommand<AccountOverviewDto>("cert_enroll"),
  startQrLogin: (autoStartDaemon = true) =>
    invokeCommand<number>("qr_login_start", { autoStartDaemon }),
  cancelQrLogin: () => invokeCommand<boolean>("qr_login_cancel"),
  logout: () => invokeCommand<void>("account_logout"),
  onLoginProgress: (handler: (event: LoginProgressEvent) => void) =>
    listenEvent<LoginProgressEvent>(LOGIN_PROGRESS_EVENT, handler),
};
