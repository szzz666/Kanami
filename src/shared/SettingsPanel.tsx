import { Button, Card, Chip, toast } from "@heroui/react";
import { CircleCheck, CircleX, Copy } from "lucide-react";
import type { ReactNode } from "react";
import type { KanamiApi } from "../useKanami";
import { S } from "../strings";

async function copy(text: string) {
  try {
    await navigator.clipboard.writeText(text);
    toast.success("已复制");
  } catch {
    toast.warning("复制失败，请手动选择文本");
  }
}

function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-2 py-2">
      <span className="text-sm text-muted">{label}</span>
      <div className="text-sm">{children}</div>
    </div>
  );
}

function Capability({ ok, label }: { ok: boolean; label: string }) {
  return (
    <span className="flex items-center gap-2">
      {ok ? (
        <CircleCheck className="size-4 text-success" />
      ) : (
        <CircleX className="size-4 text-danger" />
      )}
      <span>{label}</span>
      <Chip color={ok ? "success" : "default"} size="sm" variant="soft">
        {ok ? S.commonSupported : S.commonUnsupported}
      </Chip>
    </span>
  );
}

/// 设置面板：平台能力、本机信息。
export default function SettingsPanel({ k }: { k: KanamiApi }) {
  const p = k.platform;

  return (
    <div className="flex flex-col gap-4">
      <Card>
        <Card.Header>
          <Card.Title>{S.settingsPlatform}</Card.Title>
        </Card.Header>
        <Card.Content className="divide-y divide-separator">
          {p ? (
            <>
              <Row label="平台">{p.platform}</Row>
              <Row label="版本">{p.version}</Row>
              <Row label="系统声音采集">
                <Capability ok={p.system_audio_capture} label="能否抓取系统输出" />
              </Row>
              <Row label="排除本进程">
                <Capability ok={p.process_exclusion} label="能否避免本机回授" />
              </Row>
              <Row label="后台播放">
                <Capability ok={p.background_playback} label="锁屏/切后台能否继续" />
              </Row>
            </>
          ) : (
            <p className="py-2 text-sm text-muted">{S.commonLoading}</p>
          )}
        </Card.Content>
      </Card>

      {p && p.notes.length > 0 && (
        <Card>
          <Card.Header>
            <Card.Title>{S.settingsNotes}</Card.Title>
          </Card.Header>
          <Card.Content>
            <ul className="list-inside list-disc space-y-1 text-sm text-muted">
              {p.notes.map((n, i) => (
                <li key={i}>{n}</li>
              ))}
            </ul>
          </Card.Content>
        </Card>
      )}

      <Card>
        <Card.Header>
          <Card.Title>本机信息</Card.Title>
        </Card.Header>
        <Card.Content className="divide-y divide-separator">
          {k.local ? (
            <>
              <Row label="设备名">{k.local.name}</Row>
              <Row label="设备 ID">
                <span className="flex items-center gap-2">
                  <span className="font-mono text-xs">{k.local.device_id}</span>
                  <Button
                    isIconOnly
                    aria-label="复制设备 ID"
                    size="sm"
                    variant="tertiary"
                    onPress={() => void copy(k.local!.device_id)}
                  >
                    <Copy className="size-4" />
                  </Button>
                </span>
              </Row>
              <Row label="局域网地址">
                {k.local.addresses.length > 0 ? (
                  <span className="flex flex-wrap justify-end gap-2">
                    {k.local.addresses.map((a) => (
                      <Button
                        key={a}
                        size="sm"
                        variant="tertiary"
                        onPress={() => void copy(a)}
                      >
                        <span className="font-mono text-xs">{a}</span>
                        <Copy className="size-3.5" />
                      </Button>
                    ))}
                  </span>
                ) : (
                  <span className="text-muted">未检测到</span>
                )}
              </Row>
              <Row label="音频端口">{k.local.audio_port || "未启动"}</Row>
              <Row label="信令端口">{k.local.signal_port || "未启动"}</Row>
            </>
          ) : (
            <p className="py-2 text-sm text-muted">{S.commonLoading}</p>
          )}
        </Card.Content>
      </Card>
    </div>
  );
}
