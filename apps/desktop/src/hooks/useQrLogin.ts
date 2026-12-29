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
  const disposedAttemptId = useRef<number>(0);
  const startSeqRef = useRef<number>(0);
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

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | null = null;

    void accountService
      .onLoginProgress((event) => {
        if (!active) return;

        // Drop stale events emitted by superseded or cancelled login attempts.
        if (event.attempt_id <= disposedAttemptId.current) {
          return;
        }
        if (
          activeAttemptId.current !== null &&
          event.attempt_id < activeAttemptId.current
        ) {
          return;
        }
        activeAttemptId.current = event.attempt_id;

        setLoginEvent(event);
        if (event.stage === "qr_ready") {
          setRemainingSecs(event.qr.expires_in_secs);
          setError(null);
        } else if (event.stage === "completed") {
          disposedAttemptId.current = Math.max(
            disposedAttemptId.current,
            event.attempt_id,
          );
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
          disposedAttemptId.current = Math.max(
            disposedAttemptId.current,
            event.attempt_id,
          );
          activeAttemptId.current = null;
          setRemainingSecs(0);
          setError(event.message);
          void refreshOverview(true);
        } else if (event.stage === "cancelled") {
          disposedAttemptId.current = Math.max(
            disposedAttemptId.current,
            event.attempt_id,
          );
          activeAttemptId.current = null;
          setRemainingSecs(0);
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
  }, [refreshOverview]);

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

  const startLogin = useCallback(async (autoStart = true) => {
    const seq = ++startSeqRef.current;
    setError(null);
    setNotice(null);
    setActiveLoginAutoStart(autoStart);
    if (activeAttemptId.current !== null) {
      disposedAttemptId.current = Math.max(
        disposedAttemptId.current,
        activeAttemptId.current,
      );
      activeAttemptId.current = null;
    }
    try {
      const attemptId = await accountService.startQrLogin(autoStart);
      if (
        seq !== startSeqRef.current ||
        attemptId <= disposedAttemptId.current ||
        (activeAttemptId.current !== null && attemptId < activeAttemptId.current)
      ) {
        return;
      }
      disposedAttemptId.current = Math.max(
        disposedAttemptId.current,
        attemptId - 1,
      );
      activeAttemptId.current = attemptId;
    } catch (err) {
      if (seq !== startSeqRef.current) return;
      setLoginEvent((prev) => (prev?.stage === "qr_ready" ? null : prev));
      setRemainingSecs(0);
      setError(extractErrorMessage(err));
    }
  }, []);

  const cancelLogin = useCallback(async () => {
    startSeqRef.current += 1;
    if (activeAttemptId.current !== null) {
      disposedAttemptId.current = Math.max(
        disposedAttemptId.current,
        activeAttemptId.current,
      );
      activeAttemptId.current = null;
    }
    try {
      await accountService.cancelQrLogin();
      setLoginEvent(null);
      setRemainingSecs(0);
    } catch (err) {
      setError(extractErrorMessage(err));
    }
  }, []);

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
    startSeqRef.current += 1;
    setBusyAction("logout");
    setError(null);
    setNotice(null);
    if (activeAttemptId.current !== null) {
      disposedAttemptId.current = Math.max(
        disposedAttemptId.current,
        activeAttemptId.current,
      );
      activeAttemptId.current = null;
    }
    try {
      await accountService.logout();
      setLoginEvent(null);
      setRemainingSecs(0);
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
  }, [refreshOverview]);

  const clearMessages = useCallback(() => {
    setError(null);
    setNotice(null);
  }, []);

  const isLoginInProgress =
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
