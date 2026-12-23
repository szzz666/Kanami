import { ToggleButton, ToggleButtonGroup } from "@heroui/react";
import type { KanamiApi } from "../useKanami";
import { S } from "../strings";

const MODES = [
  { key: "标准", label: S.modeStandard },
  { key: "低延迟", label: S.modeLowLatency },
  { key: "高音质", label: S.modeHighQuality },
];

/// 三档模式选择。模式由播放端决定，音源端可降级。
export default function ModePicker({ k, fullWidth }: { k: KanamiApi; fullWidth?: boolean }) {
  return (
    <ToggleButtonGroup
      aria-label={S.modeLabel}
      disallowEmptySelection
      fullWidth={fullWidth}
      selectedKeys={new Set([k.mode])}
      selectionMode="single"
      size="sm"
      onSelectionChange={(keys) => {
        const key = [...keys][0];
        if (key !== undefined) void k.setMode(String(key));
      }}
    >
      {MODES.map((m, i) => (
        <ToggleButton key={m.key} id={m.key}>
          {i > 0 && <ToggleButtonGroup.Separator />}
          {m.label}
        </ToggleButton>
      ))}
    </ToggleButtonGroup>
  );
}
