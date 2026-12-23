# Kanami

把一台设备的声音，通过局域网实时送到另一台设备上播放。

## 现在能做什么

- **桌面（macOS / Windows / Linux）**：抓系统声音发出去，也能接收别人的声音
- **Android**：接收别人的声音；也能用麦克风发出去
- **三档模式**：标准 / 低延迟 / 高音质，播放端选，音源端可降级
- **一播放端接多音源**：混音台，每路独立音量/静音/独奏
- **一音源推多播放端**：每台独立模式
- **局域网自动发现**：mDNS + UDP 广播 + 手动 IP 三件套
- **PIN 配对加密**：音源端可选开启 4 位 PIN，播放端输入配对码后才能接入，音频负载加密传输
- **端到端延迟**：Ping-Pong 时钟同步后显示真实延迟（连接后约 1–2 秒完成）
- **统一前端**：桌面与移动都用 [HeroUI](https://heroui.com/) v3，共享同一套业务状态与面板

## 快速开始

```bash
pnpm install
pnpm tauri dev          # 桌面开发
cargo test --workspace  # 跑内核测试
```

### Android

```bash
source scripts/android-env.sh
npx tauri android build --target aarch64
```

**必须用 `source scripts/android-env.sh`**：这台机器上 `ANDROID_HOME`/`NDK_HOME`/`JAVA_HOME` 全是空的，默认 JDK 是 25（Gradle 不兼容），而且 Android 的 linker 必须显式带 API 26 否则 `-laaudio` 找不到。脚本把这些全部钉死了。

## 架构

```
crates/
  kanami-proto/    协议：16 字节定长包头、握手、三档模式参数表
  kanami-audio/    音频内核：Opus 编解码、抖动缓冲、混音、漂移校正
  kanami-net/      网络：UDP 音频、TCP 信令、局域网发现
  kanami-engine/   引擎：采集、播放、平台能力探测、四平台采集后端
src-tauri/         Tauri 外壳：命令、状态、托盘
src/               React 前端：桌面+移动统一 HeroUI，共用业务层与面板
```

**分层原则**：音频内核不依赖 Tauri，能脱离 UI 单独跑。`cargo run -p kanami-net --example e2e` 就是靠这个性质做的真实 UDP 链路验证。

## 三档模式

| 模式 | 帧长 | 码率 | 抖动缓冲 | 端到端延迟 | 设计取舍 |
|---|---|---|---|---|---|
| 标准 | 20ms | 384 kbps CBR（要求 300–560） | 40–120ms 自适应 | ≤500ms | 兼顾稳定与延迟 |
| 低延迟 | 10ms | 128 kbps CBR（音质妥协） | **固定 40ms** | ≤60ms | 宁可丢音，也要守住延迟承诺 |
| 高音质 | 10ms | 768 kbps CBR（要求 560–990） | 100–900ms 自适应 | 100–1000ms | 音乐优先，复杂度拉满 |

低延迟档的缓冲**永远不增长**，这条承诺由单元测试和编译期断言双重锁死。
高音质档的码率超过单条 Opus 流的上限（48kHz 立体声约 510kbps），所以左右声道
各走一条 384kbps 的单声道 Opus 流（负载带 `KNM2` 封装头），合计 768kbps；
10ms 帧让单包保持在约 960 字节，避免超过局域网 MTU。实测码率和延迟由
`kanami-audio` 的码率测试、`kanami-proto` 的参数测试共同锁定。

切档是双向同步的：播放端选档后，会在握手时把档位带给音源端，并通过保活的
信令连接发送 `Reconfigure`；音源端重建编码器，已连接的其他播放端也会收到
`Reconfigure` 重建抖动缓冲/解码器，避免两边帧长不一致导致断续。

## 为什么这么设计

几个决定是从**实测事实**倒推出来的，不是教科书抄的：

1. **连接由播放端发起。** 实测宿主无法主动寻址到 NAT 后面的客体，反过来可以。
2. **音源端从收到的包学地址。** 实测对端源端口每次随机（54255/59171/65134/63610…），硬编码必挂。
3. **回程 socket 长期绑定同一端口。** 实测是对称型 NAT，换源端口回送直接被丢。
4. **保活 60 秒。** 实测映射 180 秒空闲仍存活，留三倍余量。
5. **发现要三件套。** 实测模拟器上广播与组播双向都不通。
6. **采集时排除本进程。** 不排除的话，本机同时收发会无限回授。

## 平台能力对照

| 平台 | 系统声音采集 | 排除本进程 | 后台播放 |
|---|---|---|---|
| macOS | CoreAudio Process Tap | 是 | 是 |
| Windows | WASAPI loopback | Win11 22H2+ | 是 |
| Linux | PulseAudio monitor | 是 | 是 |
| Android | AudioPlaybackCapture（需在授权框选「共享整个屏幕」） | 否（采集自动排除本应用） | 是（前台服务） |

## 测试

```bash
cargo test --workspace                        # 全部单测
cargo run -p kanami-audio --example loopback  # 音频内核回环
cargo run -p kanami-net --example e2e         # 真实 UDP 端到端
```

端到端自测会跑五种场景：三档模式各一次、四路混音、5% 丢包恢复。

**需要人工验证的项**见 [docs/待人工测试清单.md](docs/待人工测试清单.md)。

## 发布

推一个 `v` 开头的 tag 会触发 `.github/workflows/release.yml` 和 `.github/workflows/android-release.yml`，自动构建并发布 GitHub Release：

```bash
git tag v0.1.0
git push origin v0.1.0
```

- macOS（Apple Silicon）：`.dmg`
- Windows（x64）：`.msi` / `.exe`
- Linux（x64）：`.deb` / `.rpm` / `.AppImage`
- Android（arm64）：`.apk`（使用仓库 Secrets 中的调试签名密钥）

也可以在 GitHub Actions 页面手动运行 Release workflow 并填写 tag。

## 已知限制

- iOS 完全未开始（本机无 Xcode）
- Android 系统声音采集依赖 AudioPlaybackCapture：部分厂商 ROM 不可用，且系统授权框必须选「共享整个屏幕」
- PIN 配对默认关闭（明文），需要在音源端「发送」页手动开启
- 端到端延迟依赖时钟同步，刚连上时显示「同步中」，1–2 秒后出数字
- 虚拟声卡、自动更新与应用签名公证未做

## 开发环境

- Rust 1.99+
- Node 22+ / pnpm
- 桌面端另需 cmake + nasm（编 libopus）
- Android 另需 NDK 27 + JDK 21（见 `scripts/android-env.sh`）

三端桌面产物由 GitHub Actions 的 Release workflow 构建；Android APK 由 Android Release workflow 构建，签名密钥放在仓库 Secrets 中。
