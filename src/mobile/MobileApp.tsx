import { useState } from "react";
import { Button, Chip } from "@heroui/react";
import { Headphones, Send, Settings } from "lucide-react";
import type { KanamiApi } from "../useKanami";
import { S } from "../strings";
import ErrorBanner from "../shared/ErrorBanner";
import PendingModal from "../shared/PendingModal";
import ReceivePanel from "../shared/ReceivePanel";
import SendPanel from "../shared/SendPanel";
import SettingsPanel from "../shared/SettingsPanel";

const TABS = [
  { key: "send", label: S.navSend, icon: Send },
  { key: "receive", label: S.navReceive, icon: Headphones },
  { key: "settings", label: S.navSettings, icon: Settings },
] as const;

type TabKey = (typeof TABS)[number]["key"];

/// 移动端主界面：顶部状态 + 底部三 Tab + 共享面板。
export default function MobileApp({ k }: { k: KanamiApi }) {
  const [tab, setTab] = useState<TabKey>("send");

  return (
    <div className="safe-top flex h-dvh flex-col bg-background text-foreground">
      <header className="flex items-center justify-between gap-2 border-b border-separator bg-surface px-4 py-3">
        <div className="min-w-0">
          <div className="flex items-baseline gap-2">
            <span className="text-lg font-semibold">{S.appName}</span>
            <span className="truncate text-xs text-muted">{k.status.self_name}</span>
          </div>
          <div className="mt-1 flex gap-3 text-xs">
            <span className={k.status.sending ? "text-success" : "text-muted"}>
              ● {k.status.sending ? S.sendRunning : S.sendIdle}
            </span>
            <span className={k.status.receiving ? "text-success" : "text-muted"}>
              ●{" "}
              {k.status.receiving
                ? `${S.receiveRunning} ${k.status.source_count} 路`
                : S.receiveIdle}
            </span>
          </div>
        </div>
        <Chip color="accent" size="sm" variant="soft">
          {k.status.mode}
        </Chip>
      </header>

      <main className="flex-1 overflow-y-auto px-4 pt-3 pb-28">
        <ErrorBanner k={k} />
        {tab === "send" && <SendPanel k={k} />}
        {tab === "receive" && <ReceivePanel k={k} />}
        {tab === "settings" && <SettingsPanel k={k} />}
      </main>

      <nav className="fixed inset-x-0 bottom-0 z-40 flex gap-1 border-t border-separator bg-surface/95 px-2 pt-1 pb-[env(safe-area-inset-bottom)] backdrop-blur">
        {TABS.map((t) => (
          <Button
            key={t.key}
            className="flex-1 flex-col gap-0.5"
            size="sm"
            variant={tab === t.key ? "secondary" : "ghost"}
            onPress={() => setTab(t.key)}
          >
            <t.icon className="size-4" />
            <span className="text-[11px]">{t.label}</span>
          </Button>
        ))}
      </nav>

      <PendingModal k={k} />
    </div>
  );
}
