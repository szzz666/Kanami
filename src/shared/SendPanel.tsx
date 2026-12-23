import { useMemo } from "react";
import { Alert, Button, Card, Label, ListBox, Select } from "@heroui/react";
import { Play, Square } from "lucide-react";
import type { KanamiApi } from "../useKanami";
import { S } from "../strings";
import ModePicker from "./ModePicker";
import PairingCard from "./PairingCard";

function Stat({ label, value, danger }: { label: string; value: number; danger?: boolean }) {
  return (
    <div className="rounded-xl bg-surface-secondary px-3 py-2.5">
      <div className="text-xs text-muted">{label}</div>
      <div className={`text-xl font-semibold tabular-nums ${danger ? "text-danger" : ""}`}>
        {value}
      </div>
    </div>
  );
}

/// 发送面板：选音源、起停、看推给了谁，以及 PIN 配对加密。
export default function SendPanel({ k }: { k: KanamiApi }) {
  const running = k.status.sending;
  const targets = useMemo(
    () => k.peers.filter((p) => p.role === "Player" || p.role === "Both"),
    [k.peers],
  );

  return (
    <div className="flex flex-col gap-4">
      <Card>
        <Card.Header>
          <div className="flex flex-wrap items-start justify-between gap-3">
            <div>
              <Card.Title>{S.sendTitle}</Card.Title>
              <Card.Description>{S.modeHint}</Card.Description>
            </div>
            <ModePicker k={k} />
          </div>
        </Card.Header>
        <Card.Content className="flex flex-col gap-4">
          {running && k.status.capture_failed && (
            <Alert status="danger">
              <Alert.Indicator />
              <Alert.Content>
                <Alert.Title>采集出错，对方收不到声音</Alert.Title>
                <Alert.Description>
                  请检查音频设备是否被其它程序占用，或权限是否已授予，然后重新开始发送。
                </Alert.Description>
              </Alert.Content>
            </Alert>
          )}

          {k.platform && k.platform.notes.length > 0 && (
            <Alert status="accent">
              <Alert.Indicator />
              <Alert.Content>
                <Alert.Title>平台说明</Alert.Title>
                <Alert.Description>
                  <ul className="mt-1 list-inside list-disc space-y-0.5 text-xs">
                    {k.platform.notes.map((n, i) => (
                      <li key={i}>{n}</li>
                    ))}
                  </ul>
                </Alert.Description>
              </Alert.Content>
            </Alert>
          )}

          <Select
            className="w-full"
            fullWidth
            isDisabled={running}
            placeholder={S.sendSource}
            value={k.selectedSource || null}
            onChange={(value) => {
              if (value !== null && !Array.isArray(value)) k.setSelectedSource(String(value));
            }}
          >
            <Label>{S.sendSource}</Label>
            <Select.Trigger>
              <Select.Value />
              <Select.Indicator />
            </Select.Trigger>
            <Select.Popover>
              <ListBox>
                {k.sources.map((s) => {
                  const text = `${s.name} · ${s.sample_rate}Hz ${s.channels}ch`;
                  return (
                    <ListBox.Item key={s.id} id={s.id} textValue={text}>
                      {text}
                      <ListBox.ItemIndicator />
                    </ListBox.Item>
                  );
                })}
              </ListBox>
            </Select.Popover>
          </Select>

          {k.selectedSource === "system" && (
            <Alert status="accent">
              <Alert.Indicator />
              <Alert.Content>
                <Alert.Title>{S.systemAudioHint}</Alert.Title>
              </Alert.Content>
            </Alert>
          )}

          {k.busy && k.selectedSource === "system" && !running && (
            <p className="text-xs text-muted">{S.waitingAuth}</p>
          )}

          {k.platform && !k.platform.process_exclusion && (
            <Alert status="warning">
              <Alert.Indicator />
              <Alert.Content>
                <Alert.Title>本机同时收发时可能产生回授</Alert.Title>
                <Alert.Description>
                  当前平台不支持采集时排除本进程。建议戴耳机，或关闭本机的接收功能。
                </Alert.Description>
              </Alert.Content>
            </Alert>
          )}

          {running && (
            <div className="grid grid-cols-3 gap-3">
              <Stat label="编码帧" value={k.status.outgoing_frames} />
              <Stat
                label="发出包"
                value={k.status.packets_sent}
                danger={k.status.outgoing_frames > 0 && k.status.packets_sent === 0}
              />
              <Stat label="音频端口" value={k.status.audio_port} />
            </div>
          )}

          <Button
            fullWidth
            isPending={k.busy}
            isDisabled={!running && !k.selectedSource}
            variant={running ? "danger" : "primary"}
            onPress={running ? () => void k.stopSending() : () => void k.startSending()}
          >
            {running ? <Square className="size-4" /> : <Play className="size-4" />}
            {running ? S.sendStop : S.sendStart}
          </Button>
        </Card.Content>
      </Card>

      <PairingCard k={k} />

      <Card>
        <Card.Header>
          <div>
            <Card.Title>{S.sendTargets}</Card.Title>
            <Card.Description>{S.sendTargetsHint}</Card.Description>
          </div>
        </Card.Header>
        <Card.Content>
          {targets.length === 0 ? (
            <div className="rounded-xl border border-dashed border-border px-4 py-8 text-center text-sm text-muted">
              {S.sendTargetsEmpty}
            </div>
          ) : (
            <div className="flex flex-col gap-2">
              {targets.map((p) => (
                <div
                  key={p.device_id}
                  className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-border px-3 py-2"
                >
                  <span className="font-medium">{p.name}</span>
                  <span className="text-xs text-muted">
                    {p.mode} · {p.addr}
                  </span>
                </div>
              ))}
            </div>
          )}
        </Card.Content>
      </Card>
    </div>
  );
}
