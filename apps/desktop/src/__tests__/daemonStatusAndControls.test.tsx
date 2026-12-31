import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { App } from "@/App";
import { DevicesPage } from "@/pages/DevicesPage";
import { HomePanel } from "@/pages/HomePanel";
import type {
  AccountOverviewDto,
  ConfigDto,
  DaemonSnapshot,
  SettingsSnapshotDto,
  SyncActivityEventDto,
  TrayFeedbackDto,
} from "@/types/mira";

const mockDaemonService = vi.hoisted(() => ({
  status: vi.fn<() => Promise<DaemonSnapshot>>(),
  start: vi.fn<() => Promise<DaemonSnapshot>>(),
  stop: vi.fn<() => Promise<DaemonSnapshot>>(),
  restart: vi.fn<() => Promise<DaemonSnapshot>>(),
  onStateChanged: vi.fn<(handler: () => void) => Promise<() => void>>(),
  onSyncActivity:
    vi.fn<(handler: (event: SyncActivityEventDto) => void) => Promise<() => void>>(),
  onTrayFeedback:
    vi.fn<(handler: (event: TrayFeedbackDto) => void) => Promise<() => void>>(),
}));

const mockConfigService = vi.hoisted(() => ({
  load: vi.fn<() => Promise<SettingsSnapshotDto>>(),
  save: vi.fn(),
  setAutostart: vi.fn(),
  setMinimizeToTray: vi.fn(),
  setNotificationsEnabled: vi.fn(),
  openFilesFolder: vi.fn(),
  pickDirectory: vi.fn(),
}));

const mockAccountService = vi.hoisted(() => ({
  overview: vi.fn<() => Promise<AccountOverviewDto>>(),
  checkCert: vi.fn(),
  enrollCert: vi.fn(),
  startQrLogin: vi.fn(),
  cancelQrLogin: vi.fn(),
  logout: vi.fn(),
  onLoginProgress: vi.fn(),
}));

vi.mock("@/services/bridge", () => ({
  isTauriRuntime: () => true,
  extractErrorMessage: (err: unknown) =>
    err instanceof Error ? err.message : String(err),
  invokeCommand: vi.fn(),
}));

vi.mock("@/services/daemon", () => ({
  daemonService: mockDaemonService,
}));

vi.mock("@/services/config", () => ({
  configService: mockConfigService,
}));

vi.mock("@/services/account", () => ({
  accountService: mockAccountService,
}));

vi.mock("@/services/discovery", () => ({
  discoveryService: {
    discover: vi.fn(),
  },
}));

vi.mock("@/services/doctor", () => ({
  doctorService: {
    run: vi.fn(),
  },
}));

vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    minimize: vi.fn(),
    close: vi.fn(),
    startDragging: vi.fn(),
  }),
}));

const BASE_CONFIG: ConfigDto = {
  name: null,
  idle_timeout: 120,
  clipboard: false,
  long_text: false,
  images: false,
  files: null,
};

function makeDaemon(overrides: Partial<DaemonSnapshot> = {}): DaemonSnapshot {
  return {
    pid: 42,
    state: "connected",
    connected_devices: 1,
    devices: [{ name: "Redmi K40 Gaming", device_type: 1 }],
    sharing_pending: false,
    clipboard: false,
    long_text: false,
    images: false,
    files: false,
    daemon_exe_found: true,
    configured_name: null,
    activities: [],
    ...overrides,
  };
}

function makeSettings(
  overrides: Partial<SettingsSnapshotDto> = {},
): SettingsSnapshotDto {
  return {
    config: BASE_CONFIG,
    config_revision: "rev-1",
    config_path: "/tmp/config.toml",
    sharing_authorized: false,
    autostart_enabled: false,
    autostart_supported: true,
    daemon_running: false,
    daemon_state: "stopped",
    minimize_to_tray: false,
    notifications_enabled: true,
    tray_available: true,
    ...overrides,
  };
}

async function flushMicrotasks() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
  });
}

describe("daemon status recovery and stop controls", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    Object.defineProperty(window, "matchMedia", {
      writable: true,
      value: vi.fn().mockImplementation(() => ({
        matches: false,
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
      })),
    });
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      get: () => "visible",
    });

    mockAccountService.overview.mockResolvedValue({
      session_saved: true,
      account_checked: true,
      device_ready: true,
      enrolled_now: false,
      valid_until_unix: 1_900_000_000,
    });
    mockAccountService.onLoginProgress.mockResolvedValue(() => {});
    mockDaemonService.onStateChanged.mockResolvedValue(() => {});
    mockDaemonService.onSyncActivity.mockResolvedValue(() => {});
    mockDaemonService.onTrayFeedback.mockResolvedValue(() => {});
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
  });

  it("P2-1: clears stale unknown status after IPC poll recovers and stops running daemon on toggle", async () => {
    // Initial load: both settings probe and daemon IPC fail -> unknown state.
    mockConfigService.load.mockResolvedValue(
      makeSettings({ daemon_running: false, daemon_state: "unknown" }),
    );
    mockDaemonService.status
      .mockRejectedValueOnce(new Error("IPC 超时"))
      .mockResolvedValue(makeDaemon({ pid: 42, state: "connected" }));
    mockDaemonService.stop.mockResolvedValue(
      makeDaemon({
        pid: null,
        state: "stopped",
        connected_devices: 0,
        devices: [],
      }),
    );

    render(<App />);
    await flushMicrotasks();

    const daemonSwitch = screen.getByRole("switch", {
      name: "开关 Mira 后台服务",
    }) as HTMLButtonElement;
    expect(daemonSwitch.getAttribute("aria-checked")).toBe("false");
    expect(screen.getByText(/无法查询后台运行状态/)).toBeTruthy();

    // Advance 2s polling interval: IPC recovers with running PID 42.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    await flushMicrotasks();

    expect(screen.queryByText(/无法查询后台运行状态/)).toBeNull();
    expect(daemonSwitch.getAttribute("aria-checked")).toBe("true");
    expect(daemonSwitch.disabled).toBe(false);

    // Clicking the switch MUST stop the running daemon instead of calling start.
    fireEvent.click(daemonSwitch);
    await flushMicrotasks();

    expect(mockDaemonService.stop).toHaveBeenCalledTimes(1);
    expect(mockDaemonService.start).not.toHaveBeenCalled();
    expect(daemonSwitch.getAttribute("aria-checked")).toBe("false");
  });

  it("P2-1: clears stale sharingShutdownUnconfirmed once live poll confirms stop or updated config", async () => {
    const activeConfig: ConfigDto = {
      ...BASE_CONFIG,
      clipboard: true,
    };
    mockConfigService.load.mockResolvedValue(
      makeSettings({
        config: activeConfig,
        config_revision: "rev-active",
        sharing_authorized: true,
        daemon_running: true,
        daemon_state: "running",
      }),
    );
    mockDaemonService.status
      // Initial poll: running with clipboard=true
      .mockResolvedValueOnce(
        makeDaemon({
          pid: 42,
          clipboard: true,
        }),
      )
      // Immediate post-save refresh: IPC fails so shutdown stays unconfirmed
      .mockRejectedValueOnce(new Error("IPC 暂时不可用"))
      // Next poll: IPC recovers, confirming daemon is running with clipboard=false
      .mockResolvedValue(
        makeDaemon({
          pid: 99,
          clipboard: false,
          long_text: false,
          images: false,
          files: false,
        }),
      );

    mockConfigService.save.mockResolvedValue({
      settings: makeSettings({
        config: { ...activeConfig, clipboard: false },
        config_revision: "rev-off",
        sharing_authorized: false,
        daemon_running: false,
        daemon_state: "unknown",
      }),
      daemon_restarted: false,
      sharing_shutdown_unconfirmed: true,
      warning: "无法确认旧后台已停止共享",
    });

    render(<App />);
    await flushMicrotasks();

    // Toggle clipboard off on HomePanel.
    fireEvent.click(screen.getByRole("button", { name: "剪贴板" }));
    await flushMicrotasks();

    expect(
      screen.getByText(
        "无法确认旧后台已停止共享，请手动停止后台或排查控制通道。",
      ),
    ).toBeTruthy();

    // Advance 2s poll: IPC recovers and confirms daemon is running with clipboard=false.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    await flushMicrotasks();

    expect(
      screen.queryByText(
        "无法确认旧后台已停止共享，请手动停止后台或排查控制通道。",
      ),
    ).toBeNull();
    expect(screen.queryByText(/后台仍在沿用旧共享配置/)).toBeNull();
  });

  it("P2-1: keeps privacy warning if IPC recovers with old sharing still active, then clears once user stops daemon", async () => {
    const activeConfig: ConfigDto = {
      ...BASE_CONFIG,
      clipboard: true,
    };
    mockConfigService.load.mockResolvedValue(
      makeSettings({
        config: activeConfig,
        config_revision: "rev-active",
        sharing_authorized: true,
        daemon_running: true,
        daemon_state: "running",
      }),
    );
    mockDaemonService.status
      .mockResolvedValueOnce(
        makeDaemon({
          pid: 42,
          clipboard: true,
        }),
      )
      .mockRejectedValueOnce(new Error("IPC 超时"))
      // IPC recovers, but the old daemon is STILL running with clipboard=true!
      .mockResolvedValue(
        makeDaemon({
          pid: 42,
          clipboard: true,
          daemon_exe_found: false,
        }),
      );
    mockDaemonService.stop.mockResolvedValue(
      makeDaemon({
        pid: null,
        state: "stopped",
        connected_devices: 0,
        devices: [],
        clipboard: false,
        daemon_exe_found: false,
      }),
    );

    mockConfigService.save.mockResolvedValue({
      settings: makeSettings({
        config: { ...activeConfig, clipboard: false },
        config_revision: "rev-off",
        sharing_authorized: false,
        daemon_running: false,
        daemon_state: "unknown",
      }),
      daemon_restarted: false,
      sharing_shutdown_unconfirmed: true,
      warning: "无法确认旧后台已停止共享",
    });

    render(<App />);
    await flushMicrotasks();

    fireEvent.click(screen.getByRole("button", { name: "剪贴板" }));
    await flushMicrotasks();

    // Advance 2s poll: IPC recovers, old daemon is still sharing (and companion exe missing).
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    await flushMicrotasks();

    // Warning MUST remain visible, yet the user MUST be able to toggle stop via IPC.
    expect(
      screen.getByText(
        "无法确认旧后台已停止共享，请手动停止后台或排查控制通道。",
      ),
    ).toBeTruthy();
    const daemonSwitch = screen.getByRole("switch", {
      name: "开关 Mira 后台服务",
    }) as HTMLButtonElement;
    expect(daemonSwitch.getAttribute("aria-checked")).toBe("true");
    expect(daemonSwitch.disabled).toBe(false);

    fireEvent.click(daemonSwitch);
    await flushMicrotasks();

    expect(mockDaemonService.stop).toHaveBeenCalledTimes(1);
    expect(
      screen.queryByText(
        "无法确认旧后台已停止共享，请手动停止后台或排查控制通道。",
      ),
    ).toBeNull();
    expect(screen.queryByText(/后台仍在沿用旧共享配置/)).toBeNull();
  });

  it("P2-2: allows stopping a running daemon even when companion executable is missing, while disabling restart", () => {
    const onToggleDaemon = vi.fn();
    const onRestartDaemon = vi.fn();

    render(
      <HomePanel
        daemon={makeDaemon({
          pid: 42,
          state: "connected",
          daemon_exe_found: false,
        })}
        daemonUnknown={false}
        daemonBusy={null}
        sessionSaved={true}
        deviceReady={true}
        config={BASE_CONFIG}
        sharingAuthorized={false}
        sharingShutdownUnconfirmed={false}
        savingConfig={false}
        scanning={false}
        animateDockPop={false}
        newlyConnectedKeys={new Set()}
        onToggleDaemon={onToggleDaemon}
        onRestartDaemon={onRestartDaemon}
        onSwitchMode={vi.fn()}
        onQuickToggleSharing={vi.fn()}
        onScan={vi.fn()}
        onNavigate={vi.fn()}
      />,
    );

    const daemonSwitch = screen.getByRole("switch", {
      name: "开关 Mira 后台服务",
    }) as HTMLButtonElement;
    const restartBtn = screen.getByRole("button", {
      name: "重启后台",
    }) as HTMLButtonElement;

    expect(daemonSwitch.getAttribute("aria-checked")).toBe("true");
    expect(daemonSwitch.disabled).toBe(false);
    expect(restartBtn.disabled).toBe(true);

    fireEvent.click(daemonSwitch);
    expect(onToggleDaemon).toHaveBeenCalledTimes(1);
    expect(onToggleDaemon).toHaveBeenCalledWith(false);
  });

  it("P2-2: still disables starting a stopped daemon when companion executable is missing", () => {
    const onToggleDaemon = vi.fn();

    render(
      <HomePanel
        daemon={makeDaemon({
          pid: null,
          state: "stopped",
          connected_devices: 0,
          devices: [],
          daemon_exe_found: false,
        })}
        daemonUnknown={false}
        daemonBusy={null}
        sessionSaved={true}
        deviceReady={true}
        config={BASE_CONFIG}
        sharingAuthorized={false}
        sharingShutdownUnconfirmed={false}
        savingConfig={false}
        scanning={false}
        animateDockPop={false}
        newlyConnectedKeys={new Set()}
        onToggleDaemon={onToggleDaemon}
        onRestartDaemon={vi.fn()}
        onSwitchMode={vi.fn()}
        onQuickToggleSharing={vi.fn()}
        onScan={vi.fn()}
        onNavigate={vi.fn()}
      />,
    );

    const daemonSwitch = screen.getByRole("switch", {
      name: "开关 Mira 后台服务",
    }) as HTMLButtonElement;

    expect(daemonSwitch.getAttribute("aria-checked")).toBe("false");
    expect(daemonSwitch.disabled).toBe(true);

    fireEvent.click(daemonSwitch);
    expect(onToggleDaemon).not.toHaveBeenCalled();
  });

  it("P2: stop spanning 2s poll boundary applies stopped state immediately on success", async () => {
    const running = makeDaemon({ pid: 42, state: "connected" });
    const stopped = makeDaemon({
      pid: null,
      state: "stopped",
      connected_devices: 0,
      devices: [],
    });

    mockConfigService.load.mockResolvedValue(
      makeSettings({ daemon_running: true, daemon_state: "running" }),
    );
    mockDaemonService.status.mockResolvedValue(running);

    let resolveStop!: (value: DaemonSnapshot) => void;
    mockDaemonService.stop.mockImplementation(
      () =>
        new Promise<DaemonSnapshot>((resolve) => {
          resolveStop = resolve;
        }),
    );

    render(<App />);
    await flushMicrotasks();

    const daemonSwitch = screen.getByRole("switch", {
      name: "开关 Mira 后台服务",
    }) as HTMLButtonElement;
    expect(daemonSwitch.getAttribute("aria-checked")).toBe("true");
    expect(mockDaemonService.status).toHaveBeenCalledTimes(1);

    // t = 1900ms: user clicks stop.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1900);
    });
    fireEvent.click(daemonSwitch);
    await flushMicrotasks();
    expect(daemonSwitch.disabled).toBe(true);

    // t = 2000ms: periodic poll timer fires while stop is still running.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(100);
    });
    await flushMicrotasks();
    // Polling is paused while the user control action is in flight.
    expect(mockDaemonService.status).toHaveBeenCalledTimes(1);

    // t = 2100ms: stop resolves with stopped snapshot.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(100);
      resolveStop(stopped);
    });
    await flushMicrotasks();

    expect(mockDaemonService.stop).toHaveBeenCalledTimes(1);
    expect(daemonSwitch.getAttribute("aria-checked")).toBe("false");
    expect(daemonSwitch.disabled).toBe(false);
  });

  it("P2: stop spanning 2s poll boundary preserves failure error and reconciles state", async () => {
    const running = makeDaemon({ pid: 42, state: "connected" });

    mockConfigService.load.mockResolvedValue(
      makeSettings({ daemon_running: true, daemon_state: "running" }),
    );
    mockDaemonService.status.mockResolvedValue(running);

    let rejectStop!: (err: Error) => void;
    mockDaemonService.stop.mockImplementation(
      () =>
        new Promise<DaemonSnapshot>((_, reject) => {
          rejectStop = reject;
        }),
    );

    render(<App />);
    await flushMicrotasks();

    const daemonSwitch = screen.getByRole("switch", {
      name: "开关 Mira 后台服务",
    }) as HTMLButtonElement;

    // t = 1900ms: user clicks stop.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1900);
    });
    fireEvent.click(daemonSwitch);
    await flushMicrotasks();

    // t = 2000ms: poll timer ticks during stop.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(100);
    });
    await flushMicrotasks();

    // t = 2100ms: stop fails with explicit error.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(100);
      rejectStop(new Error("停止后台超时"));
    });
    await flushMicrotasks();

    // Error must NOT be dropped even though a poll tick occurred during the action,
    // and the deferred silent poll reconciles status without erasing the error.
    expect(screen.getByText("后台控制失败")).toBeTruthy();
    expect(screen.getByText("停止后台超时")).toBeTruthy();
    expect(mockDaemonService.status).toHaveBeenCalledTimes(2);
    expect(daemonSwitch.getAttribute("aria-checked")).toBe("true");
    expect(daemonSwitch.disabled).toBe(false);
  });

  it("P2: start spanning 2s poll boundary applies running state on success and preserves error on failure", async () => {
    const stopped = makeDaemon({
      pid: null,
      state: "stopped",
      connected_devices: 0,
      devices: [],
    });
    const started = makeDaemon({ pid: 77, state: "searching", connected_devices: 0, devices: [] });

    mockConfigService.load.mockResolvedValue(
      makeSettings({ daemon_running: false, daemon_state: "stopped" }),
    );
    mockDaemonService.status.mockResolvedValue(stopped);

    let rejectStart!: (err: Error) => void;
    let resolveStart!: (value: DaemonSnapshot) => void;
    mockDaemonService.start
      .mockImplementationOnce(
        () =>
          new Promise<DaemonSnapshot>((_, reject) => {
            rejectStart = reject;
          }),
      )
      .mockImplementationOnce(
        () =>
          new Promise<DaemonSnapshot>((resolve) => {
            resolveStart = resolve;
          }),
      );

    render(<App />);
    await flushMicrotasks();

    const daemonSwitch = screen.getByRole("switch", {
      name: "开关 Mira 后台服务",
    }) as HTMLButtonElement;
    expect(daemonSwitch.getAttribute("aria-checked")).toBe("false");

    // Attempt 1 (failure across 2s poll boundary)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1900);
    });
    fireEvent.click(daemonSwitch);
    await flushMicrotasks();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(200);
      rejectStart(new Error("后台启动被占用"));
    });
    await flushMicrotasks();

    expect(screen.getByText("后台启动被占用")).toBeTruthy();
    expect(daemonSwitch.getAttribute("aria-checked")).toBe("false");

    // Attempt 2 (success across next 2s poll boundary)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1800);
    });
    fireEvent.click(daemonSwitch);
    await flushMicrotasks();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(200);
      resolveStart(started);
    });
    await flushMicrotasks();

    expect(daemonSwitch.getAttribute("aria-checked")).toBe("true");
    expect(daemonSwitch.disabled).toBe(false);
  });

  it("P2: restart spanning 2s poll boundary applies refreshed state on success and preserves error on failure", async () => {
    const initial = makeDaemon({
      pid: 42,
      state: "searching",
      connected_devices: 0,
      devices: [],
    });
    const restarted = makeDaemon({
      pid: 99,
      state: "connected",
      connected_devices: 2,
      devices: [
        { name: "Redmi K40 Gaming", device_type: 1 },
        { name: "Xiaomi Pad 6S Pro", device_type: 2 },
      ],
    });

    mockConfigService.load.mockResolvedValue(
      makeSettings({ daemon_running: true, daemon_state: "running" }),
    );
    mockDaemonService.status.mockResolvedValue(initial);

    let resolveRestart!: (value: DaemonSnapshot) => void;
    let rejectRestart!: (err: Error) => void;
    mockDaemonService.restart
      .mockImplementationOnce(
        () =>
          new Promise<DaemonSnapshot>((resolve) => {
            resolveRestart = resolve;
          }),
      )
      .mockImplementationOnce(
        () =>
          new Promise<DaemonSnapshot>((_, reject) => {
            rejectRestart = reject;
          }),
      );

    render(<App />);
    await flushMicrotasks();

    const restartBtn = screen.getByRole("button", {
      name: "重启后台",
    }) as HTMLButtonElement;

    // Restart 1: succeeds across 2s poll boundary -> updates connected count to 2.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1900);
    });
    fireEvent.click(restartBtn);
    await flushMicrotasks();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(200);
      resolveRestart(restarted);
    });
    await flushMicrotasks();

    expect(screen.getByText(/已连接 · 2 台在线/)).toBeTruthy();

    // Restart 2: fails across 2s poll boundary -> preserves error message.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1800);
    });
    fireEvent.click(restartBtn);
    await flushMicrotasks();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(200);
      rejectRestart(new Error("重启后台失败：端口忙"));
    });
    await flushMicrotasks();

    expect(screen.getByText("重启后台失败：端口忙")).toBeTruthy();
  });

  it("P2: late poll started before stop cannot overwrite stopped state or mark ipc unknown", async () => {
    const running = makeDaemon({ pid: 42, state: "connected" });
    const stopped = makeDaemon({
      pid: null,
      state: "stopped",
      connected_devices: 0,
      devices: [],
    });

    mockConfigService.load.mockResolvedValue(
      makeSettings({ daemon_running: true, daemon_state: "running" }),
    );

    let resolveSlowPoll!: (value: DaemonSnapshot) => void;
    let rejectSlowPoll!: (err: Error) => void;
    mockDaemonService.status
      .mockResolvedValueOnce(running)
      .mockImplementationOnce(
        () =>
          new Promise<DaemonSnapshot>((resolve) => {
            resolveSlowPoll = resolve;
          }),
      )
      .mockImplementationOnce(
        () =>
          new Promise<DaemonSnapshot>((_, reject) => {
            rejectSlowPoll = reject;
          }),
      );

    mockDaemonService.stop.mockResolvedValue(stopped);
    mockDaemonService.start.mockResolvedValue(running);

    render(<App />);
    await flushMicrotasks();

    const daemonSwitch = screen.getByRole("switch", {
      name: "开关 Mira 后台服务",
    }) as HTMLButtonElement;
    expect(daemonSwitch.getAttribute("aria-checked")).toBe("true");

    // t = 2000ms: slow poll starts before user clicks stop.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    await flushMicrotasks();
    expect(mockDaemonService.status).toHaveBeenCalledTimes(2);

    // User clicks stop while the slow poll is still pending; stop finishes first.
    fireEvent.click(daemonSwitch);
    await flushMicrotasks();
    expect(daemonSwitch.getAttribute("aria-checked")).toBe("false");

    // Late poll finally resolves with stale running PID=42 -> MUST be ignored.
    await act(async () => {
      resolveSlowPoll(running);
    });
    await flushMicrotasks();
    expect(daemonSwitch.getAttribute("aria-checked")).toBe("false");

    // Second check: slow poll rejects after a newer start succeeds -> MUST NOT mark ipcUnknown.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    await flushMicrotasks();
    expect(mockDaemonService.status).toHaveBeenCalledTimes(3);

    fireEvent.click(daemonSwitch);
    await flushMicrotasks();
    expect(daemonSwitch.getAttribute("aria-checked")).toBe("true");

    await act(async () => {
      rejectSlowPoll(new Error("旧轮询超时"));
    });
    await flushMicrotasks();

    expect(screen.queryByText(/无法查询后台运行状态/)).toBeNull();
    expect(daemonSwitch.getAttribute("aria-checked")).toBe("true");
  });

  const sharingConfig = {
    ...BASE_CONFIG,
    clipboard: true,
    long_text: true,
    images: true,
  };
  const sharingTiles = [
    { label: "剪贴板", key: "clipboard" },
    { label: "长文本", key: "long_text" },
    { label: "图片同步", key: "images" },
  ] as const;

  function sharingTile(label: string) {
    const tile = screen.getByRole<HTMLButtonElement>("button", {
      name: new RegExp(label),
    });
    const active = tile.getAttribute("aria-pressed") === "true";
    return { tile, active, disabled: tile.disabled };
  }

  async function renderSharing(
    daemon: DaemonSnapshot | null,
    authorized = true,
  ) {
    const settings = makeSettings({
      config: sharingConfig,
      sharing_authorized: authorized,
      daemon_running: Boolean(daemon?.pid),
      daemon_state:
        daemon === null ? "unknown" : daemon.pid ? "running" : "stopped",
    });
    mockConfigService.load.mockResolvedValue(settings);
    if (daemon) {
      mockDaemonService.status.mockResolvedValue(daemon);
    } else {
      mockDaemonService.status.mockRejectedValue(new Error("IPC 超时"));
    }
    mockConfigService.save.mockImplementation(async ({ config, mode }) => ({
      settings: {
        ...settings,
        config,
        sharing_authorized: mode !== "save_only",
      },
      daemon_restarted: Boolean(daemon?.pid),
      sharing_shutdown_unconfirmed: false,
      warning: null,
    }));
    render(<App />);
    await flushMicrotasks();
  }

  it.each(sharingTiles)(
    "shows $label as pending and lets the user turn it off while waiting for credentials",
    async ({ label, key }) => {
      await renderSharing(
        makeDaemon({
          state: "waiting_credentials",
          connected_devices: 0,
          devices: [],
        }),
      );
      const { tile, active, disabled } = sharingTile(label);
      expect(active).toBe(true);
      expect(disabled).toBe(false);
      expect(tile.textContent).toContain("待生效");
      fireEvent.click(tile);
      await flushMicrotasks();
      expect(screen.queryByRole("dialog")).toBeNull();
      expect(mockConfigService.save).toHaveBeenCalledExactlyOnceWith({
        config:
          key === "clipboard" ? BASE_CONFIG : { ...sharingConfig, [key]: false },
        expected_revision: "rev-1",
        mode: key === "clipboard" ? "save_only" : "shrink_consent",
        restart_daemon: true,
      });
    },
  );

  it("marks only the authorized scopes still waiting for activation", async () => {
    await renderSharing(makeDaemon({ clipboard: true, images: true }));
    expect(sharingTile("剪贴板").tile.textContent).not.toContain("待生效");
    expect(sharingTile("长文本").tile.textContent).toContain("待生效");
    expect(sharingTile("图片同步").tile.textContent).not.toContain("待生效");
  });

  it("shows authorized settings while stopped and removes only the selected scope", async () => {
    await renderSharing(
      makeDaemon({
        pid: null,
        state: "stopped",
        connected_devices: 0,
        devices: [],
      }),
    );
    for (const { label } of sharingTiles) {
      expect(sharingTile(label).active).toBe(true);
      expect(sharingTile(label).tile.textContent).not.toContain("待生效");
    }
    fireEvent.click(screen.getByRole("button", { name: /长文本/ }));
    await flushMicrotasks();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(mockConfigService.save).toHaveBeenCalledWith(
      expect.objectContaining({
        config: { ...sharingConfig, long_text: false },
        mode: "shrink_consent",
      }),
    );
  });

  it("authorizes and enables sharing directly on click without a confirmation modal", async () => {
    await renderSharing(makeDaemon({ sharing_pending: true }), false);
    fireEvent.click(screen.getByRole("button", { name: /图片同步/ }));
    await flushMicrotasks();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(mockConfigService.save).toHaveBeenCalledExactlyOnceWith({
      config: sharingConfig,
      expected_revision: "rev-1",
      mode: "explicit_consent",
      restart_daemon: true,
    });
  });

  it("applies clipboard and sub-feature switches immediately in SettingsPage without clicking save", async () => {
    mockConfigService.load.mockResolvedValue(
      makeSettings({
        config: BASE_CONFIG,
        config_revision: "rev-settings",
        sharing_authorized: false,
        daemon_running: true,
        daemon_state: "running",
      }),
    );
    mockDaemonService.status.mockResolvedValue(makeDaemon({ pid: 42 }));
    mockConfigService.save
      .mockResolvedValueOnce({
        settings: makeSettings({
          config: { ...BASE_CONFIG, clipboard: true, long_text: true },
          config_revision: "rev-settings-2",
          sharing_authorized: true,
          daemon_running: true,
          daemon_state: "running",
        }),
        daemon_restarted: true,
        sharing_shutdown_unconfirmed: false,
        warning: null,
      })
      .mockResolvedValueOnce({
        settings: makeSettings({
          config: { ...BASE_CONFIG, clipboard: true, long_text: false },
          config_revision: "rev-settings-3",
          sharing_authorized: true,
          daemon_running: true,
          daemon_state: "running",
        }),
        daemon_restarted: true,
        sharing_shutdown_unconfirmed: false,
        warning: null,
      });

    render(<App />);
    await flushMicrotasks();

    fireEvent.click(screen.getByRole("button", { name: /更多设置/ }));
    await flushMicrotasks();

    // Turning on long_text directly enables clipboard + long_text immediately with no save bar or dialog.
    fireEvent.click(
      screen.getByRole("switch", { name: "启用实验性长文本同步" }),
    );
    await flushMicrotasks();

    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.queryByRole("button", { name: "保存" })).toBeNull();
    expect(mockConfigService.save).toHaveBeenNthCalledWith(1, {
      config: { ...BASE_CONFIG, clipboard: true, long_text: true },
      expected_revision: "rev-settings",
      mode: "explicit_consent",
      restart_daemon: true,
    });

    // Turning off long_text narrows authorized scope immediately via shrink_consent.
    fireEvent.click(
      screen.getByRole("switch", { name: "启用实验性长文本同步" }),
    );
    await flushMicrotasks();

    expect(mockConfigService.save).toHaveBeenNthCalledWith(2, {
      config: { ...BASE_CONFIG, clipboard: true, long_text: false },
      expected_revision: "rev-settings-2",
      mode: "shrink_consent",
      restart_daemon: true,
    });
  });

  it("applies picked files folder and folder clear immediately in SettingsPage", async () => {
    mockConfigService.load.mockResolvedValue(
      makeSettings({
        config: BASE_CONFIG,
        config_revision: "rev-files-1",
        sharing_authorized: false,
        daemon_running: true,
        daemon_state: "running",
      }),
    );
    mockDaemonService.status.mockResolvedValue(makeDaemon({ pid: 42 }));
    mockConfigService.pickDirectory.mockResolvedValue("D:\\MiraShare");
    mockConfigService.save
      .mockResolvedValueOnce({
        settings: makeSettings({
          config: { ...BASE_CONFIG, clipboard: true, files: "D:\\MiraShare" },
          config_revision: "rev-files-2",
          sharing_authorized: true,
          daemon_running: true,
          daemon_state: "running",
        }),
        daemon_restarted: true,
        sharing_shutdown_unconfirmed: false,
        warning: null,
      })
      .mockResolvedValueOnce({
        settings: makeSettings({
          config: { ...BASE_CONFIG, clipboard: true, files: null },
          config_revision: "rev-files-3",
          sharing_authorized: true,
          daemon_running: true,
          daemon_state: "running",
        }),
        daemon_restarted: true,
        sharing_shutdown_unconfirmed: false,
        warning: null,
      });

    render(<App />);
    await flushMicrotasks();

    fireEvent.click(screen.getByRole("button", { name: /更多设置/ }));
    await flushMicrotasks();

    fireEvent.click(screen.getByRole("button", { name: "选目录" }));
    await flushMicrotasks();

    expect(mockConfigService.save).toHaveBeenNthCalledWith(1, {
      config: { ...BASE_CONFIG, clipboard: true, files: "D:\\MiraShare" },
      expected_revision: "rev-files-1",
      mode: "explicit_consent",
      restart_daemon: true,
    });

    fireEvent.click(screen.getByRole("button", { name: "关闭文件共享" }));
    await flushMicrotasks();

    expect(mockConfigService.save).toHaveBeenNthCalledWith(2, {
      config: { ...BASE_CONFIG, clipboard: true, files: null },
      expected_revision: "rev-files-2",
      mode: "shrink_consent",
      restart_daemon: true,
    });
  });

  it("warns when IPC is unknown and only allows disabling a visibly active tile", async () => {
    await renderSharing(null);
    expect(screen.getByText(/无法查询后台运行状态/)).toBeTruthy();
    const { tile, active, disabled } = sharingTile("剪贴板");
    fireEvent.click(tile);
    await flushMicrotasks();
    if (disabled) {
      expect(mockConfigService.save).not.toHaveBeenCalled();
    } else {
      expect(active).toBe(true);
      expect(mockConfigService.save).toHaveBeenCalledWith(
        expect.objectContaining({
          config: BASE_CONFIG,
          mode: "save_only",
        }),
      );
    }
  });

  it("quick-toggling a stale active sharing tile disables it via save_only instead of opening consent modal", async () => {
    // Disk config already has clipboard=false, but live daemon still reports clipboard=true.
    mockConfigService.load.mockResolvedValue(
      makeSettings({
        config: { ...BASE_CONFIG, clipboard: false },
        config_revision: "rev-disk-off",
        sharing_authorized: false,
        daemon_running: true,
        daemon_state: "running",
      }),
    );
    mockDaemonService.status.mockResolvedValue(
      makeDaemon({
        pid: 42,
        clipboard: true,
      }),
    );
    mockConfigService.save.mockResolvedValue({
      settings: makeSettings({
        config: { ...BASE_CONFIG, clipboard: false },
        config_revision: "rev-disk-off",
        sharing_authorized: false,
        daemon_running: true,
        daemon_state: "running",
      }),
      daemon_restarted: true,
      sharing_shutdown_unconfirmed: false,
      warning: null,
    });

    render(<App />);
    await flushMicrotasks();

    const { tile, active } = sharingTile("剪贴板");
    expect(active).toBe(true);
    fireEvent.click(tile);
    await flushMicrotasks();

    expect(screen.queryByRole("dialog")).toBeNull();
    expect(mockConfigService.save).toHaveBeenCalledWith({
      config: {
        ...BASE_CONFIG,
        clipboard: false,
        long_text: false,
        images: false,
        files: null,
      },
      expected_revision: "rev-disk-off",
      mode: "save_only",
      restart_daemon: true,
    });
  });

  it("keeps a single QR login progress listener across periodic daemon polls", async () => {
    mockConfigService.load.mockResolvedValue(
      makeSettings({ daemon_running: true, daemon_state: "running" }),
    );
    mockDaemonService.status.mockResolvedValue(makeDaemon({ pid: 42 }));

    render(<App />);
    await flushMicrotasks();
    expect(mockAccountService.onLoginProgress).toHaveBeenCalledTimes(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(6000);
    });
    await flushMicrotasks();

    expect(mockAccountService.onLoginProgress).toHaveBeenCalledTimes(1);
  });

  it("hides stale online devices when daemonUnknown is true", () => {
    render(
      <DevicesPage
        daemon={makeDaemon({
          pid: 42,
          connected_devices: 1,
          devices: [{ name: "Redmi K40 Gaming", device_type: 1 }],
        })}
        daemonUnknown={true}
        discovery={null}
        scanning={false}
        discoveryError={null}
        lastScannedAt={null}
        onScan={vi.fn()}
        onSelectTargetDevice={vi.fn()}
      />,
    );

    expect(screen.getByText("后台状态未知")).toBeTruthy();
    expect(screen.queryByText("在线")).toBeNull();
    expect(screen.queryByText("Redmi K40 Gaming")).toBeNull();
  });

  it("displays real-time sync activity strip and opens files folder on file_received", async () => {
    mockConfigService.load.mockResolvedValue(
      makeSettings({
        config: { ...BASE_CONFIG, clipboard: true, files: "D:\\MiraShare" },
        sharing_authorized: true,
        daemon_running: true,
        daemon_state: "running",
      }),
    );
    mockDaemonService.status.mockResolvedValue(
      makeDaemon({
        pid: 42,
        clipboard: true,
        files: true,
        activities: [
          {
            seq: 1,
            kind: "file_received",
            bytes: 2 * 1024 * 1024,
            unix_secs: 1_700_000_000,
          },
        ],
      }),
    );
    mockConfigService.openFilesFolder.mockResolvedValue(undefined);

    render(<App />);
    await flushMicrotasks();

    expect(screen.getByText("已收到共享文件")).toBeTruthy();
    expect(screen.getByText(/2\.0 MiB/)).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "打开目录" }));
    await flushMicrotasks();
    expect(mockConfigService.openFilesFolder).toHaveBeenCalledTimes(1);
  });

  it("clears stale liveActivity when daemon restarts with a new PID", async () => {
    let onSyncActivityHandler: ((event: SyncActivityEventDto) => void) | null =
      null;
    mockDaemonService.onSyncActivity.mockImplementation(async (handler) => {
      onSyncActivityHandler = handler;
      return () => {};
    });

    mockConfigService.load.mockResolvedValue(
      makeSettings({
        config: { ...BASE_CONFIG, clipboard: true, images: true },
        sharing_authorized: true,
        daemon_running: true,
        daemon_state: "running",
      }),
    );
    mockDaemonService.status
      .mockResolvedValueOnce(makeDaemon({ pid: 42, clipboard: true, images: true }))
      .mockResolvedValueOnce(makeDaemon({ pid: 42, clipboard: true, images: true }))
      .mockResolvedValue(
        makeDaemon({
          pid: 99,
          clipboard: true,
          images: true,
          activities: [
            {
              seq: 1,
              kind: "text_received",
              bytes: 128,
              unix_secs: 1_700_000_050,
            },
          ],
        }),
      );
    mockDaemonService.restart.mockResolvedValue(
      makeDaemon({ pid: 99, clipboard: true, images: true, activities: [] }),
    );

    render(<App />);
    await flushMicrotasks();

    // Old PID 42 receives seq=9 image activity.
    act(() => {
      onSyncActivityHandler?.({
        pid: 42,
        seq: 9,
        kind: "image_received",
        bytes: 4096,
        unix_secs: 1_700_000_010,
      });
    });
    await flushMicrotasks();
    expect(screen.getByText(/· PNG 图片已写入剪贴板（4\.0 KiB）/)).toBeTruthy();

    // Restart daemon -> new PID 99 with empty activities clears old PID 42's liveActivity strip.
    fireEvent.click(screen.getByRole("button", { name: "重启后台" }));
    await flushMicrotasks();
    expect(screen.queryByText(/· PNG 图片已写入剪贴板（4\.0 KiB）/)).toBeNull();

    // Next poll brings new PID 99's seq=1 activity; old seq=9 must never override it.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    await flushMicrotasks();
    expect(screen.getByText("已收到剪贴板文本")).toBeTruthy();
    expect(screen.getByText(/· 跨设备文本已写入剪贴板（128 B）/)).toBeTruthy();
  });

  it("blocks instant sharing enable when target device draft is unsaved and preserves draft on tray state reload", async () => {
    let onStateChangedHandler: (() => void) | null = null;
    mockDaemonService.onStateChanged.mockImplementation(async (handler) => {
      onStateChangedHandler = handler;
      return () => {};
    });

    mockConfigService.load
      .mockResolvedValueOnce(
        makeSettings({
          config: BASE_CONFIG,
          config_revision: "rev-1",
          sharing_authorized: false,
          daemon_running: true,
          daemon_state: "running",
        }),
      )
      .mockResolvedValue(
        makeSettings({
          config: BASE_CONFIG,
          config_revision: "rev-2",
          notifications_enabled: false,
          sharing_authorized: false,
          daemon_running: true,
          daemon_state: "running",
        }),
      );
    mockDaemonService.status.mockResolvedValue(makeDaemon({ pid: 42 }));

    render(<App />);
    await flushMicrotasks();

    fireEvent.click(screen.getByRole("button", { name: /更多设置/ }));
    await flushMicrotasks();

    // Switch to named device mode and type a target device without saving yet.
    fireEvent.click(screen.getByRole("radio", { name: "指定设备" }));
    const input = screen.getByPlaceholderText(
      /设备广播全名/,
    ) as HTMLInputElement;
    fireEvent.change(input, { target: { value: "My Phone Only" } });

    // Background tray state change triggers reload -> must preserve unsaved target name draft!
    act(() => {
      onStateChangedHandler?.();
    });
    await flushMicrotasks();
    expect(
      (screen.getByPlaceholderText(/设备广播全名/) as HTMLInputElement).value,
    ).toBe("My Phone Only");

    // Attempting to enable clipboard while target name is unsaved must be blocked with a notice.
    fireEvent.click(
      screen.getByRole("switch", { name: "启用短文本剪贴板双向同步" }),
    );
    await flushMicrotasks();
    expect(mockConfigService.save).not.toHaveBeenCalled();
    expect(screen.getByText("请先保存目标设备变更")).toBeTruthy();
  });

  it("uses latest config revision after async pickDirectory and prevents re-entrant folder clicks", async () => {
    let onStateChangedHandler: (() => void) | null = null;
    mockDaemonService.onStateChanged.mockImplementation(async (handler) => {
      onStateChangedHandler = handler;
      return () => {};
    });

    let resolveDir!: (value: string | null) => void;
    mockConfigService.pickDirectory.mockImplementation(
      () =>
        new Promise<string | null>((resolve) => {
          resolveDir = resolve;
        }),
    );
    mockConfigService.load
      .mockResolvedValueOnce(
        makeSettings({
          config: BASE_CONFIG,
          config_revision: "rev-old",
          daemon_running: true,
          daemon_state: "running",
        }),
      )
      .mockResolvedValue(
        makeSettings({
          config: BASE_CONFIG,
          config_revision: "rev-fresh",
          daemon_running: true,
          daemon_state: "running",
        }),
      );
    mockConfigService.save.mockResolvedValue({
      settings: makeSettings({
        config: { ...BASE_CONFIG, clipboard: true, files: "D:\\FreshShare" },
        config_revision: "rev-after",
        sharing_authorized: true,
        daemon_running: true,
        daemon_state: "running",
      }),
      daemon_restarted: true,
      sharing_shutdown_unconfirmed: false,
      warning: null,
    });
    mockDaemonService.status.mockResolvedValue(makeDaemon({ pid: 42 }));

    render(<App />);
    await flushMicrotasks();

    fireEvent.click(screen.getByRole("button", { name: /更多设置/ }));
    await flushMicrotasks();

    // Open folder picker; button disables to prevent re-entrant clicks.
    const pickBtn = screen.getByRole("button", {
      name: "选目录",
    }) as HTMLButtonElement;
    fireEvent.click(pickBtn);
    await flushMicrotasks();
    expect(mockConfigService.pickDirectory).toHaveBeenCalledTimes(1);
    expect(
      (screen.getByRole("button", { name: "选择中" }) as HTMLButtonElement)
        .disabled,
    ).toBe(true);

    // While picker is open, config reloads to rev-fresh.
    act(() => {
      onStateChangedHandler?.();
    });
    await flushMicrotasks();

    // Resolve picker -> must submit rev-fresh instead of stale rev-old.
    await act(async () => {
      resolveDir("D:\\FreshShare");
    });
    await flushMicrotasks();

    expect(mockConfigService.save).toHaveBeenCalledExactlyOnceWith({
      config: { ...BASE_CONFIG, clipboard: true, files: "D:\\FreshShare" },
      expected_revision: "rev-fresh",
      mode: "explicit_consent",
      restart_daemon: true,
    });
  });

  it("shows friendly login prompt when unauthenticated user clicks Save in SettingsPage for pending sharing", async () => {
    mockAccountService.overview.mockResolvedValue({
      session_saved: false,
      account_checked: false,
      device_ready: false,
      enrolled_now: false,
      valid_until_unix: null,
    });
    mockConfigService.load.mockResolvedValue(
      makeSettings({
        config: { ...BASE_CONFIG, clipboard: true },
        config_revision: "rev-pending",
        sharing_authorized: false,
      }),
    );
    mockDaemonService.status.mockResolvedValue(
      makeDaemon({ pid: null, state: "stopped", connected_devices: 0, devices: [] }),
    );

    render(<App />);
    await flushMicrotasks();

    fireEvent.click(screen.getByRole("button", { name: /更多设置/ }));
    await flushMicrotasks();

    fireEvent.click(screen.getByRole("button", { name: "立即启用" }));
    await flushMicrotasks();

    expect(mockConfigService.save).not.toHaveBeenCalled();
    expect(screen.getByText("请先登录小米账号")).toBeTruthy();
  });

  it("surfaces tray shutdown-unconfirmed feedback to HomePanel banner and toast", async () => {
    let onTrayFeedbackHandler: ((event: TrayFeedbackDto) => void) | null = null;
    mockDaemonService.onTrayFeedback.mockImplementation(async (handler) => {
      onTrayFeedbackHandler = handler;
      return () => {};
    });
    mockConfigService.load.mockResolvedValue(
      makeSettings({ daemon_running: true, daemon_state: "running" }),
    );
    mockDaemonService.status.mockResolvedValue(makeDaemon({ pid: 42 }));

    render(<App />);
    await flushMicrotasks();

    act(() => {
      onTrayFeedbackHandler?.({
        tone: "error",
        title: "共享关闭尚未确认",
        detail: "无法确认旧后台已停止共享",
        sharing_shutdown_unconfirmed: true,
      });
    });
    await flushMicrotasks();

    expect(screen.getByText("共享关闭尚未确认")).toBeTruthy();
    expect(
      screen.getByText(
        "无法确认旧后台已停止共享，请手动停止后台或排查控制通道。",
      ),
    ).toBeTruthy();
  });
});
