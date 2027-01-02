# Kokoro（心）

> **Kokoro** 是一个用 Rust 编写的游戏音频中间件，设计理念参考 FMOD Core 与 Wwise。
>
> 它拥有**完全独立于游戏引擎的实时音频运行时**，提供事件驱动的音频播放、实时混音、DSP 效果处理与 3D 空间音频能力，可通过 Rust API 或 C ABI 集成到不同的游戏引擎与应用程序中。

[![Rust](https://img.shields.io/badge/Rust-1.94%2B-orange)](https://www.rust-lang.org/)
[![Version](https://img.shields.io/badge/version-0.7.0-blue)](CHANGELOG.md)
[![CI](https://img.shields.io/badge/CI-cross--platform-blue)](.github/workflows/ci.yml)

---

## 为什么是 Kokoro

- **独立 Runtime**：`kokoro-engine` 不依赖任何游戏引擎或音频设备后端，核心运行时与宿主完全解耦。
- **Audio Thread First**：控制线程与音频线程彻底分离，音频回调中不分配内存、不加锁、不做 I/O。
- **跨引擎集成**：提供原生 Rust API 与 C ABI，支持不同语言和游戏引擎通过适配层接入。
- **数据驱动**：Event、Clip、Bus、DSP 及参数系统均可在运行时动态配置。
- **灵活的音频输出**：支持 CPAL 独立实时输出、宿主音频回调与离线渲染。
- **可离线渲染**：无需声卡即可渲染并导出 WAV，适用于自动化测试、CI 和离线导出。

---

## Kokoro 0.7.0

[音乐与容器](docs/MUSIC.md)支持多轨同步起播、按拍插入提示音和按小节切换段落。宿主可以用同一个父实例停止所有子轨及预约。[空间传播](docs/SPATIAL_AUDIO.md#多层遮挡和滑动门)支持多层材质透射和滑动门绕射。

本版统一了 [Parameter、Selector 与 Mix Layer](docs/NAMING_PLAN.md)，并加入[结构化日志和独立追踪订阅](docs/API.md#结构化日志)。详见[变更记录](CHANGELOG.md)。

**升级提示**　C ABI 有变更。请用同版本的 [kokoro.h](crates/kokoro-ffi/include/kokoro.h) 和动态库重新编译宿主，并更新语言绑定。Godot 项目请配套更新 [0.7.0 插件](https://github.com/xmimu/kokoro-godot/releases/tag/v0.7.0)、脚本和资源。

正式版本和下载见 [GitHub Releases](https://github.com/xmimu/kokoro/releases)。

从 0.4 升级时，C 事件结构 `KokoroEventDesc` 已加入 `spatial_profile`，请让宿主和库使用同一版[头文件](crates/kokoro-ffi/include/kokoro.h)构建。

**从 0.3 升级**：`KokoroVoiceEvent` 的结构体已扩大，使用 C 轮询接口的宿主须用新版头文件重新编译。Rust 和 Godot 迁移说明见[变更记录](CHANGELOG.md)。

| 能力 | 状态 |
| --- | --- |
| 独立 Runtime：`EngineControl` / `EngineRenderer` 分离 | 已完成 |
| 无锁命令队列、控制线程与音频线程隔离 | 已完成 |
| 多 Voice 播放、VoiceHandle、暂停/恢复/停止/淡入淡出 | 已完成 |
| Event 系统：随机/加权随机选 Clip、随机音量/音高、并发限制、优先级抢占 | 已完成 |
| Bus 树形 Mixer、音量/静音/独奏、Gain/效果器链 | 已完成 |
| DSP：Gain、Pan、Biquad 低通/高通、Delay、Limiter、参数平滑 | 已完成 |
| 0.2 第一阶段：运行时 Bus 效果器参数 + Compressor / Reverb / Chorus | 已完成 |
| 游戏输入：连续参数 Parameter 与离散选择器 Selector | 已完成 |
| 0.2 第三阶段：Send / Return Bus 与 Snapshot | 已完成 |
| 0.2 第四阶段：Streaming / 后台解码 | 已完成 |
| 0.2 第五阶段：Event 增强 / 调度 / 每 Voice 效果 / 异步加载 / C ABI 同步 | 已完成 |
| 0.2.1：调度、静音、背压、热重载、共享流线程与流式循环区域修复 | 已完成（178 项测试，见 `CHANGELOG.md`） |
| 0.3.0：Audio Object、Event Instance、参数作用域与 Audio Logic | 已发布（191 项测试，见 `CHANGELOG.md`） |
| 0.4.0：Voice 管理、虚拟化策略、半径限制、宿主接口与流式预算 | 已发布（321 项测试，见[测试与验证](docs/TESTING.md)） |
| WAV / OGG / FLAC 解码、降采样抗混叠、Asset 缓存 | 已接入整段、异步和流式转换；加速播放使用预计算滤波器 |
| 3D Spatial：Listener、Emitter、距离衰减、等功率声像、移动声源 | 已完成 |
| CPAL 独立实时输出 | 已完成（CoreAudio 实机运行通过） |
| 离线渲染 + WAV 导出 | 已完成 |
| 压力测试与性能基线 | 分开测量首次起播、集中预约、移动恢复、流带宽和稳态，见 [基准](docs/BENCHMARKS.md) |
| C ABI（FFI） | 已完成 |
| 对象、事件实例与作用域 | 已接入单轨和多轨实例、局部 Selector/Parameter、对象重要性；[中间件设计](docs/MIDDLEWARE.md) |
| Audio Logic 与实例观测 | 低频 `tick_logic` 带版本计划、离线驱动、跨宿主实例状态/拒绝原因查询；密集更新与集中预约基准见 `docs/BENCHMARKS.md` |
| 调度、流式和热重载 | 到点接纳、四种迟到策略、共享解码线程、素材与定义批量发布 |
| 混音与空间 | 用户音量、加权混音层、无环 Send、Bus 电平、独立衰减原点 |
| 虚拟化与自动恢复 | Rust opt-in PCM/流式循环虚拟化、组上限与 Max Within Radius、C/Godot 配置与诊断；见 [0.4 设计](docs/VOICE_MANAGEMENT.md) |
| 内容校验与诊断 | 0.6.0 包含 0.4.x 开发成果：[批量清单检查与播放诊断](docs/API.md#离线检查示例)、JSONL 导出和双角色脚步复现；C 沿用 `KokoroVoiceEvent` |
| 动态混音与 DSP | [混音与自动化](docs/mixing/MIX_AUTOMATION.md)：总线、事件、对象与实例自动化，独立侧链压缩与闪避，1–8 段参数均衡，按组延迟补偿、[真峰值限幅](docs/mixing/TRUE_PEAK.md)与[三档变速](docs/mixing/RESAMPLING_VALIDATION.md) |
| 高级空间 | [空间音频](docs/SPATIAL_AUDIO.md)支持分屏、Doppler、自定义衰减、[多层材质透射与滑动门绕射](docs/SPATIAL_AUDIO.md#多层遮挡和滑动门)、指向性、空气吸收、混响区域、双耳模型和外部 HRIR。[SOFA 编译与加载](docs/HRTF.md)已接入 Rust 和 C，支持[事件与声部选档](docs/SPATIAL_AUDIO.md#事件与声部的空间档位)及[动态双耳上限](docs/hrtf/HRTF_RUNTIME.md) |
| 音乐容器 / Bank 编译 | 0.7.0 已接入[多轨容器](docs/MUSIC.md)，Bank 编译规划在 0.8 |

> 详细进度与验收证据见 [docs/PROGRESS.md](docs/PROGRESS.md)，长期路线见 [docs/ROADMAP.md](docs/ROADMAP.md)。

---

## 架构总览

```text
                     Game Logic (Rust / C ABI)
                               │
                    ┌──────────▼──────────┐
                    │    EngineControl    │  Control Thread
                    │  assets / events    │  — 加载、解码、注册 Event、分配 Handle
                    │  buses / emitters   │  — 发送命令、读取统计
                    └──────────┬──────────┘
                               │  bounded SPSC command ring (rtrb)
                    ┌──────────▼──────────┐
                    │   EngineRenderer    │  Audio Thread（独占所有权）
                    │  VoicePool / Event  │  — 消费命令、校验音源、并发/抢占
                    │  Mixer / DSP / 3D   │  — 混音、效果链、空间化
                    └──────────┬──────────┘
                               │  planar f32 PCM
          ┌────────────────────┼────────────────────┐
          ▼                    ▼                    ▼
 Host Audio Callback      CPAL 输出设备         Offline / WAV
   (宿主音频回调)                            (测试、CI、导出)
```

完整设计说明见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。

---

## Crate 结构

```text
kokoro/
├── crates/
│   ├── kokoro-types/      ID、Handle、AudioConfig、Planar AudioBuffer
│   ├── kokoro-dsp/        AudioEffect trait 与内置效果器、EffectChain、参数平滑
│   ├── kokoro-decoder/    Symphonia 解码（WAV/OGG/FLAC）、帧定位与重采样
│   ├── kokoro-assets/     AssetManager、AudioAsset、缓存/卸载
│   ├── kokoro-spatial/    Listener、衰减模型、等功率声像、Doppler 计算
│   ├── kokoro-hrtf/       在控制侧校验并加载离线编译的双耳 Bank
│   ├── kokoro-mixer/      Bus 树、音量/静音/独奏、效果链、实时混音
│   ├── kokoro-engine/     Runtime 核心：控制/渲染拆分、Voice、Event、Command、Stats
│   ├── kokoro-backend/    CPAL 实时输出 + 离线渲染/WAV 导出
│   ├── kokoro-ffi/        C ABI（include/kokoro.h）
│   └── kokoro/            门面 crate，重导出所有模块与 prelude
├── examples/
│   ├── offline-render/    离线合成 5 秒 Demo，输出 WAV
│   ├── standalone-player/ CPAL 实时播放 Demo
│   └── stress-test/       压力测试与性能基准工具（matrix / churn / long / steady）
├── testdata/              kokoro-testdata，测试音频、合成 HRTF 和事件清单
└── docs/                  架构、路线图、进度、基准、测试、API 文档
```

依赖方向严格单向，核心层不依赖游戏引擎或音频设备后端：

```text
kokoro-types
   ├── kokoro-dsp ──┐
   ├── kokoro-spatial ──┤
   ├── kokoro-decoder ── kokoro-assets ──┤
   └─────────────────────────────────── kokoro-mixer (deps: dsp)
                                        │
                                  kokoro-engine
                                   ├── kokoro-backend (CPAL / offline)
                                   └── kokoro-ffi
```

---

## 快速开始

### 环境要求

- Rust 1.94+（各平台和工具链验证范围见[测试记录](docs/TESTING.md)）
- 可选：系统音频输出设备（用于 CPAL 实时示例）

### 1. 运行全部测试

```bash
cargo test --workspace
```

测试包含单元、集成、文档、实时分配检测与 PCM 回归用例。具体运行结果以 CI 为准；运行时契约与回归范围见 [稳定性说明](docs/STABILITY.md)。

### 2. 离线渲染（不需要声卡）

```bash
cargo run -p offline-render -- kokoro_offline.wav
```

示例会：
- 通过真实解码管线加载 `testdata/tone_440_1s.wav`（44.1 kHz → 48 kHz 重采样）
- 注册 Music / SFX / Spatial 三个 Event 和两条 Bus
- 添加 Limiter、Lowpass 效果器
- 让 3D 声源围绕听者旋转 5 秒
- 输出 `kokoro_offline.wav` 并打印 `EngineStats`

### 3. 独立实时播放（CPAL）

```bash
cargo run -p standalone-player
```

需要可用的输出设备；程序会按默认设备格式创建引擎，播放 1 秒测试音频后退出。

### 4. 压力测试与性能基准

```bash
# 36 组 Voice x Block x 采样率矩阵（Markdown 表格）
cargo run --release -p stress-test -- --mode matrix --markdown

# 60 秒音频的高频 Play/Stop（18 万次 Voice 生命周期）
cargo run --release -p stress-test -- --mode churn --voices 256 --block-size 128 --sample-rate 48000 --seconds 60

# 10 分钟音频长时运行（每秒替换 1 个 Voice）
cargo run --release -p stress-test -- --mode long --voices 256 --block-size 256 --sample-rate 48000 --minutes 10

# 稳态单配置（可加 --spatial / --effects）
cargo run --release -p stress-test -- --mode steady --voices 512 --block-size 64 --sample-rate 192000 --seconds 5

# Audio Logic：密集对象更新 + 集中预约
cargo run --release -p stress-test -- --mode logic

# 多路流式播放：检查解码预算、欠载和会话回收
cargo run --release -p stress-test -- --mode stream --voices 32 --seconds 10

# 流式虚拟化往返长测：降级、恢复、Seek、Stop（实时 wall clock）
cargo run --release -p stress-test -- --mode virtual --voices 32 --real-voices 8 --seconds 600

# Voice 管理性能：L=1024,R=128 动态移动、半径限制与批量恢复
cargo run --release -p stress-test -- --mode managed --voices 1024 --real-voices 128 --seconds 5

# 比较发声点表首尾的 256 路预约、全部 1024 路同帧起播和有限音 Gain Parameter
cargo run --release -p stress-test -- --mode managed --voices 1024 --real-voices 128 --seconds 5 --features --schedule-burst 256

# 以 8 个真实会话的原速预算验证流式虚拟化
cargo run --release -p stress-test -- --mode virtual --voices 32 --real-voices 8 --seconds 12 --stream-bandwidth 384000

# 无声卡检查音频、循环区和带宽，打印预约与起播的实际帧
cargo run -p kokoro --no-default-features --example audio_check -- testdata/tone_440_1s.wav --stream --loop 36000 48000 --bandwidth 48000 --trace

# 批量检查；换成 audio_check_invalid.json 可查看逐条错误（退出 1）
cargo run --locked -p kokoro --no-default-features --example audio_check -- --batch testdata/audio_check.json

# 同帧脚步，第二人等待预读；也可选 conditions、reject、virtual、mute
cargo run --locked -p kokoro --no-default-features --example footstep_trace -- stream > steps.jsonl
```

完整基线数据与分析见 [docs/BENCHMARKS.md](docs/BENCHMARKS.md)。

### 5. 最小 Rust 用法

```rust
use kokoro::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = EngineConfig::new(AudioConfig::stereo_48k());
    let (control, mut renderer) = create_engine(config)?;

    let asset_id = control.load_asset_file("boom.ogg")?;
    let asset = control.asset(asset_id).unwrap();

    let event = EventDefinition::new("SFX.Boom", BusId::MASTER)
        .with_clip(ClipDefinition::new(asset))
        .with_selection(SelectionMode::Single);
    control.register_event(event)?;

    let voice = control.play_event("SFX.Boom")?;
    control.set_voice_volume(voice, 0.8)?;

    // 驱动音频线程（真实后端或离线渲染）
    let mut pcm = vec![0.0_f32; 1024 * 2];
    renderer.render_interleaved(&mut pcm);
    Ok(())
}
```

---

## 核心概念

| 概念 | 说明 |
| --- | --- |
| **Asset** | 已解码并重采样到引擎采样率的 PCM 资源；通过 `Arc<AudioBuffer>` 在控制线程与音频线程间零拷贝共享。 |
| **Event** | 数据驱动的播放规则：包含一组 Clip、选择策略、目标 Bus、音量/音高、循环、并发、优先级、空间参数、淡入淡出和随机化。 |
| **Clip** | Event 内的可播放资源（`Arc<AudioAsset>` + 权重/音量/音高）。 |
| **Audio Object** | 游戏角色或载具等声音所有者；可拥有多个实例，位置由独立 Emitter 提供。 |
| **Event Instance** | 一次 `post_event` 触发。可覆盖对象参数，Rust 票据可以查询状态。 |
| **Voice** | 单音源播放。通过 `VoiceHandle(u64)` 引用，音乐父实例可同时管理多个子实例和 Voice。 |
| **Bus** | 混音路由节点。0.1 使用树形结构（Master → Music / SFX / ...），支持平滑音量、Mute、Solo 和效果器链。 |
| **Effect** | 实现 `AudioEffect` 的 DSP 单元。`prepare` 在控制线程分配资源，`process` 在音频线程零分配运行；同类实例可按插入索引独立控制。 |
| **Emitter / Listener** | 空间音频的位置来源。Voice 可绑定 `EmitterId`，监听器由 `set_listener` 更新。 |

---

## 线程模型与实时安全

| 线程 | 拥有/执行 |
| --- | --- |
| **Control Thread**（游戏主线程） | 加载/解码资源、注册 Event、选 Clip、创建 Bus、分配 Handle、发送命令、读取 Stats、回收垃圾。 |
| **Audio Thread**（宿主或 CPAL 的音频回调） | 独占 `EngineRenderer`：消费命令、校验音源、Voice 生命周期、混音、DSP、空间化、输出 PCM。 |
| **Background** | 每引擎最多两个共享流式解码线程，每路独立环形缓冲；异步整段加载另有工作线程池。 |

**宿主迁移**：每帧在控制侧调用 `maintain()`（C：`kokoro_engine_maintain`）。`stats()` 只读取已发布的统计。`active_voices` 包含尚未起播的 `scheduled_voices`；只有 `Started` 才计入 `total_plays`。玩家设置请用 `set_user_volume`，场景快照仍会恢复 `set_bus_volume` 设置的基础推子。

音频线程规则（已通过代码结构约束）：

- 不使用 `Mutex` / `RwLock`（控制侧状态锁只在 Control Thread 使用）
- 不分配/释放堆内存（所有 Voice、Bus、Scratch Buffer、Cmd/Garbage 队列在引擎创建时预分配）
- 不做文件 I/O、日志、格式转换等阻塞操作
- Voice 结束时将 `Arc<RegisteredEvent>`、实例数据、流和效果通过 **garbage 队列** 归还控制侧，避免在音频线程释放堆内存。
- 命令、垃圾和通知分别使用 `rtrb` SPSC 环形队列。多控制线程只在控制端串行访问，音频端无需等待。命令队列满时返回 `EngineError::CommandQueueFull`。
- 每 Block 命令消费有上限；垃圾回收积压时暂停消费命令，保持音频渲染且不扩容。播放/效果器执行结果可通过 `poll_voice_event()` 读取。

更多细节与不变量见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) 与 [docs/TESTING.md](docs/TESTING.md)。

---

## 文档导航

| 文档 | 内容 |
| --- | --- |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | 架构设计、线程模型、核心数据结构、混音/DSP/空间/资源详解 |
| [docs/MIDDLEWARE.md](docs/MIDDLEWARE.md) | 对象和实例、命令顺序、预约时钟、流预算、混音与热重载 |
| [docs/GLOSSARY.md](docs/GLOSSARY.md) | 游戏音频术语表：对象、事件、播放、混音与虚拟通道 |
| [docs/VOICE_MANAGEMENT.md](docs/VOICE_MANAGEMENT.md) | 虚拟通道设计提案：播放状态、渲染预算、流式恢复与分阶段验收 |
| [docs/AUTHORING.md](docs/AUTHORING.md) | Authoring、Bank 编译、编辑器与 Profiler 规划：分层、仓库归属、校验与分阶段验收 |
| [docs/ROADMAP.md](docs/ROADMAP.md) | 从 0.1 到 1.0 的路线图、版本范围与验收标准 |
| [docs/PROGRESS.md](docs/PROGRESS.md) | 当前进度快照、8 周计划对照、测试证据、已知限制与下一步 |
| [docs/BENCHMARKS.md](docs/BENCHMARKS.md) | 压力测试与性能基线：环境、36 组矩阵、churn、长时运行与结论 |
| [docs/API.md](docs/API.md) | Rust API 指南、C ABI 参考 |
| [docs/TESTING.md](docs/TESTING.md) | 测试策略、离线渲染验证、实时安全检查清单、手动验收步骤 |
| [docs/STABILITY.md](docs/STABILITY.md) | 并发、容量背压、播放生命周期、原子快照、异步加载预算与回归契约 |
| [CHANGELOG.md](CHANGELOG.md) | 版本变更记录 |

---

## 当前限制

- 资源默认解码到内存；0.2 已支持 Streaming（后台解码 + 环形缓冲 + 预取 + 循环区域 + Seek）、后台异步加载轮询句柄（`AssetLoadHandle`）与内存预算；暂无 Future/回调风格 API。10 分钟实时 Streaming 验收已通过（Windows，见 `docs/TESTING.md`），人工听感确认待执行。
- 降采样与加速播放使用有限长度 FIR 抑制混叠。实时变速在首尾、刚恢复或缺少足够样本时回退到线性插值。混音层每引擎最多 64 个，退出淡化中的层仍占名额。
- Event 实例与 Voice 是 **1:1**，尚无 Layered / Multi-track / Blend Container。
- 交互式音乐、任意 DSP Graph 和动态修改 Bus 父级尚未实现。分组补偿默认关闭，只处理 Bus 效果声明的固定处理延迟。
- Rust、C 和 Godot 均支持多监听者混音。最多 4 个监听视角混为一份输出，最多 8 个环境区域可指定独立返回 Bus。遮挡由宿主测量。双耳模式仅支持立体声，默认关闭。[内置 Viking T](docs/HRTF.md#内置-viking-t-与分发) 提供 1,513 个实测方向，随产品保留 CC BY 4.0 署名。也可加载[校准 KEMAR](docs/hrtf/HRTF_CALIBRATION.md) 或自备 HRIR。实测见[四视角性能](docs/hrtf/HRTF_PRIORITY.md)、[设备验收](docs/hrtf/HRTF_DEVICE.md)与[定位误差](docs/hrtf/HRTF_HIGH_BAND.md)。
- Bus 不支持删除；创建子 Bus 时父 Bus 必须存在，Send 可指向任意已创建且不构成环的目标。
- 等待池与渲染槽已分开。管理模式的真实、虚拟和预约实例共享逻辑上限；永久抢占会终止播放。正常 `stop` 支持淡出。
- 主总线不会自动限幅；建议手动给 Master 添加 `Limiter`。
- C ABI 尚未冻结。0.4 扩大了 `KokoroVoiceEvent`，调用 `kokoro_engine_poll_voice_event` 的宿主必须用新版 [kokoro.h](crates/kokoro-ffi/include/kokoro.h) 重新编译。Voice 管理配置和事件策略仍使用各自的版本字段。

---

## 生态与集成

Kokoro 的游戏引擎适配层由独立仓库维护。

| 项目 | 说明 |
| --- | --- |
| [kokoro-godot](https://github.com/xmimu/kokoro-godot) | Godot 4 GDExtension 适配层与演示工程 |

---

## 许可证

代码采用 [MIT](LICENSE)。内置 Viking T 测量数据采用 [CC BY 4.0](crates/kokoro-hrtf/THIRD_PARTY_NOTICES.txt)。离线回归使用的 MIT KEMAR 数据另附[原始声明](tools/hrtf/fixtures/mit/THIRD_PARTY_NOTICES.txt)。
