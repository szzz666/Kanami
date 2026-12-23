import { useState } from "react";
import { Button } from "@heroui/react";
import { Headphones, Send, Settings } from "lucide-react";
import type { KanamiApi } from "../useKanami";
import { S } from "../strings";
import ErrorBanner from "../shared/ErrorBanner";
import PendingModal from "../shared/PendingModal";
import ReceivePanel from "../shared/ReceivePanel";
import SendPanel from "../shared/SendPanel";
import SettingsPanel from "../shared/SettingsPanel";
import StatusBar from "../shared/StatusBar";

const TABS = [
  { key: "send", label: S.navSend, icon: Send },
  { key: "receive", label: S.navReceive, icon: Headphones },
  { key: "settings", label: S.navSettings, icon: Settings },
] as const;

type TabKey = (typeof TABS)[number]["key"];

/// 桌面端主界面：侧边导航 + 顶部常驻状态条 + 共享面板。
export default function DesktopApp({ k }: { k: KanamiApi }) {
  const [tab, setTab] = useState<TabKey>("send");

  return (
    <div className="flex h-dvh w-full overflow-hidden bg-background text-foreground">
      <aside className="flex w-56 shrink-0 flex-col gap-6 border-r border-separator bg-surface p-4">
        <div>
          <h1 className="text-xl font-semibold">{S.appName}</h1>
          <p className="mt-0.5 text-xs text-muted">{S.tagline}</p>
        </div>
        <nav className="flex flex-col gap-1">
          {TABS.map((t) => (
            <Button
              key={t.key}
              className="justify-start"
              fullWidth
              variant={tab === t.key ? "secondary" : "ghost"}
              onPress={() => setTab(t.key)}
            >
              <t.icon className="size-4" />
              {t.label}
            </Button>
          ))}
        </nav>
      </aside>

      <div className="flex min-w-0 flex-1 flex-col">
        <StatusBar k={k} />
        <main className="flex-1 overflow-y-auto p-5">
          <div className="mx-auto w-full max-w-3xl">
            <ErrorBanner k={k} />
            {tab === "send" && <SendPanel k={k} />}
            {tab === "receive" && <ReceivePanel k={k} />}
            {tab === "settings" && <SettingsPanel k={k} />}
          </div>
        </main>
      </div>

      <PendingModal k={k} />
    </div>
  );
}
