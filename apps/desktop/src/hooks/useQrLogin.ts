import { useCallback, useEffect, useRef, useState } from "react";
import { accountService } from "@/services/account";
import { extractErrorMessage, isTauriRuntime } from "@/services/bridge";
import type { AccountOverviewDto, LoginProgressEvent } from "@/types/mira";

interface UseQrLoginOptions {
  onAccountChanged?: () => void;
}

export function useQrLogin(options: UseQrLoginOptions = {}) {
  const { onAccountChanged } = options;
  const [overview, setOverview] = useState<AccountOverviewDto | null>(null);
  const [loading, setLoading] = useState(true);
  const [busyAction, setBusyAction] = useState<
    "check" | "enroll" | "logout" | null
  >(null);
  const [autoStartDaemon, setAutoStartDaemon] = useState(true);
  const [activeLoginAutoStart, setActiveLoginAutoStart] = useState(true);
  const [loginEvent, setLoginEvent] = useState<LoginProgressEvent | null>(null);
  const [remainingSecs, setRemainingSecs] = useState<number>(0);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const activeAttemptId = useRef<number | null>(null);
  const [starting, setStarting] = useState(false);
  // Progress may reach the webview before the command returns its attempt ID.
  const pendingStart = useRef<Map<number, LoginProgressEvent> | null>(null);
  const onAccountChangedRef = useRef(onAccountChanged);

  useEffect(() => {
    onAccountChangedRef.current = onAccountChanged;
  }, [onAccountChanged]);

  const refreshOverview = useCallback(async (silent = false) => {
    if (!isTauriRuntime()) {
      setLoading(false);
      return;
    }
    try {
      const next = await accountService.overview();
      setOverview(next);
    } catch (err) {
      if (!silent) {
        setError(extractErrorMessage(err));
      }
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void refreshOverview();
  }, [refreshOverview]);

  const applyProgress = useCallback((event: LoginProgressEvent) => {
    if (event.attempt_id !== activeAttemptId.current) return;
    setLoginEvent(event);
    if (event.stage === "qr_ready") {
      setRemainingSecs(event.qr.expires_in_secs);
      setError(null);
    } else if (event.stage === "completed") {
      activeAttemptId.current = null;
      setRemainingSecs(0);
      setNotice(
        event.warning ??
          (event.daemon_started
            ? "扫码登录成功，设备证书已就绪并已启动后台服务。"
            : "扫码登录成功，设备证书已就绪。"),
      );
      void refreshOverview(true);
      onAccountChangedRef.current?.();
    } else if (event.stage === "failed") {
      activeAttemptId.current = null;
      setRemainingSecs(0);
      setError(event.message);
      void refreshOverview(true);
    } else if (event.stage === "cancelled") {
      activeAttemptId.current = null;
      setRemainingSecs(0);
    }
  }, [refreshOverview]);

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | null = null;

    void accountService
      .onLoginProgress((event) => {
        if (!active) return;
        if (pendingStart.current) {
          pendingStart.current.set(event.attempt_id, event);
        } else {
          applyProgress(event);
        }
      })
      .then((fn) => {
        if (active) {
          unlisten = fn;
        } else {
          fn();
        }
      })
      .catch((err) => {
        if (active) {
          setError(extractErrorMessage(err));
        }
      });

    return () => {
      active = false;
      unlisten?.();
    };
  }, [applyProgress]);

  const qrAttemptId =
    loginEvent?.stage === "qr_ready" ? loginEvent.attempt_id : null;

  useEffect(() => {
    if (qrAttemptId === null) return;
    const timer = window.setInterval(() => {
      setRemainingSecs((prev) => {
        if (prev <= 1) {
          window.clearInterval(timer);
          return 0;
        }
        return prev - 1;
      });
    }, 1000);
    return () => window.clearInterval(timer);
  }, [qrAttemptId]);

  const resetLogin = useCallback(() => {
    pendingStart.current = null;
    activeAttemptId.current = null;
    setStarting(false);
    setLoginEvent(null);
    setRemainingSecs(0);
  }, []);

  const startLogin = useCallback(async (autoStart = true) => {
    if (pendingStart.current) return;
    resetLogin();
    const events = new Map<number, LoginProgressEvent>();
    pendingStart.current = events;
    setStarting(true);
    setError(null);
    setNotice(null);
    setActiveLoginAutoStart(autoStart);
    try {
      const attemptId = await accountService.startQrLogin(autoStart);
      if (pendingStart.current !== events) return;
      activeAttemptId.current = attemptId;
      applyProgress(events.get(attemptId) ?? { attempt_id: attemptId, stage: "requesting" });
    } catch (err) {
      if (pendingStart.current !== events) return;
      setError(extractErrorMessage(err));
    } finally {
      if (pendingStart.current === events) {
        pendingStart.current = null;
        setStarting(false);
      }
    }
  }, [applyProgress, resetLogin]);

  const cancelLogin = useCallback(async () => {
    resetLogin();
    try {
      await accountService.cancelQrLogin();
    } catch (err) {
      setError(extractErrorMessage(err));
    }
  }, [resetLogin]);

  const checkCert = useCallback(async () => {
    setBusyAction("check");
    setError(null);
    setNotice(null);
    try {
      const next = await accountService.checkCert();
      setOverview(next);
      setNotice("已完成小米账号证书联网核验。");
    } catch (err) {
      setError(extractErrorMessage(err));
    } finally {
      setBusyAction(null);
    }
  }, []);

  const enrollCert = useCallback(async () => {
    setBusyAction("enroll");
    setError(null);
    setNotice(null);
    try {
      const next = await accountService.enrollCert();
      setOverview(next);
      setNotice(
        next.enrolled_now
          ? "已为当前设备签发新互联证书。"
          : "当前设备证书仍在有效期内。",
      );
    } catch (err) {
      setError(extractErrorMessage(err));
    } finally {
      setBusyAction(null);
    }
  }, []);

  const logout = useCallback(async () => {
    resetLogin();
    setBusyAction("logout");
    setError(null);
    setNotice(null);
    try {
      await accountService.logout();
      setNotice("已清除本机登录会话、设备密钥、证书与自启配置。");
      await refreshOverview(true);
      onAccountChangedRef.current?.();
    } catch (err) {
      setError(extractErrorMessage(err));
      await refreshOverview(true);
      onAccountChangedRef.current?.();
    } finally {
      setBusyAction(null);
    }
  }, [refreshOverview, resetLogin]);

  const clearMessages = useCallback(() => {
    setError(null);
    setNotice(null);
  }, []);

  const isLoginInProgress =
    starting ||
    loginEvent?.stage === "requesting" ||
    loginEvent?.stage === "qr_ready" ||
    loginEvent?.stage === "enrolling" ||
    loginEvent?.stage === "starting_daemon";

  return {
    overview,
    loading,
    busyAction,
    autoStartDaemon,
    setAutoStartDaemon,
    activeLoginAutoStart,
    starting,
    loginEvent,
    remainingSecs,
    isLoginInProgress,
    error,
    notice,
    clearMessages,
    refreshOverview,
    startLogin,
    cancelLogin,
    checkCert,
    enrollCert,
    logout,
  };
}
