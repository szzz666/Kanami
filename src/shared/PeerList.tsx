import { useState } from "react";
import { Button, Chip, Input, Label, toast } from "@heroui/react";
import { Link2, Plus, RefreshCw, Trash2, Unlink } from "lucide-react";
import type { KanamiApi } from "../useKanami";
import { S } from "../strings";

/// 设备列表：手动添加、扫描、填写配对码、连接/断开/移除。
export default function PeerList({ k }: { k: KanamiApi }) {
  const [addr, setAddr] = useState("");
  const [adding, setAdding] = useState(false);
  const [pin, setPin] = useState("");

  const submitManual = () => {
    const value = addr.trim();
    if (!value) {
      toast.warning("请填写地址");
      return;
    }
    void k.addPeerManual(value);
    setAddr("");
    setAdding(false);
  };

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-col gap-1">
        <Label htmlFor="receive-pin">{S.pairingReceivePinLabel}</Label>
        <div className="flex flex-wrap items-center gap-3">
          <Input
            id="receive-pin"
            className="w-36"
            inputMode="numeric"
            maxLength={4}
            placeholder={S.pairingReceivePinPlaceholder}
            value={pin}
            onChange={(e) => setPin(e.target.value.replace(/\D/g, "").slice(0, 4))}
          />
          <span className="text-xs text-muted">{S.pairingReceivePinHint}</span>
        </div>
      </div>

      <div className="flex flex-wrap items-center gap-2">
        {adding && (
          <Input
            aria-label={S.devicesManualPlaceholder}
            className="w-full sm:w-56"
            placeholder={S.devicesManualPlaceholder}
            value={addr}
            onChange={(e) => setAddr(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") submitManual();
            }}
          />
        )}
        <Button size="sm" variant="secondary" onPress={() => (adding ? submitManual() : setAdding(true))}>
          <Plus className="size-4" />
          {S.devicesAddManual}
        </Button>
        <Button size="sm" variant="secondary" isPending={k.scanning} onPress={() => void k.scan()}>
          <RefreshCw className="size-4" />
          {k.scanning ? S.devicesScanning : S.devicesScan}
        </Button>
      </div>

      {k.peers.length === 0 ? (
        <div className="rounded-xl border border-dashed border-border px-4 py-10 text-center text-sm text-muted">
          {S.devicesEmpty}
        </div>
      ) : (
        <div className="flex flex-col gap-2">
          {k.peers.map((p) => {
            const connected = k.status.sources.some((s) => s.device_id === p.device_id);
            return (
              <div
                key={p.device_id}
                className="flex flex-wrap items-center gap-3 rounded-xl border border-border bg-surface px-3 py-2.5"
              >
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="truncate font-medium">{p.name}</span>
                    <Chip color="accent" size="sm" variant="soft">
                      {p.mode}
                    </Chip>
                    {connected && (
                      <Chip color="success" size="sm" variant="soft">
                        已连接
                      </Chip>
                    )}
                  </div>
                  <div className="mt-0.5 flex flex-wrap gap-x-3 text-xs text-muted">
                    <span>{p.via}</span>
                    <span>{p.addr}</span>
                    <span>音频 {p.audio_port}</span>
                  </div>
                </div>
                <div className="flex shrink-0 items-center gap-2">
                  {connected ? (
                    <Button
                      size="sm"
                      variant="danger-soft"
                      onPress={() => void k.disconnectPeer(p.device_id)}
                    >
                      <Unlink className="size-4" />
                      {S.devicesDisconnect}
                    </Button>
                  ) : (
                    <Button
                      size="sm"
                      isPending={k.busy}
                      onPress={() => void k.connectToPeer(p.device_id, pin)}
                    >
                      <Link2 className="size-4" />
                      {S.devicesConnect}
                    </Button>
                  )}
                  <Button
                    isIconOnly
                    aria-label="移除这台设备"
                    size="sm"
                    variant="tertiary"
                    onPress={() => void k.removePeer(p.device_id)}
                  >
                    <Trash2 className="size-4" />
                  </Button>
                </div>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
