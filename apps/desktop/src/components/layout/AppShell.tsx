import { getCurrentWindow } from "@tauri-apps/api/window";
import { ChevronLeft, Minus, X } from "lucide-react";
import type { ReactNode } from "react";
import { AppIcon } from "@/components/ui/Icon";
import { isTauriRuntime } from "@/services/bridge";
import type { NavTab } from "@/types/mira";

interface AppShellProps {
  activeTab: NavTab;
  onBack: () => void;
  warning?: ReactNode;
  children: ReactNode;
}

const SUBPAGE_TITLE: Record<Exclude<NavTab, "home">, string> = {
  devices: "互联设备与扫描",
  account: "小米账号与证书",
  settings: "同步与系统设置",
  doctor: "连接与网络体检",
};

export function AppShell({ activeTab, onBack, warning, children }: AppShellProps) {
  const isHome = activeTab === "home";

  const handleMinimize = () => {
    if (isTauriRuntime()) {
      void getCurrentWindow().minimize();
    }
  };

  const handleClose = () => {
    if (isTauriRuntime()) {
      void getCurrentWindow().close();
    }
  };

  return (
    <div className="flex h-full min-h-0 flex-col bg-[var(--mira-bg)]">
      {/* Ultra-slim frameless drag strip with quiet corner window buttons */}
      <header
        data-tauri-drag-region
        className="flex h-9 shrink-0 items-center justify-between pr-2 pl-2.5"
      >
        <div
          data-tauri-drag-region
          className="flex min-w-0 flex-1 items-center gap-1"
        >
          {!isHome && (
            <button
              type="button"
              onClick={onBack}
              className="mira-pressable inline-flex cursor-pointer items-center gap-0.5 rounded-lg px-1.5 py-1 text-xs font-medium text-[var(--mira-text-secondary)] hover:bg-black/5 hover:text-[var(--mira-text)] dark:hover:bg-white/8"
            >
              <AppIcon icon={ChevronLeft} className="h-4 w-4" />
              <span>{SUBPAGE_TITLE[activeTab]}</span>
            </button>
          )}
        </div>

        <div className="flex shrink-0 items-center gap-0.5">
          <button
            type="button"
            title="最小化"
            aria-label="最小化窗口"
            onClick={handleMinimize}
            className="mira-pressable flex h-6.5 w-6.5 cursor-pointer items-center justify-center rounded-full text-[var(--mira-text-muted)] hover:bg-black/6 hover:text-[var(--mira-text)] dark:hover:bg-white/10"
          >
            <AppIcon icon={Minus} className="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            title="关闭窗口"
            aria-label="关闭窗口"
            onClick={handleClose}
            className="mira-pressable flex h-6.5 w-6.5 cursor-pointer items-center justify-center rounded-full text-[var(--mira-text-muted)] hover:bg-rose-500 hover:text-white"
          >
            <AppIcon icon={X} className="h-3.5 w-3.5" />
          </button>
        </div>
      </header>

      {warning}

      {/* Main Content */}
      <main className="mira-scroll-clean min-h-0 flex-1 overflow-y-auto px-4 pb-4">
        <div
          key={activeTab}
          className="mira-page-enter mx-auto w-full max-w-[360px] space-y-3"
        >
          {children}
        </div>
      </main>
    </div>
  );
}
