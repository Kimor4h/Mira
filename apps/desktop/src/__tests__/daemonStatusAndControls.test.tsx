import { act, cleanup, fireEvent, render, renderHook, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { App } from "@/App";
import { useSettings } from "@/hooks/useSettings";
import { DevicesPage } from "@/pages/DevicesPage";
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

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}

async function flushMicrotasks() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
  });
}

function connectionButton(name: "立即连接" | "重新连接" | "停止后台" | "重试停止后台") {
  return screen.getByRole<HTMLButtonElement>("button", { name });
}

function clipboardSwitch() {
  return screen.getByRole<HTMLButtonElement>("switch", { name: "开关剪贴板内容同步" });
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

  it("recovers from unknown IPC to automatic connection controls on the next poll", async () => {
    mockConfigService.load.mockResolvedValue(makeSettings({ daemon_state: "unknown" }));
    mockDaemonService.status
      .mockRejectedValueOnce(new Error("IPC 超时"))
      .mockResolvedValue(makeDaemon());
    render(<App />);
    await flushMicrotasks();

    expect(screen.queryByRole("switch", { name: "开关 Mira 后台服务" })).toBeNull();
    expect(screen.getByText("连接状态未知 · 请检查控制通道")).toBeTruthy();
    expect(screen.getByText("当前无法读取后台运行状态")).toBeTruthy();
    expect(screen.getByText(/无法查询后台运行状态/)).toBeTruthy();
    expect(screen.queryByText("后台控制失败")).toBeNull();
    expect(screen.queryByRole("button", { name: /立即连接|重新连接|停止后台/ })).toBeNull();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    expect(screen.queryByText(/无法查询后台运行状态/)).toBeNull();
    expect(screen.getByText("跨设备互联")).toBeTruthy();
    expect(screen.getByText("启动即自动连接 · 关窗保持在线")).toBeTruthy();
    expect(screen.getByText("已连接 · 1 台在线")).toBeTruthy();
    expect(connectionButton("重新连接").disabled).toBe(false);
    expect(screen.queryByRole("button", { name: "停止后台" })).toBeNull();
    expect(screen.getAllByRole("switch")).toEqual([clipboardSwitch()]);
    expect(mockDaemonService.start).not.toHaveBeenCalled();
  });

  it("refreshes a named connection immediately on the startup state event", async () => {
    mockConfigService.load.mockResolvedValue(makeSettings({
      config: { ...BASE_CONFIG, name: "My Phone" },
    }));
    mockDaemonService.status
      .mockResolvedValueOnce(makeDaemon({ pid: null, state: "stopped", devices: [] }))
      .mockResolvedValue(makeDaemon({ configured_name: "My Phone" }));
    render(<App />);
    expect(clipboardSwitch().disabled).toBe(true);
    await flushMicrotasks();
    expect(connectionButton("立即连接").disabled).toBe(false);

    const [notify] = mockDaemonService.onStateChanged.mock.calls[0];
    await act(async () => { await notify(); });
    await flushMicrotasks();

    expect(screen.getByText("目标设备「My Phone」· 自动保活中")).toBeTruthy();
    expect(screen.getByRole("radio", { name: "仅指定设备", checked: true })).toBeTruthy();
    expect(connectionButton("重新连接").disabled).toBe(false);
    expect(mockDaemonService.start).not.toHaveBeenCalled();
    expect(mockConfigService.load).toHaveBeenCalledTimes(2);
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
    fireEvent.click(clipboardSwitch());
    await flushMicrotasks();

    expect(
      screen.getByText(
        "无法确认旧后台已停止共享，请手动停止后台或排查控制通道。",
      ),
    ).toBeTruthy();

    expect(connectionButton("重试停止后台").disabled).toBe(false);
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

    fireEvent.click(clipboardSwitch());
    await flushMicrotasks();

    // Advance 2s poll: IPC recovers, old daemon is still sharing (and companion exe missing).
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    await flushMicrotasks();

    expect(screen.getByText(/无法确认旧后台已停止共享，请手动停止后台/)).toBeTruthy();
    expect(connectionButton("停止后台").disabled).toBe(false);
    expect(connectionButton("重新连接").disabled).toBe(true);
    fireEvent.click(connectionButton("停止后台"));
    await flushMicrotasks();

    expect(mockDaemonService.stop).toHaveBeenCalledTimes(1);
    expect(
      screen.queryByText(
        "无法确认旧后台已停止共享，请手动停止后台或排查控制通道。",
      ),
    ).toBeNull();
    expect(screen.queryByText(/后台仍在沿用旧共享配置/)).toBeNull();
  });

  it.each(["starting", "waiting_credentials"] as const)(
    "keeps the shutdown warning through %s and reactivation until an explicit stop",
    async (state) => {
      const pid = 42;
      const active = makeDaemon({ pid, clipboard: true });
      await renderSharing(active);
      mockConfigService.save.mockResolvedValueOnce({
        settings: makeSettings({ config: BASE_CONFIG, daemon_state: "unknown" }),
        daemon_restarted: false,
        sharing_shutdown_unconfirmed: true,
      });
      mockDaemonService.status
        .mockResolvedValueOnce(makeDaemon({ pid, state, clipboard: false, connected_devices: 0, devices: [] }))
        .mockResolvedValueOnce(active);
      mockDaemonService.stop.mockResolvedValueOnce(
        makeDaemon({ pid: null, state: "stopped", connected_devices: 0, devices: [] }),
      );

      fireEvent.click(clipboardSwitch());
      await flushMicrotasks();
      const warning = /无法确认旧后台已停止共享，请手动停止后台/;
      expect(clipboardSwitch().getAttribute("aria-checked")).toBe("false");
      expect(screen.getByText(warning)).toBeTruthy();
      expect(connectionButton("停止后台").disabled).toBe(false);

      await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
      expect(clipboardSwitch().getAttribute("aria-checked")).toBe("true");
      expect(screen.getByText(warning)).toBeTruthy();
      expect(connectionButton("停止后台").disabled).toBe(false);

      fireEvent.click(connectionButton("停止后台"));
      await flushMicrotasks();
      expect(mockDaemonService.stop).toHaveBeenCalledOnce();
      expect(screen.queryByText(warning)).toBeNull();
      expect(screen.queryByRole("button", { name: "停止后台" })).toBeNull();
    },
  );

  it("allows an emergency IPC stop for stale sharing without the companion executable", async () => {
    mockConfigService.load.mockResolvedValue(makeSettings());
    mockDaemonService.status.mockResolvedValue(
      makeDaemon({ clipboard: true, daemon_exe_found: false }),
    );
    mockDaemonService.stop.mockResolvedValue(
      makeDaemon({ pid: null, state: "stopped", devices: [], daemon_exe_found: false }),
    );

    render(<App />);
    await flushMicrotasks();

    expect(screen.getByText(/后台仍在沿用旧共享配置/)).toBeTruthy();
    expect(connectionButton("停止后台").disabled).toBe(false);
    expect(connectionButton("重新连接").disabled).toBe(true);
    fireEvent.click(connectionButton("停止后台"));
    await flushMicrotasks();

    expect(mockDaemonService.stop).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByRole("button", { name: "停止后台" })).toBeNull();
    expect(screen.getAllByText("未找到 mira 后台程序，无法自动连接")).toHaveLength(2);
    expect(screen.queryByText(/点击下方立即连接/)).toBeNull();
    expect(connectionButton("立即连接").disabled).toBe(true);
    fireEvent.click(connectionButton("立即连接"));
    expect(mockDaemonService.start).not.toHaveBeenCalled();
  });

  it("P2: stop spanning 2s poll boundary applies stopped state immediately on success", async () => {
    const running = makeDaemon({ pid: 42, state: "connected", clipboard: true });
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

    const actionButton = connectionButton("停止后台");
    expect(connectionButton("重新连接").disabled).toBe(false);
    expect(mockDaemonService.status).toHaveBeenCalledTimes(1);

    // t = 1900ms: user clicks stop.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1900);
    });
    fireEvent.click(actionButton);
    await flushMicrotasks();
    expect(actionButton.disabled).toBe(true);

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
    expect(connectionButton("立即连接").disabled).toBe(false);
  });

  it("P2: stop spanning 2s poll boundary preserves failure error and reconciles state", async () => {
    const running = makeDaemon({ pid: 42, state: "connected", clipboard: true });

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

    const actionButton = connectionButton("停止后台");

    // t = 1900ms: user clicks stop.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1900);
    });
    fireEvent.click(actionButton);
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
    expect(connectionButton("停止后台").disabled).toBe(false);
    mockDaemonService.stop.mockResolvedValueOnce(
      makeDaemon({ pid: null, state: "stopped", devices: [], connected_devices: 0 }),
    );
    fireEvent.click(connectionButton("停止后台"));
    await flushMicrotasks();
    expect(mockDaemonService.stop).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole("alert")).toBeNull();
    expect(mockDaemonService.status).toHaveBeenCalledTimes(2);
    expect(connectionButton("立即连接").disabled).toBe(false);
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

    const actionButton = connectionButton("立即连接");
    expect(actionButton.disabled).toBe(false);
    expect(screen.getByText("连接已暂停 · 点击下方立即连接")).toBeTruthy();

    // Attempt 1 (failure across 2s poll boundary)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1900);
    });
    fireEvent.click(actionButton);
    await flushMicrotasks();
    expect(actionButton.disabled).toBe(true);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(200);
      rejectStart(new Error("后台启动被占用"));
    });
    await flushMicrotasks();

    expect(screen.getByText("后台启动被占用")).toBeTruthy();
    expect(connectionButton("立即连接").disabled).toBe(false);

    // Attempt 2 (success across next 2s poll boundary)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1800);
    });
    fireEvent.click(actionButton);
    await flushMicrotasks();
    expect(actionButton.disabled).toBe(true);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(200);
      resolveStart(started);
    });
    await flushMicrotasks();

    expect(connectionButton("重新连接").disabled).toBe(false);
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
      name: "重新连接",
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
    const running = makeDaemon({ pid: 42, state: "connected", clipboard: true });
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

    const actionButton = connectionButton("停止后台");
    expect(connectionButton("重新连接").disabled).toBe(false);

    // t = 2000ms: slow poll starts before user clicks stop.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    await flushMicrotasks();
    expect(mockDaemonService.status).toHaveBeenCalledTimes(2);

    // User clicks stop while the slow poll is still pending; stop finishes first.
    fireEvent.click(actionButton);
    await flushMicrotasks();
    expect(connectionButton("立即连接").disabled).toBe(false);

    // Late poll finally resolves with stale running PID=42 -> MUST be ignored.
    await act(async () => {
      resolveSlowPoll(running);
    });
    await flushMicrotasks();
    expect(connectionButton("立即连接").disabled).toBe(false);

    // Second check: slow poll rejects after a newer start succeeds -> MUST NOT mark ipcUnknown.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    await flushMicrotasks();
    expect(mockDaemonService.status).toHaveBeenCalledTimes(3);

    fireEvent.click(connectionButton("立即连接"));
    await flushMicrotasks();
    expect(connectionButton("重新连接").disabled).toBe(false);

    await act(async () => {
      rejectSlowPoll(new Error("旧轮询超时"));
    });
    await flushMicrotasks();

    expect(screen.queryByText(/无法查询后台运行状态/)).toBeNull();
    expect(connectionButton("重新连接").disabled).toBe(false);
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

  it.each(sharingTiles)("blocks $label before login and opens the account page", async ({ label }) => {
    mockAccountService.overview.mockResolvedValue({
      session_saved: false,
      account_checked: false,
      device_ready: false,
      enrolled_now: false,
      valid_until_unix: null,
    });
    mockConfigService.load.mockResolvedValue(makeSettings());
    mockDaemonService.status.mockResolvedValue(
      makeDaemon({ pid: null, state: "stopped", devices: [], connected_devices: 0 }),
    );
    render(<App />);
    await flushMicrotasks();

    expect(screen.getByText("未登录 · 点击扫码授权")).toBeTruthy();
    expect(screen.getByText("登录后启动 Mira 自动连接设备")).toBeTruthy();
    expect(screen.getByText("登录后可独立开启剪贴板同步")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "立即连接" })).toBeNull();
    fireEvent.click(sharingTile(label).tile);
    await flushMicrotasks();
    expect(screen.getByText("请先登录小米账号")).toBeTruthy();
    expect(mockConfigService.save).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "去登录" }));
    expect(screen.getByText("小米账号与证书")).toBeTruthy();
  });

  it.each(sharingTiles)("enables clipboard with $label and follows the live reload", async ({ label, key }) => {
    const enabled = { ...BASE_CONFIG, clipboard: true, [key]: true };
    mockConfigService.load.mockResolvedValue(makeSettings());
    mockDaemonService.status
      .mockResolvedValueOnce(makeDaemon())
      .mockResolvedValueOnce(makeDaemon({ pid: 55, clipboard: true, [key]: true }))
      .mockResolvedValue(makeDaemon({ pid: 56 }));
    mockConfigService.save
      .mockResolvedValueOnce({
        settings: makeSettings({
          config: enabled,
          config_revision: "rev-on",
          sharing_authorized: true,
        }),
        daemon_restarted: true,
        sharing_shutdown_unconfirmed: false,
      })
      .mockResolvedValueOnce({
        settings: makeSettings(),
        daemon_restarted: true,
        sharing_shutdown_unconfirmed: false,
      });
    render(<App />);
    await flushMicrotasks();

    expect(screen.getByText("已关闭 · 仅保持设备互联")).toBeTruthy();
    expect(clipboardSwitch().getAttribute("aria-checked")).toBe("false");
    fireEvent.click(sharingTile(label).tile);
    expect(clipboardSwitch().disabled).toBe(true);
    expect(sharingTile("图片同步").disabled).toBe(true);
    await flushMicrotasks();
    expect(mockConfigService.save).toHaveBeenCalledExactlyOnceWith({
      config: enabled,
      mode: "explicit_consent",
      restart_daemon: true,
      expected_revision: "rev-1",
    });
    expect(clipboardSwitch().getAttribute("aria-checked")).toBe("true");
    expect(sharingTile(label).active).toBe(true);
    expect(sharingTile(label).awaiting).toBe(false);
    expect(screen.getByText(/已开启 · 短文本/)).toBeTruthy();

    fireEvent.click(clipboardSwitch());
    await flushMicrotasks();
    expect(mockConfigService.save).toHaveBeenNthCalledWith(2, {
      config: BASE_CONFIG,
      mode: "save_only",
      restart_daemon: true,
      expected_revision: "rev-on",
    });
    expect(sharingTile(label).active).toBe(false);
    expect(screen.getByText("已连接 · 1 台在线")).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(mockDaemonService.stop).not.toHaveBeenCalled();
    expect(mockDaemonService.start).not.toHaveBeenCalled();
  });

  it.each([
    { authorized: false, live: false, status: "待授权" },
    { authorized: true, live: false, status: "待生效" },
    { authorized: true, live: true, status: "已开启" },
  ])("shows file sharing as $status and routes to folder settings", async ({ authorized, live, status }) => {
    mockConfigService.load.mockResolvedValue(makeSettings({
      config: { ...BASE_CONFIG, clipboard: true, files: "D:\\MiraShare" },
      sharing_authorized: authorized,
    }));
    mockDaemonService.status.mockResolvedValue(makeDaemon({ clipboard: live, files: live }));
    render(<App />);
    await flushMicrotasks();

    const files = screen.getByRole("button", { name: "文件共享" });
    expect(files.getAttribute("aria-description")).toBe(status);
    expect(files.hasAttribute("aria-pressed")).toBe(false);
    fireEvent.click(files);
    expect(screen.getByText("MiraShare")).toBeTruthy();
    expect(screen.getByText(live ? "已启用" : status)).toBeTruthy();
    expect(mockConfigService.save).not.toHaveBeenCalled();
  });

  function sharingTile(label: string) {
    const clipboard = label === "剪贴板";
    const tile = clipboard
      ? clipboardSwitch()
      : screen.getByRole<HTMLButtonElement>("button", { name: label });
    const active = tile.getAttribute(clipboard ? "aria-checked" : "aria-pressed") === "true";
    const awaiting = clipboard
      ? Boolean(screen.queryByText(/已开启 · (等待后台生效|剪贴板和扩展项待生效)/))
      : tile.getAttribute("aria-description") === "待生效";
    return { tile, active, awaiting, disabled: tile.disabled };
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
      expect(sharingTile(label).awaiting).toBe(true);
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
    expect(sharingTile("剪贴板").awaiting).toBe(false);
    expect(sharingTile("长文本").awaiting).toBe(true);
    expect(clipboardSwitch().getAttribute("aria-describedby")).toBe("clipboard-summary");
    expect(screen.getByText("已开启 · 部分扩展项待生效")).toBeTruthy();
    expect(sharingTile("图片同步").awaiting).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "更多设置" }));
    expect(screen.getByText("待生效")).toBeTruthy();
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
      expect(sharingTile(label).awaiting).toBe(false);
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

  it.each(sharingTiles)("grants only $label from an unauthorized previous account", async ({ key, label }) => {
    const old = { ...sharingConfig, files: "D:/previous-account", name: "Phone" };
    mockConfigService.load.mockResolvedValue(makeSettings({ config: old }));
    mockDaemonService.status.mockResolvedValue(makeDaemon({ sharing_pending: true }));
    mockConfigService.save.mockResolvedValue({
      settings: makeSettings(),
      sharing_shutdown_unconfirmed: false,
    });
    render(<App />);
    await flushMicrotasks();

    expect(screen.getByText(/扩展项待授权/)).toBeTruthy();
    fireEvent.click(sharingTile(label).tile);
    await flushMicrotasks();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(mockConfigService.save).toHaveBeenCalledExactlyOnceWith({
      config: { ...BASE_CONFIG, name: "Phone", clipboard: true, [key]: true },
      expected_revision: "rev-1",
      mode: "explicit_consent",
      restart_daemon: true,
    });
  });

  it("grants only the selected extension from settings after an account change", async () => {
    await renderSharing(makeDaemon(), false);
    fireEvent.click(screen.getByRole("button", { name: "更多设置" }));
    const images = screen.getByRole("switch", { name: "启用实验性单张图片同步" });
    expect(images.getAttribute("aria-checked")).toBe("false");
    fireEvent.click(images);
    await flushMicrotasks();
    expect(mockConfigService.save).toHaveBeenCalledExactlyOnceWith({
      config: { ...BASE_CONFIG, clipboard: true, images: true },
      mode: "explicit_consent",
      expected_revision: "rev-1",
      restart_daemon: true,
    });
  });

  it("retains previously authorized extensions and folder when adding an image grant", async () => {
    const config = { ...sharingConfig, images: false, files: "D:/shared" };
    mockConfigService.load.mockResolvedValue(makeSettings({ config, sharing_authorized: true }));
    mockDaemonService.status.mockResolvedValue(makeDaemon({ clipboard: true, long_text: true, files: true }));
    mockConfigService.save.mockResolvedValue({ settings: makeSettings() });
    render(<App />);
    await flushMicrotasks();
    fireEvent.click(sharingTile("图片同步").tile);
    await flushMicrotasks();
    expect(mockConfigService.save).toHaveBeenCalledWith(expect.objectContaining({
      config: { ...config, images: true },
      mode: "explicit_consent",
    }));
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

  it("blocks every inactive grant on both pages when IPC is unknown", async () => {
    await renderSharing(null, false);
    expect(screen.getByText(/无法查询后台运行状态/)).toBeTruthy();
    for (const { label } of sharingTiles) {
      const { tile, active, disabled } = sharingTile(label);
      expect(active).toBe(false);
      expect(disabled).toBe(true);
      fireEvent.click(tile);
    }
    fireEvent.click(screen.getByRole("button", { name: "更多设置" }));
    expect(screen.getByText("暂时无法确认后台状态。当前可关闭或收紧共享，恢复连接后可开启新权限。")).toBeTruthy();
    expect(screen.getByText("状态未知")).toBeTruthy();
    for (const name of ["启用短文本剪贴板双向同步", "启用实验性长文本同步", "启用实验性单张图片同步"]) {
      const toggle = screen.getByRole<HTMLButtonElement>("switch", { name });
      expect(toggle.disabled).toBe(true);
      fireEvent.click(toggle);
    }
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "选目录" }).disabled).toBe(true);
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "立即启用" }).disabled).toBe(true);
    expect(mockConfigService.save).not.toHaveBeenCalled();
  });

  it.each(sharingTiles)("allows revoking $label while IPC is unknown", async ({ label, key }) => {
    await renderSharing(null);
    const { tile, active, disabled } = sharingTile(label);
    expect(active).toBe(true);
    expect(disabled).toBe(false);
    fireEvent.click(tile);
    await flushMicrotasks();
    expect(mockConfigService.save).toHaveBeenCalledExactlyOnceWith({
      config: key === "clipboard" ? BASE_CONFIG : { ...sharingConfig, [key]: false },
      mode: key === "clipboard" ? "save_only" : "shrink_consent",
      restart_daemon: true,
      expected_revision: "rev-1",
    });
  });

  it("allows narrowing a grant from settings during an IPC failure", async () => {
    await renderSharing(null);
    fireEvent.click(screen.getByRole("button", { name: "更多设置" }));
    fireEvent.click(screen.getByRole("switch", { name: "启用实验性长文本同步" }));
    await flushMicrotasks();
    expect(mockConfigService.save).toHaveBeenCalledWith(expect.objectContaining({
      config: { ...sharingConfig, long_text: false },
      mode: "shrink_consent",
    }));
  });

  it("prioritizes stale files over pending grants and unknown IPC over stale files", async () => {
    await renderSharing(makeDaemon({ clipboard: true, files: true }));
    const files = screen.getByRole("button", { name: "文件共享" });
    expect(files.getAttribute("aria-description")).toBe("旧共享仍在运行");
    expect(screen.getByText("文件共享 · 旧共享仍在运行")).toBeTruthy();
    fireEvent.click(files);
    expect(screen.getByText("旧共享仍在运行")).toBeTruthy();
    mockDaemonService.status.mockRejectedValueOnce(new Error("offline"));
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(screen.getByText("状态未知")).toBeTruthy();
    expect(screen.queryByText("旧共享仍在运行")).toBeNull();
  });

  it.each(["立即连接", "重新连接"] as const)("blocks %s during a save but permits emergency stop", async (action) => {
    const running = action === "重新连接";
    mockDaemonService.status.mockResolvedValue(
      running ? makeDaemon({ clipboard: true }) : makeDaemon({ pid: null, state: "stopped" }),
    );
    mockConfigService.load.mockResolvedValue(makeSettings());
    const save = deferred<{ settings: SettingsSnapshotDto }>();
    mockConfigService.save.mockReturnValueOnce(save.promise);
    render(<App />);
    await flushMicrotasks();
    expect(connectionButton(action).disabled).toBe(false);
    fireEvent.click(clipboardSwitch());
    expect(connectionButton(action).disabled).toBe(true);
    if (running) expect(connectionButton("停止后台").disabled).toBe(false);
    await act(async () => { save.resolve({ settings: makeSettings() }); });
    expect(connectionButton(action).disabled).toBe(false);
  });

  it.each([
    { label: "剪贴板", stale: false, unconfirmed: false },
    { label: "图片同步", stale: true, unconfirmed: false },
    { label: "剪贴板", stale: false, unconfirmed: true },
  ])("checks $label only against a post-save poll (stale=$stale, unconfirmed=$unconfirmed)", async ({
    label, stale, unconfirmed,
  }) => {
    const original = makeDaemon({ clipboard: true, long_text: true, images: true });
    await renderSharing(original);
    const previous = deferred<DaemonSnapshot>();
    const fresh = deferred<DaemonSnapshot>();
    mockDaemonService.status.mockReturnValueOnce(previous.promise).mockReturnValueOnce(fresh.promise);
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    if (unconfirmed) {
      mockConfigService.save.mockResolvedValueOnce({
        settings: makeSettings(), daemon_restarted: false, sharing_shutdown_unconfirmed: true,
      });
    }
    fireEvent.click(sharingTile(label).tile);
    await flushMicrotasks();
    expect(mockDaemonService.status).toHaveBeenCalledTimes(2);
    expect(Boolean(screen.queryByRole("button", { name: "停止后台" }))).toBe(unconfirmed);
    expect(screen.queryByText(/后台仍在沿用旧共享配置/)).toBeNull();

    // Even a clean reply from a request launched before the save cannot clear a real warning.
    await act(async () => { previous.resolve(unconfirmed ? makeDaemon() : { ...original }); });
    expect(mockDaemonService.status).toHaveBeenCalledTimes(3);
    expect(Boolean(screen.queryByRole("button", { name: "停止后台" }))).toBe(unconfirmed);
    expect(screen.queryByText(/后台仍在沿用旧共享配置/)).toBeNull();
    await act(async () => { fresh.resolve(stale ? original : makeDaemon()); });
    expect(Boolean(screen.queryByText(/后台仍在沿用旧共享配置/))).toBe(stale);
    expect(Boolean(screen.queryByRole("button", { name: "停止后台" }))).toBe(stale);
  });

  it("keeps stale sharing through IPC loss and failed retries until a confirmed stop", async () => {
    mockConfigService.load.mockResolvedValue(makeSettings());
    mockDaemonService.status
      .mockResolvedValueOnce(makeDaemon({ clipboard: true, daemon_exe_found: false }))
      .mockRejectedValue(new Error("offline"));
    mockDaemonService.stop
      .mockRejectedValueOnce(new Error("stop failed"))
      .mockResolvedValueOnce(makeDaemon({ pid: null, state: "stopped", devices: [] }));
    render(<App />);
    await flushMicrotasks();
    expect(connectionButton("停止后台").disabled).toBe(false);
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(screen.getByText(/后台仍在沿用旧共享配置/)).toBeTruthy();
    expect(clipboardSwitch().disabled).toBe(false);
    fireEvent.click(connectionButton("重试停止后台"));
    await flushMicrotasks();
    expect(connectionButton("重试停止后台").disabled).toBe(false);
    fireEvent.click(connectionButton("重试停止后台"));
    await flushMicrotasks();
    expect(mockDaemonService.stop).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("permits an emergency stop after unconfirmed tray shutdown even without any live IPC sample", async () => {
    await renderSharing(null, false);
    const [notify] = mockDaemonService.onTrayFeedback.mock.calls[0];
    act(() => notify({
      tone: "error", title: "共享关闭尚未确认", detail: "IPC 离线",
      sharing_shutdown_unconfirmed: true,
    }));
    mockDaemonService.stop.mockResolvedValueOnce(makeDaemon({ pid: null, state: "stopped", devices: [] }));
    fireEvent.click(connectionButton("重试停止后台"));
    await flushMicrotasks();
    expect(mockDaemonService.stop).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("button", { name: /停止后台/ })).toBeNull();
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

  it("cancels a pending QR request and accepts early progress only for the next confirmed attempt", async () => {
    mockConfigService.load.mockResolvedValue(makeSettings());
    mockDaemonService.status.mockResolvedValue(makeDaemon({ pid: null, state: "stopped" }));
    const first = deferred<number>();
    const next = deferred<number>();
    mockAccountService.startQrLogin.mockReturnValueOnce(first.promise).mockReturnValueOnce(next.promise);
    mockAccountService.cancelQrLogin.mockResolvedValue(false);
    render(<App />);
    await flushMicrotasks();
    fireEvent.click(screen.getByRole("button", { name: "账号证书" }));
    const [progress] = mockAccountService.onLoginProgress.mock.calls[0];
    const ready = (attempt_id: number) => progress({
      attempt_id, stage: "qr_ready", qr: { width: 1, modules: [1], expires_in_secs: 60 },
    });
    const generate = () => screen.getByRole("button", { name: "生成登录二维码" });
    const qr = () => screen.queryByRole("img", { name: "小米账号登录二维码" });
    fireEvent.click(generate());
    expect(screen.getByText("正在请求登录二维码...")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "生成登录二维码" })).toBeNull();
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "刷新证书" }).disabled).toBe(true);
    act(() => ready(1));
    expect(qr()).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "取消" }));
    expect(mockAccountService.cancelQrLogin).toHaveBeenCalledOnce();
    expect(mockAccountService.startQrLogin).toHaveBeenCalledOnce();
    act(() => ready(1));
    expect(qr()).toBeNull();
    fireEvent.click(generate());
    await act(async () => {
      ready(2);
      ready(1);
      first.resolve(1);
    });
    expect(qr()).toBeNull();
    await act(async () => { next.resolve(2); });
    expect(qr()).toBeTruthy();
    act(() => progress({ attempt_id: 1, stage: "cancelled" }));
    expect(qr()).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "取消" }));
    act(() => ready(2));
    expect(qr()).toBeNull();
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
    fireEvent.click(screen.getByRole("button", { name: "重新连接" }));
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

  it.each([false, true])("disconnects on the account page before login or enrollment (unknown=%s)", async (unknown) => {
    mockConfigService.load.mockResolvedValue(makeSettings({ tray_available: false }));
    if (unknown) mockDaemonService.status.mockRejectedValue(new Error("IPC down"));
    else mockDaemonService.status.mockResolvedValue(makeDaemon({ daemon_exe_found: false }));
    mockDaemonService.stop.mockResolvedValue(
      makeDaemon({ pid: null, state: "stopped", devices: [], connected_devices: 0 }),
    );
    render(<App />);
    await flushMicrotasks();
    fireEvent.click(screen.getByRole("button", { name: "账号证书" }));

    const qr = screen.getByRole<HTMLButtonElement>("button", { name: "生成登录二维码" });
    const cert = screen.getByRole<HTMLButtonElement>("button", { name: "刷新证书" });
    expect(qr.disabled).toBe(true);
    expect(cert.disabled).toBe(true);
    const name = unknown ? "尝试断开连接" : "断开连接";
    fireEvent.click(screen.getByRole("button", { name }));
    await flushMicrotasks();
    expect(mockDaemonService.stop).toHaveBeenCalledTimes(1);
    expect(qr.disabled).toBe(false);
    expect(cert.disabled).toBe(false);
    expect(screen.queryByRole("button", { name })).toBeNull();
  });

  it("does not flash login or privacy warnings while account and settings are loading", async () => {
    let resolveAccount!: (account: AccountOverviewDto) => void;
    let resolveSettings!: (settings: SettingsSnapshotDto) => void;
    mockAccountService.overview.mockImplementationOnce(() => new Promise((resolve) => {
      resolveAccount = resolve;
    }));
    mockConfigService.load.mockImplementationOnce(() => new Promise((resolve) => {
      resolveSettings = resolve;
    }));
    mockDaemonService.status.mockResolvedValue(makeDaemon({ clipboard: true }));
    render(<App />);
    await flushMicrotasks();
    expect(screen.queryByRole("button", { name: "去登录" })).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(clipboardSwitch().disabled).toBe(true);

    await act(async () => {
      resolveSettings(makeSettings({ config: { ...BASE_CONFIG, clipboard: true } }));
      resolveAccount({
        session_saved: false, account_checked: false, device_ready: false,
        valid_until_unix: null, enrolled_now: false,
      });
    });
    expect(screen.getByText("未登录 · 后台仍在同步剪贴板")).toBeTruthy();
    expect(screen.getByRole("button", { name: "去登录" })).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it.each(["", "   "])("rejects blank named target %j on both pages while allowing revocation", async (name) => {
    await renderSharing(makeDaemon({ devices: [], clipboard: true, images: true, long_text: true }));
    fireEvent.click(screen.getByRole("button", { name: "更多设置" }));
    fireEvent.click(screen.getByRole("radio", { name: "指定设备" }));
    const input = screen.getByPlaceholderText<HTMLInputElement>(/设备广播全名/);
    fireEvent.change(input, { target: { value: name } });
    expect(input.getAttribute("aria-invalid")).toBe("true");
    expect(screen.getByText("请输入设备广播全名")).toBeTruthy();
    expect(screen.getByText(/目标设备变更尚未保存/)).toBeTruthy();
    const save = screen.getByRole<HTMLButtonElement>("button", { name: "保存" });
    expect(save.disabled).toBe(true);
    fireEvent.click(save);
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "选目录" }).disabled).toBe(true);
    expect(mockConfigService.save).not.toHaveBeenCalled();

    mockDaemonService.status.mockResolvedValue(makeDaemon({ devices: [] }));
    const toggle = () => screen.getByRole<HTMLButtonElement>("switch", { name: "启用短文本剪贴板双向同步" });
    expect(toggle().disabled).toBe(false);
    fireEvent.click(toggle());
    await flushMicrotasks();
    expect(mockConfigService.save).toHaveBeenCalledExactlyOnceWith({
      config: BASE_CONFIG, mode: "save_only", expected_revision: "rev-1", restart_daemon: true,
    });
    expect(input.value).toBe(name);
    expect(toggle().disabled).toBe(true);
    fireEvent.click(toggle());
    fireEvent.click(screen.getByRole("button", { name: "同步与系统设置" }));
    for (const { label } of sharingTiles) {
      expect(sharingTile(label).disabled).toBe(true);
      fireEvent.click(sharingTile(label).tile);
    }
    expect(mockConfigService.save).toHaveBeenCalledOnce();
    fireEvent.click(screen.getByRole("button", { name: "更多设置" }));
    expect(screen.getByRole("radio", { name: "指定设备" }).getAttribute("aria-checked")).toBe("true");
    expect(screen.getByPlaceholderText<HTMLInputElement>(/设备广播全名/).value).toBe(name);
  });

  it("keeps unsaved target and timeout across a home revocation, and blocks expansion", async () => {
    const enabled = makeDaemon({ clipboard: true, long_text: true, images: true });
    await renderSharing(enabled);
    fireEvent.click(screen.getByRole("button", { name: "更多设置" }));
    fireEvent.click(screen.getByRole("radio", { name: "指定设备" }));
    fireEvent.change(screen.getByPlaceholderText(/设备广播全名/), { target: { value: "My Pad" } });
    fireEvent.click(screen.getByRole("button", { name: "300s" }));
    fireEvent.click(screen.getByRole("button", { name: "同步与系统设置" }));

    mockDaemonService.status.mockResolvedValue(makeDaemon());
    fireEvent.click(clipboardSwitch());
    await flushMicrotasks();
    expect(mockConfigService.save).toHaveBeenCalledExactlyOnceWith({
      config: BASE_CONFIG, expected_revision: "rev-1", mode: "save_only", restart_daemon: true,
    });
    fireEvent.click(sharingTile("长文本").tile);
    await flushMicrotasks();
    expect(mockConfigService.save).toHaveBeenCalledTimes(1);
    expect(screen.getByText("请先保存目标设备变更")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "更多设置" }));
    expect(screen.getByPlaceholderText<HTMLInputElement>(/设备广播全名/).value).toBe("My Pad");
    expect(screen.getByRole<HTMLInputElement>("slider").value).toBe("300");
  });

  it("checks the latest IPC state again after the native directory picker returns", async () => {
    let resolveDir!: (folder: string) => void;
    mockConfigService.pickDirectory.mockImplementationOnce(() => new Promise((resolve) => {
      resolveDir = resolve;
    }));
    mockConfigService.load.mockResolvedValue(makeSettings());
    mockDaemonService.status.mockResolvedValueOnce(makeDaemon()).mockRejectedValue(new Error("IPC down"));
    render(<App />);
    await flushMicrotasks();
    fireEvent.click(screen.getByRole("button", { name: "更多设置" }));
    fireEvent.click(screen.getByRole("button", { name: "选目录" }));
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    await act(async () => { resolveDir("D:/share"); });
    expect(mockConfigService.save).not.toHaveBeenCalled();
    expect(screen.getByText("连接状态未知")).toBeTruthy();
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

  it.each(["reload", "save"])("discards a late reload after a newer %s", async (operation) => {
    const late = deferred<SettingsSnapshotDto>();
    const latest = makeSettings({
      config_revision: "latest",
      config: { ...BASE_CONFIG, idle_timeout: 300 },
    });
    mockConfigService.load.mockResolvedValueOnce(makeSettings())
      .mockReturnValueOnce(late.promise).mockResolvedValue(latest);
    const { result } = renderHook(() => useSettings({ daemon: null, ipcUnknown: false }));
    await flushMicrotasks();
    let oldRequest!: Promise<SettingsSnapshotDto | null>;
    act(() => { oldRequest = result.current.reload(); });
    await act(async () => {
      if (operation === "save") {
        mockConfigService.save.mockResolvedValueOnce({ settings: latest });
        await result.current.save("save_only");
      } else {
        await result.current.reload();
      }
    });
    expect(result.current.loading).toBe(false);
    await act(async () => {
      late.resolve(makeSettings({ config_revision: "obsolete" }));
      expect(await oldRequest).toBeNull();
    });
    expect(result.current.snapshot?.config_revision).toBe("latest");
    expect(result.current.draft.idle_timeout).toBe(300);
  });

  it.each(["after failed reload", "between tray events"])(
    "discards a stale stopped poll %s without clearing a shutdown warning",
    async (timing) => {
      await renderSharing(makeDaemon({ clipboard: true }));
      const oldPoll = deferred<DaemonSnapshot>();
      mockDaemonService.status.mockReturnValueOnce(oldPoll.promise);
      await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
      expect(mockDaemonService.status).toHaveBeenCalledTimes(2);
      mockConfigService.load.mockRejectedValueOnce(new Error("config unavailable"));
      const [feedback] = mockDaemonService.onTrayFeedback.mock.calls[0];
      const [changed] = mockDaemonService.onStateChanged.mock.calls[0];
      act(() => feedback({
        tone: "error", title: "共享关闭尚未确认", detail: "IPC timeout",
        sharing_shutdown_unconfirmed: true,
      }));
      if (timing === "after failed reload") await act(async () => { await changed(); });
      await act(async () => {
        oldPoll.resolve(makeDaemon({ pid: null, state: "stopped", devices: [] }));
      });
      expect(connectionButton("重新连接").disabled).toBe(false);
      expect(connectionButton("停止后台").disabled).toBe(false);
      if (timing === "between tray events") await act(async () => { await changed(); });
      expect(mockConfigService.load).toHaveBeenCalledTimes(2);
      expect(screen.getByText(/无法确认旧后台已停止共享，请手动停止后台/)).toBeTruthy();
      expect(connectionButton("停止后台").disabled).toBe(false);
    },
  );

  it("queues tray reloads behind a clipboard save and preserves its warning when the read fails", async () => {
    await renderSharing(makeDaemon({ clipboard: true }));
    const save = deferred<{ settings: SettingsSnapshotDto; sharing_shutdown_unconfirmed: boolean }>();
    mockConfigService.save.mockReturnValueOnce(save.promise);
    mockConfigService.load.mockRejectedValueOnce(new Error("config unavailable"));
    fireEvent.click(clipboardSwitch());
    expect(mockConfigService.save).toHaveBeenCalledWith(expect.objectContaining({ config: BASE_CONFIG }));
    const [changed] = mockDaemonService.onStateChanged.mock.calls[0];
    act(() => {
      changed();
      changed();
    });
    expect(mockConfigService.load).toHaveBeenCalledTimes(1);
    await act(async () => {
      save.resolve({
        settings: makeSettings({ config: BASE_CONFIG, config_revision: "disabled" }),
        sharing_shutdown_unconfirmed: true,
      });
    });
    expect(mockConfigService.load).toHaveBeenCalledTimes(2);
    expect(sharingTile("长文本").active).toBe(false);
    expect(connectionButton("停止后台").disabled).toBe(false);
    mockDaemonService.status.mockResolvedValueOnce(makeDaemon({ clipboard: true }));
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(mockDaemonService.status).toHaveBeenCalledTimes(2);
    expect(screen.getByText(/无法确认旧后台已停止共享，请手动停止后台/)).toBeTruthy();
    expect(connectionButton("停止后台").disabled).toBe(false);

    // Once the live flag disappears the switch must reflect the saved, disabled scope.
    mockDaemonService.stop.mockResolvedValueOnce(makeDaemon({ pid: null, state: "stopped", devices: [] }));
    fireEvent.click(connectionButton("停止后台"));
    await flushMicrotasks();
    expect(clipboardSwitch().getAttribute("aria-checked")).toBe("false");
    expect(screen.queryByRole("button", { name: "停止后台" })).toBeNull();
  });

  it.each([false, true])("protects tray shutdown warnings across polls and reloads (failure=%s)", async (failure) => {
    const reload = deferred<SettingsSnapshotDto>();
    mockConfigService.load.mockResolvedValueOnce(makeSettings({
      config: { ...BASE_CONFIG, clipboard: true }, sharing_authorized: true,
    })).mockImplementationOnce(async () => {
      const next = await reload.promise;
      if (failure) throw new Error("config unavailable");
      return next;
    });
    mockDaemonService.status.mockImplementation(async () => makeDaemon({ clipboard: true }));
    render(<App />);
    await flushMicrotasks();
    const [feedback] = mockDaemonService.onTrayFeedback.mock.calls[0];
    const [changed] = mockDaemonService.onStateChanged.mock.calls[0];
    act(() => {
      feedback({
        tone: "error", title: "共享关闭尚未确认", detail: "IPC timeout",
        sharing_shutdown_unconfirmed: true,
      });
      changed();
    });
    const expectWarning = () => {
      expect(screen.getByText(/无法确认旧后台已停止共享，请手动停止后台/)).toBeTruthy();
      expect(connectionButton("停止后台").disabled).toBe(false);
    };
    expectWarning();
    expect(mockDaemonService.status).toHaveBeenCalledTimes(1);
    // A regular poll still matches the old disk config while the tray reload is pending.
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(mockDaemonService.status).toHaveBeenCalledTimes(2);
    expectWarning();
    await act(async () => { reload.resolve(makeSettings({ config_revision: "off" })); });
    expect(mockDaemonService.status).toHaveBeenCalledTimes(failure ? 2 : 3);
    expectWarning();
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expectWarning();

    mockDaemonService.stop.mockResolvedValueOnce(makeDaemon({ pid: null, state: "stopped", devices: [] }));
    fireEvent.click(connectionButton("停止后台"));
    await flushMicrotasks();
    expect(mockDaemonService.stop).toHaveBeenCalledOnce();
    expect(screen.queryByText(/无法确认旧后台已停止共享，请手动停止后台/)).toBeNull();
    expect(screen.queryByRole("button", { name: "停止后台" })).toBeNull();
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
    expect(connectionButton("停止后台").disabled).toBe(false);
    expect(
      screen.getByText(
        "无法确认旧后台已停止共享，请手动停止后台或排查控制通道。",
      ),
    ).toBeTruthy();
  });
});
