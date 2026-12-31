import { open } from "@tauri-apps/plugin-dialog";
import { invokeCommand, isTauriRuntime } from "@/services/bridge";
import type {
  SaveConfigInput,
  SaveConfigResultDto,
  SettingsSnapshotDto,
} from "@/types/mira";

export const configService = {
  load: () => invokeCommand<SettingsSnapshotDto>("settings_load"),
  save: (input: SaveConfigInput) =>
    invokeCommand<SaveConfigResultDto>("settings_save", { input }),
  setAutostart: (enabled: boolean) =>
    invokeCommand<boolean>("autostart_set", { enabled }),
  setMinimizeToTray: (enabled: boolean) =>
    invokeCommand<boolean>("window_tray_behavior_set", { enabled }),
  setNotificationsEnabled: (enabled: boolean) =>
    invokeCommand<boolean>("notifications_enabled_set", { enabled }),
  openFilesFolder: () => invokeCommand<void>("open_files_folder"),
  pickDirectory: async (defaultPath?: string | null): Promise<string | null> => {
    if (!isTauriRuntime()) {
      throw {
        code: "not_tauri",
        message: "请在 Tauri 桌面端中选择系统文件夹。",
      };
    }
    const selected = await open({
      directory: true,
      multiple: false,
      defaultPath: defaultPath ?? undefined,
      title: "选择 Mira 文件共享专用目录",
    });
    return typeof selected === "string" ? selected : null;
  },
};
