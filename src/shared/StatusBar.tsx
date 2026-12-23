import { Chip, Tooltip } from "@heroui/react";
import type { KanamiApi } from "../useKanami";
import { S } from "../strings";

function StatusDot({ on }: { on: boolean }) {
  return (
    <span
      className={`inline-block size-2 rounded-full ${
        on ? "bg-success ring-4 ring-success/15" : "bg-default-foreground/25"
      }`}
    />
  );
}

/// 常驻状态条：一眼看到发送与接收的全局状态。
export default function StatusBar({ k }: { k: KanamiApi }) {
  const { sending, receiving, source_count: sources, mode, audio_port } = k.status;
  return (
    <header className="flex h-12 shrink-0 items-center gap-4 border-b border-separator bg-surface px-5 text-sm">
      <Tooltip delay={300}>
        <span className="font-semibold">{k.status.self_name || S.commonLoading}</span>
        <Tooltip.Content>本机设备名</Tooltip.Content>
      </Tooltip>
      <span className="flex items-center gap-1.5">
        <StatusDot on={sending} />
        <span className={sending ? "" : "text-muted"}>{sending ? S.sendRunning : S.sendIdle}</span>
      </span>
      <span className="flex items-center gap-1.5">
        <StatusDot on={receiving} />
        <span className={receiving ? "" : "text-muted"}>
          {receiving ? `${S.receiveRunning} · ${sources} 路` : S.receiveIdle}
        </span>
      </span>
      <Chip color="accent" size="sm" variant="soft">
        {mode}
      </Chip>
      {audio_port > 0 && <span className="text-xs text-muted">音频端口 {audio_port}</span>}
      <div className="flex-1" />
      {k.platform && (
        <span className="text-xs text-muted">
          {k.platform.platform} · v{k.platform.version}
        </span>
      )}
    </header>
  );
}
