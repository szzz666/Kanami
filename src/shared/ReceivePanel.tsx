import { Alert, Button, Card, Chip } from "@heroui/react";
import { Check, ShieldOff, X } from "lucide-react";
import type { KanamiApi } from "../useKanami";
import { S } from "../strings";
import Mixer from "./Mixer";
import ModePicker from "./ModePicker";
import PeerList from "./PeerList";

/// 接收面板：设备列表 + 待确认/已授权管理 + 混音台。
export default function ReceivePanel({ k }: { k: KanamiApi }) {
  const sources = k.status.sources;

  return (
    <div className="flex flex-col gap-4">
      <Card>
        <Card.Header>
          <div className="flex w-full flex-wrap items-start justify-between gap-3">
            <div>
              <Card.Title>{S.modeLabel}</Card.Title>
              <Card.Description>{S.modeHint}</Card.Description>
            </div>
            <ModePicker k={k} />
          </div>
        </Card.Header>
      </Card>

      {sources.length > 0 && k.status.playback_failed && (
        <Alert status="danger">
          <Alert.Indicator />
          <Alert.Content>
            <Alert.Title>播放设备出错，本机听不到声音</Alert.Title>
            <Alert.Description>
              请检查音频输出设备是否可用（是否被拔出、或被其它程序独占），必要时重新连接。
            </Alert.Description>
          </Alert.Content>
        </Alert>
      )}

      {k.pending.length > 0 && (
        <Card>
          <Card.Header>
            <div>
              <Card.Title>{S.pendingTitle}</Card.Title>
              <Card.Description>{S.pendingHint}</Card.Description>
            </div>
          </Card.Header>
          <Card.Content className="flex flex-col gap-2">
            {k.pending.map((p) => (
              <div
                key={p.device_id}
                className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-border px-3 py-2"
              >
                <div className="min-w-0">
                  <div className="truncate font-medium">{p.name}</div>
                  <div className="truncate text-xs text-muted">{p.addr}</div>
                </div>
                <div className="flex gap-2">
                  <Button size="sm" onPress={() => void k.approvePeer(p.device_id)}>
                    <Check className="size-4" />
                    {S.pendingApprove}
                  </Button>
                  <Button
                    size="sm"
                    variant="danger-soft"
                    onPress={() => void k.rejectPeer(p.device_id)}
                  >
                    <X className="size-4" />
                    {S.pendingReject}
                  </Button>
                </div>
              </div>
            ))}
          </Card.Content>
        </Card>
      )}

      {k.trusted.length > 0 && (
        <Card>
          <Card.Header>
            <div>
              <Card.Title>{S.trustedTitle}</Card.Title>
              <Card.Description>{S.trustedHint}</Card.Description>
            </div>
          </Card.Header>
          <Card.Content className="flex flex-col gap-2">
            {k.trusted.map((id) => (
              <div
                key={id}
                className="flex items-center justify-between gap-2 rounded-xl border border-border px-3 py-2"
              >
                <span className="truncate font-mono text-xs">{id}</span>
                <Button
                  size="sm"
                  variant="danger-soft"
                  onPress={() => void k.revokePeer(id)}
                >
                  <ShieldOff className="size-4" />
                  {S.trustedRevoke}
                </Button>
              </div>
            ))}
          </Card.Content>
        </Card>
      )}

      <Card>
        <Card.Header>
          <Card.Title>{S.devicesTitle}</Card.Title>
        </Card.Header>
        <Card.Content>
          <PeerList k={k} />
        </Card.Content>
      </Card>

      <Card>
        <Card.Header>
          <div className="flex w-full items-center justify-between gap-3">
            <Card.Title>{S.receiveMixer}</Card.Title>
            <Chip color={sources.length > 0 ? "success" : "default"} size="sm" variant="soft">
              {sources.length} / 8 路
            </Chip>
          </div>
        </Card.Header>
        <Card.Content>
          {sources.length === 0 ? (
            <div className="rounded-xl border border-dashed border-border px-4 py-8 text-center text-sm text-muted">
              <div>{S.receiveEmpty}</div>
              <div className="mt-1 text-xs">{S.receiveEmptyHint}</div>
            </div>
          ) : (
            <Mixer k={k} sources={sources} />
          )}
        </Card.Content>
      </Card>
    </div>
  );
}
