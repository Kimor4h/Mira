import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AppShell } from "@/components/layout/AppShell";
import { ToastStack } from "@/components/motion/ToastStack";
import { useDaemonStatus } from "@/hooks/useDaemonStatus";
import { useDiscovery } from "@/hooks/useDiscovery";
import { useDoctor } from "@/hooks/useDoctor";
import { useQrLogin } from "@/hooks/useQrLogin";
import { useSettings } from "@/hooks/useSettings";
import { useTheme } from "@/hooks/useTheme";
import { useToasts } from "@/hooks/useToasts";
import { hasStaleActiveSharing } from "@/lib/daemonState";
import { AccountPage } from "@/pages/AccountPage";
import { DevicesPage } from "@/pages/DevicesPage";
import { DoctorPage } from "@/pages/DoctorPage";
import { HomePanel, type SharingToggle } from "@/pages/HomePanel";
import { SettingsPage } from "@/pages/SettingsPage";
import { daemonService } from "@/services/daemon";
import {
  describeSyncActivity,
  type NavTab,
  type SyncActivityEventDto,
} from "@/types/mira";

const MOTION_STORAGE_KEY = "mira.desktop.reduced_motion";

export function App() {
  const [activeTab, setActiveTab] = useState<NavTab>("home");
  const [liveActivity, setLiveActivity] =
    useState<SyncActivityEventDto | null>(null);
  const [animateDockPop, setAnimateDockPop] = useState(false);
  const [newlyConnectedKeys, setNewlyConnectedKeys] = useState<Set<string>>(
    () => new Set(),
  );
  const prevConnectedKeys = useRef<Set<string> | null>(null);
  const dockPopTimerRef = useRef<number | null>(null);
  const [reducedMotion, setReducedMotion] = useState<boolean>(() => {
    try {
      return localStorage.getItem(MOTION_STORAGE_KEY) === "1";
    } catch {
      return false;
    }
  });

  const { mode: theme, setMode: setTheme } = useTheme();
  const toasts = useToasts();
  const daemon = useDaemonStatus();
  const discovery = useDiscovery();
  const doctor = useDoctor();

  useEffect(() => {
    document.documentElement.dataset.reducedMotion = reducedMotion ? "true" : "false";
    try {
      localStorage.setItem(MOTION_STORAGE_KEY, reducedMotion ? "1" : "0");
    } catch {
      // Ignore storage access errors.
    }
  }, [reducedMotion]);

  const settings = useSettings({
    daemon: daemon.snapshot,
    ipcUnknown: daemon.ipcUnknown,
    onApplied: daemon.refreshAfterConfig,
    onNotify: toasts.push,
  });

  const handleAccountChanged = useCallback(() => {
    void daemon.refresh();
    void settings.reload();
  }, [daemon.refresh, settings.reload]);

  const account = useQrLogin({ onAccountChanged: handleAccountChanged });
  const sessionSaved = Boolean(account.overview?.session_saved);
  const deviceReady = Boolean(account.overview?.device_ready);
  const { daemonUnknown } = settings;
  const daemonRunning = Boolean(daemon.snapshot?.pid) && !daemonUnknown;
  const [stickyStaleSharing, setStickyStaleSharing] = useState<typeof daemon.snapshot>(null);
  const waitingForConfig = daemon.awaitingConfigStatus;
  const staleFlags = Boolean(
    !waitingForConfig && settings.snapshot && hasStaleActiveSharing(daemon.snapshot, settings.snapshot.config),
  );
  // A config reload alone cannot confirm that the old process stopped sharing.
  const staleSharingActive = staleFlags || Boolean(
    stickyStaleSharing && (daemonUnknown || waitingForConfig || stickyStaleSharing === daemon.snapshot),
  );

  useEffect(() => {
    if (waitingForConfig || daemonUnknown || !daemon.snapshot || !settings.snapshot) return;
    const live = daemon.snapshot;
    setStickyStaleSharing((previous) => staleFlags || previous === live ? live : null);
  }, [waitingForConfig, daemon.snapshot, daemonUnknown, settings.snapshot, staleFlags]);

  // When live daemon IPC recovers, clear stale `unknown` status and resolved shutdown warnings.
  useEffect(() => {
    if (!waitingForConfig && daemon.snapshot && !daemon.ipcUnknown) {
      settings.syncDaemonStatus(daemon.snapshot);
    }
  }, [waitingForConfig, daemon.ipcUnknown, daemon.snapshot, settings.syncDaemonStatus]);

  useEffect(() => {
    return () => {
      if (dockPopTimerRef.current !== null) {
        window.clearTimeout(dockPopTimerRef.current);
        dockPopTimerRef.current = null;
      }
    };
  }, []);

  // Trigger the jelly pop-in ONLY when devices genuinely transition into connected state,
  // never when merely returning to HomePanel from a sub-page.
  useEffect(() => {
    if (!daemon.snapshot) return;
    const currentKeys = new Set(
      daemon.snapshot.devices.map(
        (d) => `${d.name ?? "unnamed"}:${d.device_type}`,
      ),
    );
    const previous = prevConnectedKeys.current;
    prevConnectedKeys.current = currentKeys;

    if (previous === null) {
      // Initial snapshot on startup: render calmly without re-triggering pop.
      return;
    }

    const joined = new Set<string>();
    for (const key of currentKeys) {
      if (!previous.has(key)) joined.add(key);
    }

    if (joined.size === 0) return;

    if (dockPopTimerRef.current !== null) {
      window.clearTimeout(dockPopTimerRef.current);
    }

    const dockJustAppeared = previous.size === 0 && currentKeys.size > 0;
    setAnimateDockPop(dockJustAppeared);
    setNewlyConnectedKeys(joined);

    dockPopTimerRef.current = window.setTimeout(() => {
      dockPopTimerRef.current = null;
      setAnimateDockPop(false);
      setNewlyConnectedKeys(new Set());
    }, 700);
  }, [daemon.snapshot]);

  const knownDevices = useMemo(() => {
    return [
      ...(daemon.snapshot?.devices ?? []),
      ...(discovery.report?.devices ?? []),
      ...(doctor.report?.discovery.devices ?? []),
    ];
  }, [
    daemon.snapshot?.devices,
    discovery.report?.devices,
    doctor.report?.discovery.devices,
  ]);

  const handleSelectTargetDevice = useCallback(
    (name: string) => {
      settings.updateDraft({ name });
      setActiveTab("settings");
      toasts.push(
        "info",
        "已预填目标设备",
        `已将「${name}」填入配置，请在设置页核对后保存。`,
      );
    },
    [settings.updateDraft, toasts.push],
  );

  const handleSwitchMode = useCallback(
    (mode: "auto" | "named") => {
      if (mode === "auto") {
        settings.updateDraft({ name: null });
      } else {
        const suggested =
          settings.draft.name ??
          knownDevices.find((d) => d.name?.trim())?.name?.trim() ??
          "";
        settings.updateDraft({ name: suggested });
      }
      setActiveTab("settings");
    },
    [knownDevices, settings],
  );

  const handleQuickToggleSharing = (kind: SharingToggle, enabled: boolean) => {
    void settings.applySharingPatch({ [kind]: enabled }, sessionSaved);
  };

  const notificationsEnabledRef = useRef(true);
  useEffect(() => {
    notificationsEnabledRef.current =
      settings.snapshot?.notifications_enabled ?? true;
  }, [settings.snapshot?.notifications_enabled]);

  // Clear stale live activity whenever the daemon stops or restarts with a new PID.
  const currentDaemonPid = daemonRunning ? (daemon.snapshot?.pid ?? null) : null;
  const prevDaemonPidRef = useRef<number | null>(currentDaemonPid);
  useEffect(() => {
    if (prevDaemonPidRef.current !== currentDaemonPid) {
      prevDaemonPidRef.current = currentDaemonPid;
      setLiveActivity((prev) =>
        prev && prev.pid === currentDaemonPid && currentDaemonPid !== null
          ? prev
          : null,
      );
    }
  }, [currentDaemonPid]);

  // Sync UI state immediately when user clicks dynamic tray actions or receives sync events.
  useEffect(() => {
    let active = true;
    let unlistenState: (() => void) | null = null;
    let unlistenActivity: (() => void) | null = null;
    let unlistenFeedback: (() => void) | null = null;

    void daemonService
      .onStateChanged(async () => {
        if (!active) return;
        daemon.beginConfigSync();
        const next = await settings.reload({ preserveConnectionDraft: true });
        if (active && next !== null) daemon.refreshAfterConfig();
      })
      .then((fn) => {
        if (active) unlistenState = fn;
        else fn();
      })
      .catch(() => {});

    void daemonService
      .onSyncActivity((activity) => {
        if (!active) return;
        setLiveActivity(activity);
        void daemon.refresh();
        if (
          document.visibilityState === "visible" &&
          notificationsEnabledRef.current
        ) {
          const summary = describeSyncActivity(activity);
          if (summary.notifyInApp) {
            toasts.push(summary.tone, summary.title, summary.detail);
          }
        }
      })
      .then((fn) => {
        if (active) unlistenActivity = fn;
        else fn();
      })
      .catch(() => {});

    void daemonService
      .onTrayFeedback((feedback) => {
        if (!active) return;
        if (feedback.sharing_shutdown_unconfirmed) {
          daemon.beginConfigSync();
          settings.markSharingShutdownUnconfirmed();
        }
        toasts.push(feedback.tone, feedback.title, feedback.detail);
      })
      .then((fn) => {
        if (active) unlistenFeedback = fn;
        else fn();
      })
      .catch(() => {});

    return () => {
      active = false;
      unlistenState?.();
      unlistenActivity?.();
      unlistenFeedback?.();
    };
  }, [
    daemon.beginConfigSync,
    daemon.refresh,
    daemon.refreshAfterConfig,
    settings.markSharingShutdownUnconfirmed,
    settings.reload,
    toasts.push,
  ]);

  const latestActivity = useMemo(() => {
    if (!daemonRunning || currentDaemonPid === null) return null;
    const polled = daemon.snapshot?.activities;
    const fromSnapshot =
      polled && polled.length > 0 ? polled[polled.length - 1] : null;
    const matchedLive =
      liveActivity &&
      (liveActivity.pid === undefined || liveActivity.pid === currentDaemonPid)
        ? liveActivity
        : null;
    if (!fromSnapshot) return matchedLive;
    if (!matchedLive) return fromSnapshot;
    return matchedLive.seq > fromSnapshot.seq ? matchedLive : fromSnapshot;
  }, [currentDaemonPid, daemon.snapshot?.activities, daemonRunning, liveActivity]);

  useEffect(() => {
    if (account.notice) {
      toasts.push("success", "操作完成", account.notice);
    }
  }, [account.notice, toasts.push]);

  useEffect(() => {
    if (account.error) {
      toasts.push("error", "账号操作失败", account.error);
    }
  }, [account.error, toasts.push]);

  useEffect(() => {
    if (daemon.error) {
      toasts.push("error", "后台控制失败", daemon.error);
    }
  }, [daemon.error, toasts.push]);

  return (
    <>
      <AppShell activeTab={activeTab} onBack={() => setActiveTab("home")}>
        {activeTab === "home" && (
          <HomePanel
            daemon={daemon.snapshot}
            daemonUnknown={daemonUnknown}
            daemonBusy={daemon.busyAction}
            sessionSaved={sessionSaved}
            accountLoading={account.loading}
            staleSharingActive={staleSharingActive}
            awaitingConfigStatus={daemon.awaitingConfigStatus}
            invalidTarget={settings.invalidTarget}
            deviceReady={deviceReady}
            config={settings.snapshot?.config ?? settings.draft}
            settingsLoading={settings.loading || settings.snapshot === null}
            sharingAuthorized={Boolean(settings.snapshot?.sharing_authorized)}
            sharingShutdownUnconfirmed={settings.sharingShutdownUnconfirmed}
            savingConfig={settings.saving}
            scanning={discovery.scanning}
            animateDockPop={animateDockPop}
            newlyConnectedKeys={newlyConnectedKeys}
            onStartDaemon={daemon.start}
            onStopDaemon={daemon.stop}
            onRestartDaemon={() => void daemon.restart()}
            onSwitchMode={handleSwitchMode}
            onQuickToggleSharing={handleQuickToggleSharing}
            latestActivity={latestActivity}
            onOpenFilesFolder={() => void settings.openFilesFolder()}
            onScan={() => void discovery.scan(5)}
            onNavigate={setActiveTab}
          />
        )}

        {activeTab === "devices" && (
          <DevicesPage
            daemon={daemon.snapshot}
            daemonUnknown={daemonUnknown}
            discovery={discovery.report}
            scanning={discovery.scanning}
            discoveryError={discovery.error}
            lastScannedAt={discovery.lastScannedAt}
            onScan={() => void discovery.scan(5)}
            onSelectTargetDevice={handleSelectTargetDevice}
          />
        )}

        {activeTab === "account" && (
          <AccountPage
            overview={account.overview}
            loading={account.loading}
            busyAction={account.busyAction}
            autoStartDaemon={account.autoStartDaemon}
            activeLoginAutoStart={account.activeLoginAutoStart}
            onAutoStartDaemonChange={account.setAutoStartDaemon}
            starting={account.starting}
            loginEvent={account.loginEvent}
            remainingSecs={account.remainingSecs}
            isLoginInProgress={account.isLoginInProgress}
            daemonRunning={daemonRunning}
            daemonUnknown={daemonUnknown || daemon.loading}
            daemonBusy={daemon.busyAction}
            onStopDaemon={daemon.stop}
            error={account.error}
            notice={account.notice}
            onStartLogin={(autoStart) => void account.startLogin(autoStart)}
            onCancelLogin={() => void account.cancelLogin()}
            onCheckCert={() => void account.checkCert()}
            onEnrollCert={() => void account.enrollCert()}
            onLogout={() => void account.logout()}
          />
        )}

        {activeTab === "settings" && (
          <SettingsPage
            snapshot={settings.snapshot}
            draft={settings.draft}
            daemon={daemon.snapshot}
            daemonUnknown={daemonUnknown}
            hasUnsavedTargetChange={settings.hasUnsavedTargetChange}
            invalidTarget={settings.invalidTarget}
            staleSharingActive={staleSharingActive}
            awaitingConfigStatus={daemon.awaitingConfigStatus}
            sessionSaved={sessionSaved}
            loading={settings.loading}
            saving={settings.saving}
            pickingFolder={settings.pickingFolder}
            togglingAutostart={settings.togglingAutostart}
            error={settings.error}
            knownDevices={knownDevices}
            theme={theme}
            reducedMotion={reducedMotion}
            onThemeChange={setTheme}
            onToggleReducedMotion={() => setReducedMotion((prev) => !prev)}
            onUpdateDraft={settings.updateDraft}
            onResetDraft={settings.resetDraft}
            onSave={settings.save}
            onApplySharingPatch={(patch) =>
              void settings.applySharingPatch(patch, sessionSaved)
            }
            onNotify={toasts.push}
            onToggleAutostart={(enabled) => void settings.toggleAutostart(enabled)}
            onToggleMinimizeToTray={(enabled) =>
              void settings.toggleMinimizeToTray(enabled)
            }
            onToggleNotifications={(enabled) =>
              void settings.toggleNotifications(enabled)
            }
            onOpenFilesFolder={() => void settings.openFilesFolder()}
            onPickFilesFolder={() => void settings.pickFilesFolder(sessionSaved)}
          />
        )}

        {activeTab === "doctor" && (
          <DoctorPage
            report={doctor.report}
            running={doctor.running}
            error={doctor.error}
            lastRunAt={doctor.lastRunAt}
            onRun={() => void doctor.run(5)}
          />
        )}
      </AppShell>

      <ToastStack items={toasts.items} onDismiss={toasts.dismiss} />
    </>
  );
}
