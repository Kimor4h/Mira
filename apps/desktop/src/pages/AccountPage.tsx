import {
  AlertTriangle,
  CheckCircle2,
  KeyRound,
  Loader2,
  LogOut,
  QrCode,
  RefreshCw,
  ShieldCheck,
  X,
} from "lucide-react";
import type { DaemonAction } from "@/hooks/useDaemonStatus";
import { HoldConfirmButton } from "@/components/motion/HoldConfirmButton";
import { InkSwitch } from "@/components/motion/InkSwitch";
import { OdometerNumber } from "@/components/motion/OdometerNumber";
import { StepTrack } from "@/components/motion/StepTrack";
import { Button } from "@/components/ui/Button";
import { Card, CardHeader } from "@/components/ui/Card";
import { QrCodeSvg } from "@/components/ui/QrCodeSvg";
import { StatusBadge } from "@/components/ui/StatusBadge";
import {
  formatUnixTimestamp,
  type AccountOverviewDto,
  type LoginProgressEvent,
} from "@/types/mira";

interface AccountPageProps {
  overview: AccountOverviewDto | null;
  loading: boolean;
  busyAction: "check" | "enroll" | "logout" | null;
  autoStartDaemon: boolean;
  activeLoginAutoStart: boolean;
  onAutoStartDaemonChange: (enabled: boolean) => void;
  starting: boolean;
  loginEvent: LoginProgressEvent | null;
  remainingSecs: number;
  isLoginInProgress: boolean;
  daemonRunning: boolean;
  daemonUnknown: boolean;
  daemonBusy: DaemonAction | null;
  onStopDaemon: () => void;
  error: string | null;
  notice: string | null;
  onStartLogin: (autoStartDaemon: boolean) => void;
  onCancelLogin: () => void;
  onCheckCert: () => void;
  onEnrollCert: () => void;
  onLogout: () => void;
}

export function AccountPage({
  overview,
  loading,
  busyAction,
  autoStartDaemon,
  activeLoginAutoStart,
  onAutoStartDaemonChange,
  starting,
  loginEvent,
  remainingSecs,
  isLoginInProgress,
  daemonRunning,
  daemonUnknown,
  daemonBusy,
  onStopDaemon,
  error,
  notice,
  onStartLogin,
  onCancelLogin,
  onCheckCert,
  onEnrollCert,
  onLogout,
}: AccountPageProps) {
  const needsDisconnect = daemonRunning || daemonUnknown;
  const serviceBusy = needsDisconnect || daemonBusy !== null || busyAction !== null;
  const sessionSaved = Boolean(overview?.session_saved);
  const deviceReady = Boolean(overview?.device_ready);

  const showDaemonStep =
    loginEvent?.stage === "starting_daemon" ||
    (loginEvent?.stage === "completed"
      ? loginEvent.daemon_started || activeLoginAutoStart
      : activeLoginAutoStart);

  const loginSteps = showDaemonStep
    ? ["请求码", "扫码", "证书", "启动"]
    : ["请求码", "扫码", "证书"];

  const requesting = starting || loginEvent?.stage === "requesting";
  const activeLoginStep =
    requesting
      ? 0
      : loginEvent?.stage === "qr_ready"
        ? 1
        : loginEvent?.stage === "enrolling"
          ? 2
          : loginEvent?.stage === "starting_daemon"
            ? 3
            : loginEvent?.stage === "completed"
              ? loginSteps.length
              : -1;

  return (
    <div className="space-y-2.5">
      {error && (
        <div className="flex items-center gap-2 rounded-2xl border border-rose-500/25 bg-rose-500/10 px-3.5 py-2.5 text-xs text-rose-700 dark:text-rose-300">
          <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
          <span>{error}</span>
        </div>
      )}

      {notice && (
        <div className="flex items-center gap-2 rounded-2xl border border-emerald-500/25 bg-emerald-500/10 px-3.5 py-2.5 text-xs text-emerald-700 dark:text-emerald-300">
          <CheckCircle2 className="h-3.5 w-3.5 shrink-0" />
          <span>{notice}</span>
        </div>
      )}

      {/* Compact Identity & Certificate Card */}
      <Card>
        <CardHeader
          title="账号与设备证书"
          subtitle="私钥仅保存在系统凭据库，永不离开本机"
          action={
            <StatusBadge
              label={
                loading
                  ? "读取中"
                  : sessionSaved
                    ? deviceReady
                      ? "证书有效"
                      : "待签发"
                    : "未登录"
              }
              tone={
                sessionSaved
                  ? deviceReady
                    ? "emerald"
                    : "amber"
                  : "slate"
              }
            />
          }
        />

        <div className="grid grid-cols-2 gap-2">
          <div className="mira-surface-subtle rounded-xl px-3 py-2">
            <div className="text-[11px] text-[var(--mira-text-muted)]">
              小米账号会话
            </div>
            <div className="mt-0.5 text-xs font-semibold text-[var(--mira-text)]">
              {sessionSaved ? "已保存" : "未登录"}
            </div>
          </div>
          <div className="mira-surface-subtle rounded-xl px-3 py-2">
            <div className="text-[11px] text-[var(--mira-text-muted)]">
              证书有效期至
            </div>
            <div className="mt-0.5 tabular-nums text-xs font-semibold text-[var(--mira-text)]">
              {formatUnixTimestamp(overview?.valid_until_unix ?? null)}
            </div>
          </div>
        </div>

        {sessionSaved && (
          <div className="mt-3 flex flex-wrap items-center justify-between gap-2 border-t border-[var(--mira-border)] pt-3">
            <div className="flex items-center gap-1.5">
              <Button
                variant="secondary"
                size="sm"
                icon={<ShieldCheck className="h-3.5 w-3.5" />}
                onClick={onCheckCert}
                disabled={busyAction !== null || isLoginInProgress}
              >
                {busyAction === "check" ? "核验中" : "核验"}
              </Button>
              <Button
                variant="secondary"
                size="sm"
                icon={<KeyRound className="h-3.5 w-3.5" />}
                onClick={onEnrollCert}
                disabled={serviceBusy || isLoginInProgress}
              >
                {busyAction === "enroll" ? "申请中" : "刷新证书"}
              </Button>
            </div>

            <HoldConfirmButton
              label="长按退出"
              holdingLabel="继续按住..."
              durationMs={1000}
              icon={<LogOut className="h-3.5 w-3.5" />}
              disabled={busyAction !== null || isLoginInProgress}
              onConfirm={onLogout}
            />
          </div>
        )}
      </Card>

      {/* Compact QR Login Card */}
      <Card>
        <CardHeader
          title={sessionSaved ? "重新扫码授权" : "小米手机扫码登录"}
          subtitle="Rust 层直接生成二维码矩阵，请勿截图分享"
        />

        {needsDisconnect && (
          <div className="mb-3 flex items-center gap-2 rounded-xl border border-amber-500/25 bg-amber-500/10 px-3 py-2 text-[11px] text-amber-800 dark:text-amber-200">
            <span>
              {daemonUnknown ? "连接状态未知。" : "设备互联正在运行。"}
              扫码或刷新证书前请先断开连接。
            </span>
            <Button
              variant="secondary"
              size="sm"
              className="shrink-0"
              onClick={onStopDaemon}
              disabled={daemonBusy !== null}
            >
              {daemonUnknown ? "尝试断开连接" : "断开连接"}
            </Button>
          </div>
        )}

        {activeLoginStep >= 0 && (
          <div className="mb-4 flex justify-center">
            <StepTrack steps={loginSteps} activeStep={activeLoginStep} />
          </div>
        )}

        {loginEvent?.stage === "qr_ready" ? (
          <div className="flex flex-col items-center gap-3 py-1 text-center">
            <QrCodeSvg qr={loginEvent.qr} size={184} />
            <div className="space-y-0.5">
              <p className="text-xs font-medium text-[var(--mira-text)]">
                请用小米手机「扫一扫」确认授权
              </p>
              <p className="flex items-center justify-center gap-1 text-[11px] text-[var(--mira-text-muted)]">
                <span>剩余</span>
                <OdometerNumber
                  value={remainingSecs}
                  className="font-semibold text-[var(--mira-text-secondary)]"
                />
                <span>秒</span>
              </p>
            </div>
            <div className="flex items-center gap-2">
              <Button
                variant="secondary"
                size="sm"
                icon={<RefreshCw className="h-3.5 w-3.5" />}
                disabled={serviceBusy}
                onClick={() => onStartLogin(autoStartDaemon)}
              >
                刷新
              </Button>
              <Button
                variant="ghost"
                size="sm"
                icon={<X className="h-3.5 w-3.5" />}
                onClick={onCancelLogin}
              >
                取消
              </Button>
            </div>
          </div>
        ) : requesting ||
          loginEvent?.stage === "enrolling" ||
          loginEvent?.stage === "starting_daemon" ? (
          <div className="flex flex-col items-center gap-2.5 py-6 text-center">
            <Loader2 className="h-7 w-7 animate-spin text-blue-600 dark:text-blue-400" />
            <p className="text-xs font-medium text-[var(--mira-text)]">
              {requesting
                ? "正在请求登录二维码..."
                : loginEvent?.stage === "enrolling"
                  ? "扫码成功，正在签发本机证书..."
                  : "证书就绪，正在启动后台服务..."}
            </p>
            {requesting && (
              <Button variant="ghost" size="sm" onClick={onCancelLogin}>
                取消
              </Button>
            )}
          </div>
        ) : (
          <div className="space-y-3">
            <div className="mira-surface-subtle flex items-center justify-between gap-3 rounded-xl px-3 py-2.5">
              <span className="text-xs text-[var(--mira-text-secondary)]">
                扫码签发证书后自动启动后台
              </span>
              <InkSwitch
                checked={autoStartDaemon}
                onChange={onAutoStartDaemonChange}
                label="扫码签发证书后自动启动后台"
              />
            </div>
            <Button
              variant="primary"
              className="w-full"
              icon={<QrCode className="h-4 w-4" />}
              onClick={() => onStartLogin(autoStartDaemon)}
              disabled={serviceBusy || loading}
            >
              生成登录二维码
            </Button>
          </div>
        )}
      </Card>
    </div>
  );
}
