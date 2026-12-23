// 共享业务状态。
//
// 桌面与移动两套外壳都从这里取数据，
// 组件只负责画，不负责取——这样换界面不用重写业务。

import { useCallback, useEffect, useRef, useState } from "react";
import {
  api,
  inTauri,
  onStatus,
  onTrayToggleSend,
  type CaptureSourceDto,
  type LocalInfo,
  type PairingInfo,
  type PeerDto,
  type PendingRequest,
  type PlatformInfo,
  type StatusSnapshot,
} from "./api";

const EMPTY_STATUS: StatusSnapshot = {
  sending: false,
  capture_failed: false,
  capture_frames: 0,
  playback_failed: false,
  playback_callbacks: 0,
  packets_sent: 0,
  bytes_sent: 0,
  receiving: false,
  source_count: 0,
  outgoing_frames: 0,
  mode: "标准",
  sources: [],
  self_id: "",
  self_name: "",
  audio_port: 0,
  signal_port: 0,
  uptime_secs: 0,
};

export interface KanamiState {
  ready: boolean;
  error: string | null;
  status: StatusSnapshot;
  platform: PlatformInfo | null;
  sources: CaptureSourceDto[];
  peers: PeerDto[];
  local: LocalInfo | null;
  pending: PendingRequest[];
  /** 已授权（永久允许接入）的设备 ID。 */
  trusted: string[];
  pairing: PairingInfo | null;
  scanning: boolean;
  busy: boolean;
  selectedSource: string;
  mode: string;
}

export function useKanami() {
  const [state, setState] = useState<KanamiState>({
    ready: false,
    error: null,
    status: EMPTY_STATUS,
    platform: null,
    sources: [],
    peers: [],
    local: null,
    pending: [],
    trusted: [],
    pairing: null,
    scanning: false,
    busy: false,
    selectedSource: "",
    mode: "标准",
  });

  const mounted = useRef(true);

  const patch = useCallback((p: Partial<KanamiState>) => {
    if (mounted.current) setState((s) => ({ ...s, ...p }));
  }, []);

  const setError = useCallback(
    (e: unknown) => {
      const msg = e instanceof Error ? e.message : String(e);
      patch({ error: msg, busy: false });
    },
    [patch],
  );

  // 初始加载
  useEffect(() => {
    mounted.current = true;

    if (!inTauri()) {
      patch({ ready: true, error: "当前在浏览器里打开，后端不可用。请用 Tauri 应用运行。" });
      return () => {
        mounted.current = false;
      };
    }

    (async () => {
      try {
        const [platform, sources, local, status, pairing] = await Promise.all([
          api.platformInfo(),
          api.captureSources(),
          api.localInfo(),
          api.status(),
          api.pairingInfo(),
        ]);
        const defaultSource = sources.find((s) => s.is_default)?.id ?? sources[0]?.id ?? "";
        patch({
          ready: true,
          platform,
          sources,
          local,
          status,
          pairing,
          selectedSource: defaultSource,
          mode: status.mode,
        });
      } catch (e) {
        setError(e);
        patch({ ready: true });
      }
    })();

    return () => {
      mounted.current = false;
    };
  }, [patch, setError]);

  // 订阅状态推送
  useEffect(() => {
    if (!inTauri()) return;
    let unlisten: (() => void) | undefined;
    onStatus((s) => {
      if (!mounted.current) return;
      // 与上一份状态合并，而不是整体替换。
      //
      // 实测在 Android 上，事件 payload 偶尔会缺字段（只到了部分键），
      // 整体替换会让 sources 变 undefined，界面直接崩成 0/8 并且
      // 再也不恢复——因为后续每个事件都只带部分字段。
      // 合并能保证任何一种 payload 都不会把已有数据打回空白。
      setState((prev) => {
        const next: typeof prev.status = { ...EMPTY_STATUS, ...prev.status, ...s };
        // 数组字段单独兜底：undefined 或非数组都退回上一份
        if (!Array.isArray(next.sources)) {
          next.sources = prev.status.sources;
        }
        if (typeof next.source_count !== "number") {
          next.source_count = next.sources.length;
        }
        return { ...prev, status: next, mode: next.mode || prev.mode };
      });
    })
      .then((fn) => {
        unlisten = fn;
      })
      .catch(() => {});
    return () => unlisten?.();
  }, []);

  // 周期性拉一次完整状态。
  //
  // 事件推送是主要来源，但它有两个问题：
  // 1. 后端可能在前端挂载**之后**才改变状态——比如进程被系统回收后
  //    重启，自动恢复发送要等采集起来（数秒）。前端首帧拉到的是
  //    「未在发送」，之后如果没有新事件，界面就一直停在错的状态。
  // 2. 事件在 Android WebView 上偶尔会丢。
  //
  // 3 秒一轮，代价很小（一次 IPC + 一个几百字节的 JSON），
  // 换来的是界面永远不会长期显示错误状态。
  useEffect(() => {
    if (!inTauri()) return;
    const timer = setInterval(() => {
      if (!mounted.current) return;
      api
        .status()
        .then((s) => {
          if (!mounted.current) return;
          setState((prev) => {
            const next: typeof prev.status = { ...EMPTY_STATUS, ...prev.status, ...s };
            if (!Array.isArray(next.sources)) next.sources = prev.status.sources;
            if (typeof next.source_count !== "number") next.source_count = next.sources.length;
            return { ...prev, status: next, mode: next.mode || prev.mode };
          });
        })
        .catch(() => {
          /* 后端暂时不可用时忽略 */
        });
    }, 3000);
    return () => clearInterval(timer);
  }, []);

  // 轮询授权相关的状态：待确认请求 + 已授权名单。
  //
  // 两者一起拉：它们都是「谁能接入本机」的状态，
  // 用户批准一个设备时两边的变化是联动的（待确认少一个、已授权多一个）。
  // 分开拉容易看到中间态。
  useEffect(() => {
    if (!inTauri()) return;
    const tick = async () => {
      try {
        const [pending, trusted] = await Promise.all([
          api.pendingRequests(),
          api.trustedPeers(),
        ]);
        if (!mounted.current) return;
        setState((prev) => {
          const samePending =
            prev.pending.length === pending.length &&
            prev.pending.every((p, i) => p.device_id === pending[i].device_id);
          const sameTrusted =
            prev.trusted.length === trusted.length &&
            prev.trusted.every((t, i) => t === trusted[i]);
          if (samePending && sameTrusted) return prev;
          return { ...prev, pending, trusted };
        });
      } catch {
        /* 后端还没起来时忽略 */
      }
    };
    // 立刻跑一次，不然头 1.5 秒列表是空的
    tick();
    const timer = setInterval(tick, 1500);
    return () => clearInterval(timer);
  }, []);

  const refreshPeers = useCallback(async () => {
    try {
      const peers = await api.peers();
      patch({ peers });
    } catch (e) {
      setError(e);
    }
  }, [patch, setError]);

  // 定期刷新设备列表
  useEffect(() => {
    if (!inTauri()) return;
    refreshPeers();
    const timer = setInterval(refreshPeers, 2000);
    return () => clearInterval(timer);
  }, [refreshPeers]);

  const scan = useCallback(async () => {
    patch({ scanning: true });
    try {
      const peers = await api.scanPeers();
      patch({ peers, scanning: false });
    } catch (e) {
      setError(e);
      patch({ scanning: false });
    }
  }, [patch, setError]);

  const pullStatus = useCallback(async () => {
    try {
      const status = await api.status();
      if (!mounted.current) return;
      setState((prev) => ({ ...prev, status, mode: status.mode || prev.mode }));
    } catch {
      /* 后端还没起来时忽略 */
    }
  }, []);

  const startSending = useCallback(async () => {
    patch({ busy: true, error: null });
    try {
      await api.startSending(state.selectedSource);
      patch({ busy: false });
      // 主动拉一次状态。
      //
      // 系统声音要等用户在 MediaProjection 对话框里点允许才真正开始，
      // 这段时间可能十几秒。光靠事件推送，界面会一直显示「未在发送」，
      // 用户以为没生效就会重复点。
      await pullStatus();
    } catch (e) {
      setError(e);
    }
  }, [patch, setError, state.selectedSource, pullStatus]);

  const stopSending = useCallback(async () => {
    patch({ busy: true, error: null });
    try {
      await api.stopSending();
      patch({ busy: false });
      await pullStatus();
    } catch (e) {
      setError(e);
    }
  }, [patch, setError, pullStatus]);

  // 托盘菜单切换发送
  useEffect(() => {
    if (!inTauri()) return;
    let unlisten: (() => void) | undefined;
    onTrayToggleSend(() => {
      setState((prev) => {
        if (prev.status.sending) {
          api.stopSending().catch(setError);
        } else {
          api.startSending(prev.selectedSource).catch(setError);
        }
        return prev;
      });
    })
      .then((fn) => {
        unlisten = fn;
      })
      .catch(() => {});
    return () => unlisten?.();
  }, [setError]);



  const setMode = useCallback(
    async (mode: string) => {
      try {
        await api.setMode(mode);
        patch({ mode });
        // 模式影响每一路接收的缓冲水位，必须重新拉状态，
        // 否则混音台里还显示上一档的「缓冲 40ms / 标准」。
        await pullStatus();
      } catch (e) {
        setError(e);
      }
    },
    [patch, setError, pullStatus],
  );

  const addPeerManual = useCallback(
    async (addr: string) => {
      try {
        await api.addPeerManual(addr);
        await refreshPeers();
      } catch (e) {
        setError(e);
      }
    },
    [refreshPeers, setError],
  );

  const removePeer = useCallback(
    async (deviceId: string) => {
      try {
        await api.removePeer(deviceId);
        await refreshPeers();
      } catch (e) {
        setError(e);
      }
    },
    [refreshPeers, setError],
  );

  /// 主动拉一次状态。
  ///
  /// 不依赖 kanami://status 事件：实测在 Android WebView 里，
  /// 事件偶尔会丢失或只带部分字段，界面就会一直停在
  /// 「未在接收 / 0/8」，而后端其实已经有音源在跑。
  /// 每个会改变状态的操作之后都主动拉一次，事件只当锦上添花。

  const connectToPeer = useCallback(
    async (deviceId: string, pin?: string) => {
      patch({ busy: true, error: null });
      try {
        await api.connectToPeer(deviceId, pin);
        patch({ busy: false });
        // 连上之后立刻拉状态：混音台要马上显示出这一路
        await pullStatus();
      } catch (e) {
        setError(e);
      }
    },
    [patch, setError, pullStatus],
  );

  const disconnectPeer = useCallback(
    async (deviceId: string) => {
      try {
        await api.disconnectPeer(deviceId);
        await pullStatus();
      } catch (e) {
        setError(e);
      }
    },
    [setError],
  );

  const approvePeer = useCallback(
    async (deviceId: string) => {
      try {
        await api.approvePeer(deviceId);
        patch({ pending: state.pending.filter((p) => p.device_id !== deviceId) });
      } catch (e) {
        setError(e);
      }
    },
    [patch, setError, state.pending],
  );

  /// 刷新已授权名单。
  const refreshTrusted = useCallback(async () => {
    try {
      const trusted = await api.trustedPeers();
      if (mounted.current) patch({ trusted });
    } catch {
      /* 后端还没起来时忽略 */
    }
  }, [patch]);

  /// 撤销对某台设备的授权。
  ///
  /// 之前只有「允许」没有「撤销」：一旦同意过，那台设备就永久有访问权，
  /// 用户没有反悔的途径。这是个真实的隐私缺口。
  const revokePeer = useCallback(
    async (deviceId: string) => {
      try {
        await api.revokePeer(deviceId);
        await refreshTrusted();
        await pullStatus();
      } catch (e) {
        setError(e);
      }
    },
    [setError, refreshTrusted, pullStatus],
  );

  const rejectPeer = useCallback(
    async (deviceId: string) => {
      try {
        await api.rejectPeer(deviceId);
        patch({ pending: state.pending.filter((p) => p.device_id !== deviceId) });
      } catch (e) {
        setError(e);
      }
    },
    [patch, setError, state.pending],
  );

  // 混音台三个控制之后都要重新拉状态。
  //
  // 不拉的话界面完全不变：独奏按钮点了还是显示「独奏」，
  // 滑块松手弹回原位，开关点了没反应——用户会以为功能是坏的，
  // 其实后端已经改好了。状态是后端算的，界面必须同步回来。
  const setSourceVolume = useCallback(
    async (streamId: number, gain: number) => {
      try {
        await api.setSourceVolume(streamId, gain);
        await pullStatus();
      } catch (e) {
        setError(e);
      }
    },
    [setError, pullStatus],
  );

  const setSourceMuted = useCallback(
    async (streamId: number, muted: boolean) => {
      try {
        await api.setSourceMuted(streamId, muted);
        await pullStatus();
      } catch (e) {
        setError(e);
      }
    },
    [setError, pullStatus],
  );

  const setSourceSolo = useCallback(
    async (streamId: number, solo: boolean) => {
      try {
        await api.setSourceSolo(streamId, solo);
        await pullStatus();
      } catch (e) {
        setError(e);
      }
    },
    [setError, pullStatus],
  );

  const setSelectedSource = useCallback(
    (id: string) => patch({ selectedSource: id }),
    [patch],
  );

  const clearError = useCallback(() => patch({ error: null }), [patch]);

  const setPairing = useCallback(
    async (enabled: boolean, pin?: string) => {
      try {
        const pairing = await api.setPairing(enabled, pin);
        patch({ pairing, error: null });
      } catch (e) {
        setError(e);
      }
    },
    [patch, setError],
  );

  const rotatePairingPin = useCallback(async () => {
    try {
      const pairing = await api.rotatePairingPin();
      patch({ pairing, error: null });
    } catch (e) {
      setError(e);
    }
  }, [patch, setError]);

  return {
    ...state,
    scan,
    startSending,
    stopSending,
    setMode,
    addPeerManual,
    removePeer,
    connectToPeer,
    disconnectPeer,
    approvePeer,
    revokePeer,
    refreshTrusted,
    rejectPeer,
    setSourceVolume,
    setSourceMuted,
    setSourceSolo,
    setSelectedSource,
    setPairing,
    rotatePairingPin,
    clearError,
    refreshPeers,
    pullStatus,
  };
}

export type KanamiApi = ReturnType<typeof useKanami>;
