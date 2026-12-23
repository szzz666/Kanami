import { Button, Card, Chip, Switch } from "@heroui/react";
import { RefreshCw } from "lucide-react";
import type { KanamiApi } from "../useKanami";
import { S } from "../strings";

/// PIN 配对加密设置。开启后播放端必须输入显示的 4 位配对码才能接入。
export default function PairingCard({ k }: { k: KanamiApi }) {
  const pairing = k.pairing;
  const enabled = pairing?.enabled ?? false;

  return (
    <Card>
      <Card.Header>
        <div className="flex items-start justify-between gap-3">
          <div className="min-w-0">
            <Card.Title>{S.pairingTitle}</Card.Title>
            <Card.Description>{S.pairingHint}</Card.Description>
          </div>
          <Chip color={enabled ? "success" : "default"} size="sm" variant="soft">
            {enabled ? S.pairingOn : S.pairingOff}
          </Chip>
        </div>
      </Card.Header>
      <Card.Content className="flex flex-col gap-4">
        <Switch
          isSelected={enabled}
          onChange={(selected) => void k.setPairing(selected)}
        >
          <Switch.Content>
            <Switch.Control>
              <Switch.Thumb />
            </Switch.Control>
            {S.pairingEnable}
          </Switch.Content>
        </Switch>
        {pairing && (
          <div className="flex flex-wrap items-center gap-4">
            <div className="flex flex-col gap-1">
              <span className="text-xs text-muted">{S.pairingPinLabel}</span>
              <span className="font-mono text-2xl font-semibold tracking-[0.35em]">
                {pairing.pin}
              </span>
            </div>
            <Button size="sm" variant="secondary" onPress={() => void k.rotatePairingPin()}>
              <RefreshCw className="size-4" />
              {S.pairingRotate}
            </Button>
          </div>
        )}
      </Card.Content>
    </Card>
  );
}
