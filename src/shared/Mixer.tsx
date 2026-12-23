import { Button, Label, Slider, Switch } from "@heroui/react";
import type { IncomingSourceDto } from "../api";
import type { KanamiApi } from "../useKanami";

/// 混音台：每一路独立音量/静音/独奏，并显示缓冲、端到端延迟与丢包。
export default function Mixer({ k, sources }: { k: KanamiApi; sources: IncomingSourceDto[] }) {
  return (
    <div className="flex flex-col divide-y divide-separator">
      {sources.map((s) => (
        <div key={s.stream_id} className="flex flex-col gap-3 py-4 first:pt-0 last:pb-0">
          <div className="flex items-start gap-2.5">
            <span
              className={`mt-1.5 inline-block size-2 shrink-0 rounded-full ${
                s.active ? "bg-success" : "bg-default-foreground/25"
              }`}
            />
            <div className="min-w-0 flex-1">
              <div className="flex flex-wrap items-center gap-2">
                <span className="truncate font-medium">{s.name}</span>
                <span className="text-xs text-muted">{s.mode}</span>
              </div>
              <div className="mt-0.5 flex flex-wrap gap-x-2 gap-y-0.5 text-xs text-muted">
                <span>
                  缓冲 <span className="font-semibold tabular-nums text-foreground">{s.buffer_ms}ms</span>
                </span>
                <span>·</span>
                <span>
                  延迟{" "}
                  {s.synced ? (
                    <span className="font-semibold tabular-nums text-foreground">{s.latency_ms}ms</span>
                  ) : (
                    <span>同步中</span>
                  )}
                </span>
                <span>·</span>
                <span>包 {s.packets}</span>
                <span>·</span>
                <span>丢 {s.lost}</span>
                {s.underruns > 0 && (
                  <>
                    <span>·</span>
                    <span className="text-danger">断续 {s.underruns}</span>
                  </>
                )}
              </div>
            </div>
          </div>
          <div className="flex flex-wrap items-center gap-x-4 gap-y-2 pl-5">
            <Slider
              aria-label={`${s.name} 音量`}
              className="w-40"
              maxValue={200}
              minValue={0}
              step={1}
              value={Math.round(s.gain * 100)}
              onChange={(next) => {
                const v = Array.isArray(next) ? next[0] : next;
                void k.setSourceVolume(s.stream_id, v / 100);
              }}
            >
              <Slider.Track>
                <Slider.Fill />
                <Slider.Thumb />
              </Slider.Track>
            </Slider>
            <Switch
              size="sm"
              isSelected={s.muted}
              onChange={(muted) => void k.setSourceMuted(s.stream_id, muted)}
            >
              <Switch.Content>
                <Switch.Control>
                  <Switch.Thumb />
                </Switch.Control>
                <Label className="text-xs">{s.muted ? "静音" : "发声"}</Label>
              </Switch.Content>
            </Switch>
            <Button
              size="sm"
              variant={s.solo ? "primary" : "secondary"}
              onPress={() => void k.setSourceSolo(s.stream_id, !s.solo)}
            >
              {s.solo ? "独奏中" : "独奏"}
            </Button>
          </div>
        </div>
      ))}
    </div>
  );
}
