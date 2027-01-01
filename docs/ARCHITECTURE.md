# Kokoro 架构设计

本文档描述 Kokoro 当前 Runtime 的总体架构、线程模型、核心数据结构和关键决策。目标读者是后续维护者与希望深入集成 Kokoro 的开发者。

稳定性修订后的并发、容量、生命周期与加载预算契约见 [STABILITY.md](STABILITY.md)。下文的 0.1 数据结构示意保留演进背景。

对象与实例的生命周期、参数作用域、采样调度和设计依据见 [中间件设计](MIDDLEWARE.md)。本文描述当前实现，第 14 节概述已实现的 0.4 Voice 管理与虚拟化。术语定义见 [游戏音频术语表](GLOSSARY.md)。

---

## 1. 设计目标与原则

### 1.1 目标

1. **独立 Runtime**：`kokoro-engine` 不依赖 Godot、CPAL 或任何游戏引擎。
2. **Godot First**：第一个官方 Adapter 为 Godot 4（GDExtension）。
3. **Audio Thread First**：从第一天按实时音频线程约束设计。
4. **Data-driven**：Event、Bus、DSP 参数全部数据化。
5. **Block-based Processing**：统一以 Block（帧块）处理，支持任意回调长度。
6. **Extensible**：Voice/Event/Bus/DSP/Asset 边界清晰，后续增加功能不推翻核心。
7. **No Premature Complexity**：0.1 先做 FMOD Core 的核心能力，不复制完整 Wwise Authoring 体系。

### 1.2 非目标（0.1 明确不做）

- 完整 Authoring Tool、Bank Compiler
- 动态 DSP Graph 编辑器（0.1 是固定 Effect Chain）
- Convolution Reverb、HRTF、Occlusion、Reverb Zones
- 交互式音乐与 Sample-Accurate Scheduler
- 网络音频同步
- 冻结 C ABI

---

## 2. 系统分层

```text
┌──────────────────────────────────────────────────────────────┐
│  Hosts                                                       │
│  Godot 4 (kokoro-godot) │ Rust (kokoro) │ C (kokoro-ffi)     │
└─────────────────────────┬────────────────────────────────────┘
                          │ EngineControl API / Renderer 驱动
┌─────────────────────────▼────────────────────────────────────┐
│  kokoro-engine                                               │
│  ┌──────────────────────┐      ┌───────────────────────────┐ │
│  │ EngineControl        │ Cmd  │ EngineRenderer            │ │
│  │  AssetManager        │─────▶│  Voice Pool (prealloc)    │ │
│  │  Events / Clip choice│      │  Admission / gain & pitch │ │
│  │  Bus/Emitters        │◀─────│  Mixer / DSP / Spatial    │ │
│  │  Handles / Stats     │Garb. │  Render blocks            │ │
│  └──────────────────────┘      └───────────────────────────┘ │
└───────────────┬───────────────────────────────┬──────────────┘
                │                               │
    ┌───────────▼───────────┐       ┌───────────▼─────────────┐
    │ kokoro-mixer          │       │ kokoro-assets           │
    │  Bus tree / EffectChain│      │  AudioAsset / cache     │
    └───────────┬───────────┘       └───────────┬─────────────┘
                │                               │
        ┌───────▼───────┐               ┌───────▼──────────┐
        │ kokoro-dsp    │               │ kokoro-decoder   │
        └───────┬───────┘               │ Symphonia + resamp│
                │                       └───────┬──────────┘
        ┌───────▼───────┐                       │
        │ kokoro-spatial│              ┌────────▼─────────┐
        └───────┬───────┘              │ kokoro-types     │
                └──────────────────────▶ (AudioBuffer/IDs) │
                                       └──────────────────┘
```

### Crate 职责

| Crate | 职责 | 允许依赖 |
| --- | --- | --- |
| `kokoro-types` | ID / Handle / Config / Planar `AudioBuffer` / 时间换算 | 无第三方依赖 |
| `kokoro-dsp` | `AudioEffect` trait、`EffectChain`、内置效果、`SmoothedValue` | types |
| `kokoro-decoder` | WAV/OGG/FLAC 解码、帧定位、重采样与低通系数设计 | types, symphonia |
| `kokoro-assets` | `AssetManager`、`AudioAsset`、按路径/名称缓存、卸载 | types, decoder |
| `kokoro-spatial` | 视角功率合成、衰减曲线、等功率声像、Doppler 与球形区域 | types |
| `kokoro-mixer` | 固定容量 Bus 树、音量/静音/独奏、效果链、混音 | types, dsp |
| `kokoro-engine` | Control/Renderer 拆分、命令队列、Voice/Event、并发/抢占、流式和异步解码、Stats | types, dsp, assets, decoder, mixer, spatial |
| `kokoro-backend` | CPAL 实时流、离线渲染、WAV 写出 | types, engine, cpal(可选), hound |
| `kokoro-ffi` | C ABI 包装、内置效果器构造、`include/kokoro.h` | types, engine, assets, dsp, spatial |
| `kokoro-godot`（独立仓库） | GDExtension 类与自定义 AudioStream | godot, engine 等 |
| `kokoro` | 门面 crate、模块重导出、`prelude` | 所有核心 crate + backend |

> **约束**：`kokoro-engine` 及其以下 crate 永远不依赖 `godot` 或 `cpal`。

---

## 3. 线程与所有权模型

### 3.1 三个执行域

| 执行域 | 线程 | 职责 |
| --- | --- | --- |
| Control | 游戏主线程 / Godot 主线程 / 宿主线程 | 加载/解码资源、注册 Event、创建 Bus、发送命令、读取统计、回收垃圾 |
| Audio | Godot `_mix()`、CPAL callback 或离线调用者 | 独占 `EngineRenderer`：消费命令、Voice 管理、混音、DSP、空间化、输出 PCM |
| Background | `kokoro-stream-*` / `kokoro-loader-*` 线程 | Streaming 后台解码与预读、异步资产解码/重采样 |

控制侧负责内容选择、对象参数编译、路由校验与混音层目标；`logic.rs` 在 Renderer 上下文收集到期项和判断接纳。宿主或离线渲染驱动 `tick_logic` 在回调外发布优先级计划。Renderer 每块尝试一次三缓冲交换，仅在采用有效新计划时用预分配数组建立按句柄排序的槽位索引，随后二分查找并复核实例 ID、代次和生效帧。过期计划不能复活已停止实例。独立逻辑线程按实测决定。

### 3.2 关键拆分：`EngineControl` 与 `EngineRenderer`

```rust
let (control, renderer) = kokoro::create_engine(config)?;
```

- `EngineControl`：`Clone + Send + Sync`，内部为 `Arc<ControlInner>`。
  - 控制侧可变状态（AssetManager、Event Registry、Bus 表等）放在 `Mutex<ControlState>` 中，**只在 Control Thread 加锁**。
  - 对音频线程仅通过命令队列通信。
- `EngineRenderer`：**独占所有权**，只由音频线程持有。
  - 持有预分配的 Voice 池、Mixer、Emitter 表、Scratch Buffer、RNG。
  - `render_planar` / `render_interleaved` / `render_block` 均可实时安全调用。
  - `render_planar_offline` 仅用于离线导出，可等待流式数据。销毁 Renderer 时在回调外与命令生产者同步，关闭入口后再排空队列。正常回调无需获取生产者锁。
- `EngineShared`：`Arc` 共享，内部为原子统计与存活标记。播放通知和可选的流、路由变化各用一个预分配的单生产者环形队列。设备回调只增加错误计数。

**拒绝** `Arc<Mutex<AudioEngine>>` 形式：音频线程不能等待控制线程，控制线程也不能在音频回调期间持有任何会阻塞的锁。

### 3.3 命令队列

命令、回收、基础通知和详细追踪分别使用 `rtrb` SPSC 环。普通命令容量为 `C=max_commands`，同一 FIFO 另为停止、暂停/恢复和销毁预留 `P=min(C/4, max_voices+1)`。控制端串行访问各自的端点，音频端独占对应端点。以下为命令示意，完整类型见 [command.rs](../crates/kokoro-engine/src/command.rs)。

```rust
enum AudioCommand {
    Play { handle, event: Arc<RegisteredEvent>, instance, options, stream, preselected_clip, scheduled_at, late },
    ObjectParameter / InstanceParameter / ObjectImportance / StopInstance / DestroyObject,
    EmitterBatch / SetAttenuationPosition / SetUserGain / SetMix / ApplyMixPlan,
    SetParameter / SetBusAutomation / SetBusEffectBypass,
    SetListeners / SetOcclusion / SetReverbZones / SetBinaural / SetResamplingQuality,
    Stop { handle, fade_ms: Option<f32> },
    SetPaused { handle, paused },
    SetVoiceVolume { handle, volume },
    SetVoicePitch { handle, pitch },
    SetVoicePosition { handle, position },
    StopAll { fade_ms },
    AddBus { id, name: Arc<str>, parent },
    SetBusVolume / SetBusMute / SetBusSolo,
    AddBusEffect { bus, effect: Box<dyn AudioEffect> },
    SetListener { listener },
    SetEmitterPosition { emitter, position, velocity },
}
```

- `EngineControl` 通过 `Producer::push` 入队；每个 Block 最多处理开始时观察到的命令数，上限 `C+P`。垃圾余量不足时暂停消费命令，继续渲染。生命周期命令不越过 Play，仍可能因队列满而失败。
- 队列满时 `push` 返回 `Err`，控制侧增加 `dropped_commands` 并返回 `EngineError::CommandQueueFull`。
- 命令顺序在单生产者下天然 FIFO，因此 `create_bus` 先于引用该 Bus 的 `Play` 到达。

基础通知环有 `C + L + 16` 条，`L` 是逻辑声部上限，未启用虚拟化时取真实声部上限。详细环最多 256 条。Renderer 只复制固定大小的记录，每个会话内按产生顺序分配序号。两个环都不会等待消费者。

宿主[分发器](../crates/kokoro-engine/src/control/trace.rs)按序号合并记录，给游戏和显式订阅者各留一份。内部锁只保护队列与游标。文件写入、格式化、Godot 字典和 C 回调都在锁外进行。[日志](../crates/kokoro-engine/src/control/diagnostics.rs)独立过滤和合并错误。控制侧生产者遇到竞争只计数，设备和音频线程不访问日志锁。详见[诊断接口](API.md#结构化日志)。

### 3.4 Garbage 回收

音频线程不能 drop 可能触发堆释放的 Rust 对象。Kokoro 采用**垃圾回收队列**把对象归还 Control Thread：

```rust
enum Garbage {
    Event(Arc<RegisteredEvent>),   // Voice 结束后归还
    Instance(Box<InstanceData>),   // 状态先发布，内存后回收
    Mix / Poses / Snapshot,        // 已预制的批量更新
    Effect(Box<dyn AudioEffect>),  // Effect 添加失败、Voice 结束/抢占时归还
    Name(Arc<str>),                // AddBus 失败时归还
    Stream(StreamHandle),          // Streaming Voice 结束/被 Seek 替换时归还
}
```

- `R=max_voices`，管理模式 `L=max_logical_voices`，默认模式 `L=R`，`E=max_effects_per_voice`。单份退休余量 `T=2L×(E+3)`（效果、定义、流、实例）。回收环容量 `2T+C+min(⌊C/4⌋, L+1)+32`；命令环保留量仍按 R 计算。消费命令前检查至少 `2T+1` 个空位，覆盖整池停止与剩余播放自然结束。
- 主循环调用 `maintain()` 释放载荷，Godot 在 `process()` 代办。`stats()` 只读统计。

### 3.5 音频线程实时安全契约

**必须遵守**：

1. 不分配/释放堆内存（所有缓冲、Vec 容量在引擎创建时预留）。
2. 不加锁、不等待、不做系统调用、不读写文件。
3. 不写日志、不调用 `format!`、不访问 Godot API。
4. `Arc::clone` / `Arc` 引用计数增减为原子操作，允许；但不要长期持有额外引用。
5. 所有可能失败并携带所有权对象的操作（`play` 被拒绝、效果添加失败）都必须把对象送入 garbage 队列。

**实现层面的保障**：

- `Voice`、`Mixer`、`SpatialScene` 的发声点表、`AudioBuffer`、层包络、变速 FIR 系数表和排序工作区预分配。
- `EffectChain` 的 `Vec` 预留容量；`Delay` 的环形缓冲在 `prepare`（控制线程）分配。
- Renderer 直接将待释放对象写入预分配的回收环形队列。
- Renderer 的降混/空间化只使用栈变量和预分配数组。
- `render_planar` 校验声道数，回收路径断言预留容量不变量。

---

## 4. 核心数据结构

### 4.1 标识符与 Handle

```rust
pub struct AssetId(pub u64);
pub struct EventId(pub u64);
pub struct AudioObjectId(pub u64);
pub struct EventInstanceId(pub u64);
pub struct MixLayerId(pub u64);
pub struct BusId(pub u32);          // BusId::MASTER = 0
pub struct EmitterId(pub u32);
pub struct VoiceHandle(pub u64);    // 单调递增，从 1 开始，永不重用
```

- `VoiceHandle` 单调分配（`AtomicU64`）避免 ABA：旧 Handle 不会误控被复用的 Voice。
- `BusId::MASTER` 固定为 `0`，在 `EngineControl` 与 `Mixer` 构造时预创建。
- `EventId` 从 1 单调分配；`EmitterId` 从 1 单调分配。

### 4.2 `AudioConfig` 与 `AudioBuffer`

```rust
pub struct AudioConfig {
    pub sample_rate: u32,
    pub channels: u16,        // 0.1 仅支持 1 或 2
    pub max_block_size: usize,
}
```

`AudioBuffer` 使用 **Planar（平面）f32** 布局：

```text
frames = 4, channels = 2
data = [ L0, L1, L2, L3, R0, R1, R2, R3 ]
```

- 提供 `clear_prefix`、`copy_prefix_from`、`add_prefix_from_scaled`、`copy_prefix_into_at`、`peak_prefix` 等**零分配**方法，显式带 `frames` 参数以支持「缓冲按 `max_block_size` 分配、每次只处理回调实际帧数」。
- 采样率不写死；Engine 与 Backend 以实际设备格式为准。Asset 在加载时会被重采样到 Engine 采样率。

### 4.3 Event / Clip

```rust
pub struct EventDefinition {
    pub id: EventId,
    pub name: String,
    pub clips: Vec<ClipDefinition>,
    pub bus: BusId,
    pub volume: f32,
    pub pitch: f32,
    pub loop_mode: LoopMode,             // Once | Loop
    pub selection: SelectionMode,        // Single | Random | WeightedRandom
    pub concurrency: ConcurrencySettings, // max_instances, Reject | StealOldest
    pub priority: u8,
    pub spatial: SpatialSettings,        // enabled + SpatialConfig
    pub fade_in_ms: f32,
    pub fade_out_ms: f32,
    pub volume_randomization: f32,       // [0,1] => factor ∈ [1-r, 1+r]
    pub pitch_randomization: f32,        // 半音范围 ±r
}

pub struct ClipDefinition {
    pub asset: Arc<AudioAsset>,
    pub weight: f32,
    pub volume: f32,
    pub pitch: f32,
}
```

- `RegisteredEvent` 保存不可变的 `Arc<EventDefinition>` 和可共享的冷却记录，选片序列留在 Control。`Play` 移交注册引用，存量 Voice 持有的定义与素材在重载和注销后仍然有效。
- `EventDefinition` 注册时校验：名称非空、clips 非空、volume >= 0、pitch > 0、fade/randomization 范围、权重合法（WeightedRandom 总权重 > 0）、目标 Bus 已存在。

### 4.4 Voice

Voice 是音频线程上真正消耗资源的对象：

```rust
struct Voice {
    active: bool,
    handle: VoiceHandle,
    event: Option<Arc<RegisteredEvent>>,
    instance: Option<Box<InstanceData>>,
    event_id: EventId,
    clip_index: usize,
    source: SourceReader,         // 分数游标、流插值状态
    base_gain: f32,               // event.volume * clip.volume
    volume: SmoothedValue,        // 用户音量（5ms 平滑）
    base_pitch: f32,              // event.pitch * clip.pitch
    pitch_factor: f32,            // play 选项 * 随机 * 运行时 set_voice_pitch
    looping: bool,
    bus: BusId,
    priority: u8,
    paused: bool,
    stopping: bool,
    spatial_enabled: bool,
    spatial_config: SpatialConfig,
    spatial_position: SpatialPosition, // None | Fixed([f32;3]) | Emitter(EmitterId)
    spatial_left / spatial_right: SmoothedValue, // 声像/衰减平滑
    fade_in_frames / fade_in_pos,
    fade_out_frames / fade_out_remaining,
    default_fade_out_frames,
}
```

Voice 数组分为 R 个渲染槽和 R 个待启动槽，后者容纳预约与异步预读。按 Handle 扫描查找，成功接纳后交换槽位，身份不变。已起播的声音在暂停或距离增益为零时仍占渲染槽；被抢占后永久终止。等待池不能恢复已被抢占的声音。

### 4.5 `EngineShared` 与 `EngineStats`

`EngineShared` 使用原子计数和双缓冲块快照：

- `active_voices`（含等待）、`scheduled_voices`、`peak_voices`、`late_plays`
- `total_plays`、`completed_voices`、`stolen_voices`、`rejected_plays`
- `commands_processed`、`dropped_commands`
- `sample_position`（音频时钟，单位帧）、`last_block_frames`
- `master_peak_bits`（主输出绝对峰值，f32 bits 单调 `fetch_max`）

`stats()` 读取上个完整块，跨发布重试，渲染线程无需等待。`block_number` 标明版本，控制端 `dropped_commands` 独立实时读取。各 Bus 的 Peak/RMS 按整块统计、成对原子发布。

### 4.6 Parameter / Selector 参数系统

连续参数在 Renderer 内使用固定容量、无分配的槽位表保存（位于 `parameters.rs`）：

- `ParameterSlot { active, name: ShortName, value: f32 }`：全局连续参数。未设置的槽不参与合成，0 是有效输入。
- Selector 只在控制侧选片时读取，更新不占用音频命令队列。
- 名称均校验为 1..=32 字节；Parameter 命令使用内联 `ShortName`，音频线程不分配/释放字符串。
- 容量由 `EngineConfig.max_parameters` / `max_selectors`（默认各 64）决定，控制侧在提交前检查容量，超限返回 `CapacityExceeded`。

**Parameter Mapping** 按实例 → 对象 → 事件 → 全局解析各名称，缺失时跳过。事件级值保存在各版 RegisteredEvent 上，由渲染线程按 FIFO 写入。InstanceData 按绑定顺序预留对象和实例覆盖。增益和速率倍率、声像偏移分别解析优先级覆盖、加法和乘法。新声部立即取目标，已播放声部逐帧平滑，各目标独立配置时长。见[作用域与回落](mixing/MIX_AUTOMATION.md#事件对象与实例)。

**Selector** 在控制侧通过 `ClipDefinition::matches_conditions` 匹配 `selector_requirements`。每项包含名称、值及读取作用域。

- `Inherited` 依次查单次触发、对象、全局，首个值决定比较结果。`GlobalOnly` 跳过局部覆盖。各表的容量独立计算。
- 同一 Clip 的所有条件都须满足，再按 `SelectionMode` 选片。无合格 Clip 时拒播并记录 `Conditions`。
- 预约在提交时选片，之后修改选择器不影响预约与正在播放的 Voice。数值参数在渲染时仍可更新。

---

## 5. 一次播放的生命周期

```text
Game Thread                                   Audio Thread
    │
    │ control.play_event_with("SFX.Gun", opts)
    │  ├─ 查 Event Registry -> Arc<RegisteredEvent>
    │  ├─ 校验选项、预选 Clip、锁外开流并复核
    │  ├─ 分配 VoiceHandle(monotonic)
    │  └─ push AudioCommand::Play
    │──────────────────────────────────────────────▶│
    │                                               │ render_block()
    │                                               │ 1. 检查回收余量和本 Block 命令数
    │                                               │ 2. process commands
    │                                               │    └─ handle_play:
    │                                               │        ├─ 校验 Clip、音源和冷却
    │                                               │        ├─ 并发限制检查 / StealOldest
    │                                               │        ├─ 找空槽 / 全局 Voice Stealing
    │                                               │        ├─ 计算随机音量/音高
    │                                               │        └─ Voice::activate
    │                                               │ 3. 收集预约起点；每段先接纳到期项、mixer.begin_block
    │                                               │ 4. render_voices -> 加入 Bus
    │                                               │ 5. mixer.process -> Master 输出
    │                                               │ 6. 更新原子统计/时钟
    │◀──────────────────────────────────────────────│
    │                                               │ 通知与垃圾分别返回控制侧
```

### 并发与 Voice Stealing

即时播放在消费 Play 时判断；预约在指定采样帧判断。预读、等待和取消都不提前抢占。事件并发统计已接纳的逻辑播放，含管理模式的虚拟声。相同采样帧连续接纳时，未改变的真实声复用评分；新声单独评分，其他命令和实际渲染使缓存失效。

1. **Event 级并发**：若 `event.concurrency.max_instances > 0` 且当前同一 `event.id` 的已接纳 Voice 数达到上限：
   - `Reject`：拒绝新请求，`rejected_plays += 1`，事件 Arc 进 garbage。
   - `StealOldest`：恰好达到上限时替换 `(start_sample, handle)` 最小的 Voice。若热重载后已超过新上限，报告 `Concurrency`，保留旧声并等待数量回落。
2. **全局 Voice 池**：若没有空槽：
   - 选出 `(priority, start_sample, handle)` 最小的 Voice。有效优先级为基础值加对象偏移，限制到 0..255；优先级数值越大越重要。
   - 若 `victim.priority <= 新 Voice priority`，抢占该 Voice；否则拒绝新请求。
   - 默认模式的抢占为立即停止（不淡出），保证活跃数不超过 `max_voices`。启用 Voice Management 后，组预算与保留额度参与受害者选择，允许虚拟化的旧 Voice 可通过配置淡出后让位；短音不会迟到补播。

### 停止、暂停与淡出

- `stop(handle)`：使用事件默认 `fade_out_ms`；`fade_out_ms == 0` 或播放中已暂停时立即停止；否则进入 `stopping` 状态，按线性包络淡出，结束后释放并 `completed_voices += 1`。
- `stop_with_fade(handle, ms)`：自定义淡出时间；`0` 等同立即停止。
- `stop_all()` / `stop_all_with_fade(ms)`：遍历所有 active Voice。
- `pause(handle)`：输出静音且不推进 cursor / 淡出 / 平滑状态；Voice 仍占槽位。
- `resume(handle)`：入队成功后，控制线程唤醒对应的流式解码器，允许提前填充 PCM 环。Voice 在渲染器消费命令时恢复；音频回调只更新原子标志。
- 自然结束（非循环且 cursor 到达末尾）与淡出结束都会进入 `completed_voices`。

### Voice 渲染细节

- **播放速率**：`rate = (base_pitch * pitch_factor * parameter_pitch_smoothed).clamp(0.01, 16.0)`。
  - 因为 Asset 已重采样到 Engine 采样率，`rate = 1.0` 即原速。
  - `Balanced` 默认在 `rate > 1` 且有完整窗口时以 33–257 抽头低通 FIR 过滤相邻采样再插值。`High` 用 64–512 抽头窗函数 sinc；`Linear` 只用线性插值。PCM 循环回绕后滤波窗口只取循环区间内的样本；Streaming 用固定长度历史和不消费数据的环形缓冲前瞻。起止边缘或预读不足时回退到线性插值。恒定原速、同声道且无处理的连续 PCM 保留直接复制路径。
- **声道映射**：
  - 源 mono → 输出 stereo：左右相同。
  - 源 stereo → 输出 stereo：L/R 独立。
  - 源 stereo → 输出 mono：`(L+R) * 0.5`。
- **循环**：内存源与流式源都按半开区间 `[loop_start, loop_end)` 回绕；未设置循环终点时流式源在 EOF 后回到循环起点（整段循环）。`LoopMode::Once` 到达末尾后停止读源，有尾音时继续排尾。
- **增益**：
  `sample_out = sample_in * base_gain * user_volume_smoothed * fade_in * fade_out * parameter_gain_smoothed * spatial_gain * parameter_pan_balance`
  （`parameter_pan_balance` 仅立体声；Mono 忽略）
- **Fade-in**：前 `fade_in_frames` 帧线性 0→1；`fade_in_ms = 0` 时无淡入。
- **Fade-out**：`stopping` 时剩余淡出帧线性 1→0。
- **空间化**：每个 Block 根据 Listener / Emitter 位置计算目标左右增益，通过 `SmoothedValue`（5ms）逐帧平滑，避免移动声源时出现 click。
- **随机化**：控制侧选片与渲染侧随机音量/音高使用独立的固定种子 RNG。只有成功提交的请求推进控制侧 RNG 和选片序列。
  - `volume_randomization = r`：因子 ∈ `[1-r, 1+r]`，下限裁剪到 0。
  - `pitch_randomization = r`：偏移 ∈ `[-r, +r]` 半音，因子 `2^(semitones/12)`。
- **选 Clip**：
   - `Single`：第一个满足条件的 Clip。
  - `Random`：均匀随机。
   - `WeightedRandom`：按权重累加采样；满足条件的候选总权重为 0 时回退至首个候选。
   - `Sequential` / `Shuffle`：在匹配集合中按事件共享的序列选择。

### 空间化接线条件

- 当 `event.spatial.enabled == true` 且 `PlayOptions` 提供了 `position` 或 `emitter` 时，Voice 启用空间化。
- 若提供了 `position` / `emitter` 但事件没有开启 spatial，也会自动启用并使用 `event.spatial.config` 的默认/事件配置（`spatial_enabled = (event.spatial.enabled || has_position) && has_position`）。
- `set_voice_position` 会把 Voice 切到 `Fixed(position)` 并启用空间化。
- `EmitterId` 在 Renderer 的 `SpatialScene` 中二分查找；未定位时使用第一个 Listener 的摄像机位置。每个视角用自己的距离参考点。
- Rust 的 `set_emitter_motion` 和 `set_listeners` 提供 Doppler 所需速度。Godot 的 `_mix` 参数 `rate_scale` 仍未接入。

---

## 6. Mixer

### 6.1 预分配与容量

`MixerConfig { audio, max_buses, max_effects_per_bus, max_sends_per_bus }`。

- `Mixer::new` 一次性创建 `max_buses` 个 `BusSlot`，每个包含：
  - 固定大小的 `scratch: AudioBuffer`（`max_block_size` 帧）
  - `EffectChain::new(max_effects_per_bus)`
  - `SmoothedValue` 音量（5ms）
  - 动态混音层包络，最多 `MAX_MIX_LAYERS` 条，仅遍历存在的层
- 第 0 个槽位固定为 Master（`BusId::MASTER`），其余初始 inactive；`add_bus` 只做原位激活，不分配。

### 6.2 Bus 树与处理顺序

- 新 Bus 的 `parent` 必须已经存在（默认 Master），因此父 Bus 的槽位索引永远小于子 Bus。
- `Mixer::process` 按缓存的依赖顺序处理，保证子先于父、Send 源先于目标。Bus ID 只标识身份。
- 每个 Bus：
  1. `begin_block(frames)` 清空所有 active Bus 的 scratch 前缀。
  2. 引擎将每个 Voice 的渲染结果 `add_to_bus(bus_id, voice_scratch, frames)` 累加进目标 Bus 输入。
  3. `process(frames, out)`：
     - 计算 Solo 可听性（见下）。
     - 对每个 active Bus 依次处理基础推子、动态混音增益、效果、用户偏好与 Mute/Solo 门控，再采集电平，送往父 Bus 和 Send 目标或写入 Master 输出。
     - 不可听时输出零，效果历史、所有推子与 Send 增益继续推进。

### 6.3 Mute / Solo 语义

- 没有 Solo 时：`audible = true`。
- 有任意 Solo 时：
  - 初始化 `audible = solo`；
  - 先包含 Solo Bus 的子树，再向上游汇合点及 Send 目标传播；
  - 因此 Solo 某条 Bus 时，其祖先（含 Master）也保持可听，兄弟 Bus 静音。
- `muted` 与 Solo 相互独立：muted 的 Bus 始终不输出，即使被 Solo 或作为 Solo 的祖先。

### 6.4 Send / Return 路由

- 每个 Bus 预留 `max_sends_per_bus`（默认 4）个 `SendSlot { active, target, gain: SmoothedValue }`，在 `Mixer::new` 中预分配。
- Send 为 **post-fader**：Bus 经过音量平滑与效果链处理后的信号，除送往父 Bus 外，还按 Send 增益累加到目标 Bus 的输入 scratch。
- Control 检查目标到源的可达性，拒绝包含父子边的环；Mixer 新增反向索引边时用预分配标记表增量调整拓扑顺序。
- `replace_bus_sends` 与 `apply_snapshot` 在 Control 端编译最终拓扑，Renderer 在块边界核对布局并复用按目标匹配的增益包络。空间区域在 Voice 效果之后直接送往返回 Bus，独立于普通 Send 图。
- `set_bus_latency_compensation` 选择汇合 Bus。Control 按拓扑计算处理延迟差、检查预算和准备延迟线；Renderer 保留长度和目标未变的历史，旧计划由控制线程回收。仅补偿 Bus 效果声明的固定延迟。
- Master 不能作为 Send 源，禁止自 Send；`set_bus_send` 可新增或更新（5ms 平滑）Send 增益，默认 0..16。
- Solo 传播同时沿父 Bus 与 Send 目标传播，Solo 源 Bus 时其 Return Bus 保持可听。
- Snapshot：Control 跟踪 Bus、Send 与实例索引对应的效果器参数（含内置构造初值）。`apply_snapshot` 发布单条预构建命令，在 Block 边界整体应用；已有增益沿用平滑，额外 Send 被删除并释放槽位。Snapshot 不包含效果器拓扑变化。

### 6.5 音量平滑

- Bus 音量使用 `SmoothedValue`（线性、5ms），初始 1.0。
- `set_bus_volume` 控制快照内的基础推子；`set_user_volume` 独立于快照。`push_mix_layer` 预留单个层号，一条命令携带各 Bus 的目标。各层按自己的时长过渡，乘积统一限幅。Pop 让该层回到单位增益；所有关联 Bus 退出完毕，Renderer 才清除 64 位占用掩码中的对应位。队列满时撤销预留。详见 [信号路径](MIDDLEWARE.md)。
- `set_voice_volume` 同样使用 5ms 平滑。

---

## 7. DSP 系统

### 7.1 Trait 与 Block 协议

```rust
pub trait AudioEffect: Send {
    fn name(&self) -> &'static str;
    fn prepare(&mut self, config: &AudioConfig);     // 控制线程，可分配
    fn process(&mut self, buffer: &mut AudioBuffer, frames: usize); // 音频线程，零分配
    fn reset(&mut self);
    fn set_param(&mut self, param: &str, value: f32) -> bool { false }
    fn params(&self) -> &'static [ParamDesc] { &[] }
    fn param_value(&self, _param: &str) -> Option<f32> { None }
    fn tail_frames(&self) -> usize { 0 }
    fn latency_frames(&self) -> usize { 0 }
    fn resident_bytes(&self) -> usize { 0 }
    fn supports_handoff_reset(&self) -> bool { true }
}
```

- `process` 接收显式 `frames`：Buffer 始终按 `max_block_size` 分配，但每次只处理本次回调的实际帧数，使延迟/尾音在变长回调下保持正确。
- `prepare`、效果名称、参数表和快照初值在控制侧读取。提交失败先解锁再释放效果，允许析构函数重入查询。`resident_bytes` 计入装箱对象及自有堆缓冲的容量，`supports_handoff_reset` 决定交接时是否重置。效果链尾音、延迟和计费采用饱和加法。

### 7.2 内置效果器

| 效果 | 说明 |
| --- | --- |
| `Gain` | 线性增益范围 0..4，默认 5 ms 平滑；`set_gain_immediate` 立即切换。 |
| `Pan` | 等功率立体声声像，`pan ∈ [-1, 1]`，5ms 平滑；Mono 不变。 |
| `Biquad` | RBJ 二阶滤波器：`FilterKind::LowPass` / `HighPass`，TDF-II，每声道独立状态。 |
| `Delay` | 反馈延迟线，`delay_ms` / `feedback` / `mix`；环形缓冲在 `prepare` 分配，`max_delay_ms` 默认 2000ms。 |
| `Limiter` | 降低阈值立即限幅，升高阈值用 5 ms 平滑。指数释放时间为 1..2000 ms。 |
| `Compressor` | 立体声联动前馈压缩器；阈值、比率、拐点和补偿增益用 5 ms 平滑，修改 attack/release 保留检测包络。 |
| `Reverb` | Freeverb 风格混响（每声道 8 Comb + 4 Allpass），`room_size` / `damping` / `wet` / `dry` / `width` 均用 5 ms 平滑；缓冲在 `prepare` 分配。 |
| `Chorus` | 立体声调制延迟合唱（右声道 LFO 相差 90°），参数 `rate_hz` / `depth_ms` / `delay_ms` / `mix` / `feedback`；参数平滑，环形缓冲在 `prepare` 分配。 |

`EffectChain` 按插入顺序处理，预留容量 `max_effects_per_bus`；`push` 满时返回 `Err(effect)` 以便归还 garbage 队列。

### 7.3 参数平滑

`SmoothedValue` 是线性 ramp：

```rust
let mut gain = SmoothedValue::new(1.0, sample_rate, 5.0); // ms
gain.set_target(0.0);
for frame in 0..frames { let g = gain.next(); ... }
```

- 新目标从**当前插值值**开始，避免中途打断产生跳变。
- 多声道时每帧调用一次 `next()`，同一帧的所有声道共享同一个值。

### 7.4 运行时自动化与边界

- Biquad 改频率和 Q 时用 5ms 交叉淡化切换两套固定系数，过渡中再次改参合并至下一轮。Delay 用 5ms 平滑分数读头、反馈和湿声；重置时失效历史，避免扫描整条延迟线。

- 控制侧将 `EngineControl::set_bus_effect_param` 解析为稳定索引，发送 `AudioCommand::SetBusEffectParamAt`；参数名使用固定 32 字节内联 `ShortName`。
- 支持每 Voice 效果链，源结束后进入独立的零输入尾音阶段，按实际结束帧计时。
- 不支持效果器移除（避免音频线程 drop）。
- 没有动态 DSP Graph；Master/Bus 的 Effect Chain 是固定顺序。
- Voice Gain/Pitch/Pan 支持分层 Parameter。Bus 滤波与 Send 使用全局值，Control 侧选择优先级并计算目标。效果旁路使用预分配干声缓冲，湿声历史持续推进，见[动态混音](mixing/MIX_AUTOMATION.md)。

---

## 8. Asset Pipeline

```text
Path / bytes
   │  kokoro-decoder（Symphonia）
   ├── DecompressOnLoad（默认，load_file / load_bytes）
   │      DecodedAudio @ 原始采样率
   │      resample → 引擎采样率
   │      AudioAsset { source: AssetSource::Decoded(Arc<AudioBuffer>) }
   │
   └── Streaming（load_file_streaming / load_bytes_streaming）
          StreamDecoder::open 探测元数据
          AudioAsset { source: AssetSource::Streaming(Arc<StreamingSource>) }
          播放时：控制线程创建 StreamSession（每引擎最多两个共享解码线程
                  + rtrb 无锁环形缓冲，预填充 2048 帧/或到 EOF）
                  → Producer 解码/重采样为 stereo StreamFrame → Audio Thread 逐帧消费
   │
   ▼
ClipDefinition { asset: Arc<AudioAsset>, ... }
   │  EventDefinition::clips
   ▼
Arc<RegisteredEvent> ── Play command ──▶ Audio Thread
```

- 支持的容器/编码：WAV、OGG/Vorbis、FLAC、PCM（由 workspace `symphonia` features 启用）。
- 解码与重采样默认在控制线程完成，产物通过 `Arc<AudioBuffer>` 共享给音频线程。整段和流式解码共用 PCM 写入逻辑，在重采样前将非有限样本清零。异步任务在工作线程构造 `PreparedPcm`，轮询发布时无需扫描样本。
- Streaming：每路有独立立体声环（`target_rate / 4`，限 2048..65536 帧）。共享 worker 优先补充余量最少的环，等水位轮转，每次最多产出 1024 帧。欠载输出静音并保留游标。单轨 WAV、FLAC、OGG/Vorbis 支持按输出帧定位到前序包，保留绝对采样相位、滤波历史和 Vorbis 预解码；无法精确定位时重开顺序跳帧。兼容播放等待预填充，实例接口异步预读。`maintain()` 释放旧会话，销毁流管理器时统一 join。
- `seek_voice(handle, seconds)` 在控制侧按循环区间归一化目标，worker 和逻辑游标使用同一帧。默认模式锁外同步开流，新旧会话重叠计费；复核 `stream_id` 后才替换，失败保留旧会话。管理模式通过 `maintain()` 异步先关后开，可在单许可下工作。
- 异步加载：使用按需启动的 2 个工作线程、最多 16 个未轮询完成的句柄。分块解码支持协作取消；完成结果在 `poll_asset_load` 时注册，保留原始采样率。
- 内存预算：统计已注册/仍被引用的资产 payload 与异步加载暂存 payload。`unload` 只移除映射，仍被资产/Event/Voice 引用保活的资产继续计费。此预算不等同进程 RSS，详细范围见稳定性说明。
- `configure_streams` 在首次开流前设许可上限，默认 R+1；`stream_usage` 返回占用数和环负载（含每个会话 2 KiB 变速历史）。10 分钟实时流式验收通过 `standalone-player --soak-seconds 600` 执行，结果见 `docs/TESTING.md`。
- `AssetManager`：
  - `load_file(path)`：按规范化路径缓存，返回 `AssetId`。
  - `load_bytes(key, bytes, extension)`：按 `key` 缓存（Godot 适配层用 `res://` 路径作 key）。
  - `insert_buffer(name, buffer, original_sample_rate)`：注册已解码/生成的内存音频。
  - `get_by_name` 优先查编码字节的 key，再查文件主名或手动 PCM 名。路径与字节缓存相互独立，热重载只替换对应字节 key 的内容。
  - `get` / `is_current` / `unload` / `clear`。注册、替换和 Bank 发布都检查采样率和 `Arc` 身份，避免跨引擎 ID 碰撞和过期引用。
- `load_asset_bytes` 通过 `Cursor<Vec<u8>>` 支持 Godot `FileAccess` 读到的打包资源，导出后仍可用。
- `unload_asset` 只移除 AssetManager 中的映射；已经注册的 Event 仍持有 `Arc<AudioAsset>`，已播放的 Voice 仍持有 `Arc<EventDefinition>`，因此不会出现悬垂指针。要真正释放内存需同时注销相关 Event 并等待 Voice 结束。
- 完整、异步和流式降采样共用 Blackman 窗 sinc 低通，单侧长度为 `min(ceil(16 × 输入率 / 输出率), 256)`。流式分块保留左侧历史并等足右侧数据，确保与整段处理一致。显式 `resample_linear` 保留原线性语义。

### 8.1 Event 选择、调度与 Voice 效果

- **Event 运行时状态**：Control 统一执行两种源模式的 Clip 选择与 Sequential/Shuffle 推进；`max_event_states` 限制同时注册的有状态事件。同名替换保留 `EventId`、并发组与已有冷却记录，重置选片序列。注销时释放注册额度，存量 Voice 保留旧定义。
- **Loop Region**：`ClipDefinition.loop_start_frames` / `loop_end_frames` 在 Voice 渲染解码资产时于 `loop_end_frames` 回绕到 `loop_start_frames`；Streaming 资产由生产者在循环终点（或 EOF）回到循环起点，与 Seek 及整段循环一致。
- **Sample-Accurate Scheduler**：`collect_starts` 每块一次，收集半开区间内到期且未暂停的项，按采样位置和句柄排序，使用预分配的分段缓冲。`schedule_event_after` 提供相对时间；`schedule_event_quantized` 迟到时移到下一格。其余迟到策略见 [中间件设计](MIDDLEWARE.md)。
- **每 Voice 效果**：每个 Voice 预分配 `EffectChain::new(max_effects_per_voice)`；`add_voice_effect` 在控制线程 `prepare` 后通过命令插入；渲染来源后对 Voice scratch 运行效果链。有尾音的效果会延长 Voice 生命周期（`tail_remaining` 按 `EffectChain::tail_frames()` 消耗静音尾音），Voice 结束/抢占/被拒绝时效果通过 `EffectChain::pop` 逐个归还 garbage，避免音频线程 drop。Voice 重用前会清空/重置状态，防止效果泄漏。

---

## 9. Spatial Audio

### 9.1 数据

- Listener：`position`、`forward`（默认 `-Z`）、`up`（默认 `+Y`）。
- `spatialize_from` 允许距离参考点与 Listener 分开；`set_attenuation_position(None)` 恢复跟随。声像与前后仍由 Listener 决定。
- `Listener::right()` = `normalize(forward × up)`（默认 `+X`）。
- `SpatialScene` 预留 `max_emitters` 项，按单调 ID 排序，记录位置、速度及各视角带时间戳的遮挡。移除时释放表项并冻结受影响 Voice 的最后位置。

### 9.2 衰减模型

```rust
pub enum AttenuationModel {
    None,
    Linear,
    Curve(AttenuationCurve),           // 最多 6 个内部节点，隐含两端
    InverseDistance { rolloff: f32 },  // gain = min / (min + rolloff * (d - min))
    Exponential { rolloff: f32 },      // gain = (min / d)^rolloff
}
```

- `d <= min_distance`：1.0（再乘 `config.gain`）。
- `d >= max_distance`（且 `max > min`）：0.0（硬截止）。
- 最终增益 clamp 到 `[0, 16]`。
- `SpatialConfig::gain` 额外乘到衰减后增益。

### 9.3 声像

- 相对方向 `dir = normalize(emitter - listener)`。
- `pan = dot(dir, listener.right()) ∈ [-1, 1]`。
- 等功率声像：`angle = (pan + 1) * π/4`，`left = cos(angle)`，`right = sin(angle)`；中心为每个声道 `0.7071`（-3dB 等功率）。
- 非空间 Voice 的左右增益均为 1.0（不做中心 -3dB 衰减）。
- `SpatialOutput` 还提供 `distance`、`gain`、`behind`（`dot(dir, forward) < 0`）。

### 9.4 移动 Emitter

- `KokoroAudioEmitter3D` 每帧调用 `set_emitter_position`；只更新位置时速度归零。
- Voice 渲染时每个 Block 计算目标左右增益，通过 `SmoothedValue` 逐帧过渡，避免更新步进造成 click。
- `spatialize_listeners` 按每个视角的可听功率加权合成 Doppler，真实和按时间推进的虚拟声共用源时钟。区域混响、遮挡和分屏合成见[空间音频](SPATIAL_AUDIO.md)。
- 双耳模式的卷积历史按真实槽预留，内置模型与外部脉冲共用直接 FIR。空间音源在双耳处理后依次经过遮挡低通、Parameter 声像、Voice 效果和区域发送。外部数据由宿主解析。

---

## 10. Godot Adapter

> 代码与独立文档已迁移至 [kokoro-godot](https://github.com/xmimu/kokoro-godot) 仓库，以下保留适配层架构说明。

### 10.1 设计原则：一个全局 AudioStream

```text
Godot SceneTree
      │
  KokoroAudioManager (Node, autoload)
      │  持有 EngineControl
      │  创建 AudioStreamPlayer（子节点）
      ▼
MiddlewareAudioStream (AudioStream)
      │  持有 Arc<Mutex<Option<EngineRenderer>>>
      │  instantiate_playback() 把 Renderer 移入 Playback
      ▼
MiddlewareAudioPlayback (AudioStreamPlayback)
      │  _mix(buffer: AudioFrame*, rate_scale, frames) -> frames
      │  逐 chunk 调用 renderer.render_interleaved(...)
      ▼
Rust AudioEngine（所有 Voice 在内部分配与混音）
      ▼
Godot AudioServer
```

- **不是**每个 Voice 对应一个 Godot `AudioStreamPlayback`；全部 Voice 在 Rust 内部混音成一个立体声流，更接近 FMOD Core Mixer，也避免 Godot/Rust 双方重复管理播放实例。
- `MiddlewareAudioStream::instantiate_playback(&self) -> Option<Gd<AudioStreamPlayback>>`：
  - 从 `slot` 取出 `EngineRenderer`（若已被占用则返回一个静音 Playback）；
  - 按 Renderer 的 `max_block_size` / `channels` / `sample_rate` 预分配 Playback 内的 f32 scratch；
  - 返回 `Some(playback.upcast())`。
- `MiddlewareAudioPlayback::mix_rawptr`：
  - `unsafe fn`，接收 `RawPtr<*mut AudioFrame>`（Godot `AudioFrame` 为 `{ left: f32, right: f32 }`）；
  - 未播放或 Renderer 不存在时写静音；
  - 按 `max_block_size` 分块调用 `renderer.render_interleaved`，把 f32 交错数据转成 `AudioFrame`；
  - 忽略 `rate_scale`（0.1 限制）；
  - 返回写入帧数。
- `Drop for MiddlewareAudioPlayback` 把 `EngineRenderer` 放回 `slot`，支持 Godot 重新实例化 Playback。
- 播放位置由 Playback 自身累计的 `frames_rendered / sample_rate` 提供（`get_playback_position`）。
- `get_stream_name` = `"KokoroMiddlewareAudioStream"`，`get_length` = `0.0`（无限流），`is_monophonic` = `true`。

### 10.2 类与资源

| 类 | 基类 | 职责 |
| --- | --- | --- |
| `KokoroAudioManager` | `Node` | 作为 `AudioManager` Autoload 使用；创建引擎、加载事件、启动全局输出；暴露播放/Bus/空间/效果器/Stats API |
| `AudioEvent` | `Resource` | 数据驱动事件定义（导出属性，见 kokoro-godot 仓库 docs/GODOT.md） |
| `AudioBank` | `Resource` | 一组 `AudioEvent` |
| `KokoroAudioEmitter3D` | `Node3D` | 分配 `EmitterId`，每帧同步全局位置，提供 `play_event()` |
| `KokoroAudioListener3D` | `Node3D` | 每帧根据全局 Transform 更新 Listener（`forward = -basis.col_c()`，`up = basis.col_b()`） |
| `MiddlewareAudioStream` | `AudioStream` | 承载 Renderer 槽位，实例化 Playback |
| `MiddlewareAudioPlayback` | `AudioStreamPlayback` | 在 `_mix` 中驱动 Rust Renderer |

### 10.3 资源加载与生命周期

- `KokoroAudioManager::_ready()`：
  - 读取 `AudioServer::get_mix_rate()` 作为引擎采样率（非法时回退 48000），固定 2 声道、512 帧 Block；
  - `create_engine` → `MiddlewareAudioStream::new_gd()` + `install(renderer)`；
  - 创建 `AudioStreamPlayer` 子节点，`set_stream`，`play()`；
   - 遍历导出的 `events` 与 `banks`，通过 `FileAccess` 读取字节，构建 `BankUpdate`，校验后一起发布素材与事件。
- `KokoroAudioManager::add_event(event)`：GDScript 运行时创建 `AudioEvent` 后立即注册（Demo 使用）。
- `KokoroAudioManager::reload_events()`：重读同路径字节；失败返回 false，保留旧素材和定义。自动创建的 Bus 独立保留。
- `KokoroAudioManager::process()`：每帧调用 `control.maintain()` 回收 garbage。
- Bus 名称在事件/效果器/音量设置时**按需创建**（`ensure_bus`）；空名或 `"Master"` 映射到 `BusId::MASTER`。
- Bus 效果器便捷方法：`add_gain_effect` / `add_lowpass_effect` / `add_highpass_effect` / `add_delay_effect` / `add_limiter_effect`。
- AudioEvent 没有单独的 `AudioBank` 编译器；`.tres` 中直接配置事件即可。

### 10.4 版本与构建

- `godot` crate 0.5.6，启用 `api-4-5`；`.gdextension` 的 `compatibility_minimum = 4.5`。
- 输出库类型 `cdylib`，入口符号 `gdext_rust_init`。
- Godot 适配层的构建脚本位于独立仓库 `kokoro-godot/tools/build.sh` 与 `build.ps1`，编译并输出动态库到 `addons/kokoro/bin/`，同步到 `demo/addons/kokoro/`，首次构建时准备扩展清单。

---

## 11. C ABI（FFI）

`kokoro-ffi` 提供不透明 `KokoroEngine` 句柄与显式驱动渲染接口：

- `kokoro_engine_create/destroy`
- `kokoro_engine_load_asset_file/bytes`
- `kokoro_engine_create_bus` / `set_bus_volume/mute/solo`
- `kokoro_engine_register_event`（`KokoroEventDesc`）/ `unregister_event`
- `kokoro_engine_play_event` / `play_event_at` / `stop` / `stop_all` / `pause` / `resume`
- `kokoro_engine_set_voice_volume/pitch/position`
- `kokoro_engine_create_emitter` / `set_emitter_position` / `set_listener`
- `kokoro_engine_render_interleaved(engine, out, frames)`
- `kokoro_engine_stats(engine, out_stats)` / `maintain` / `audio_time_seconds`

设计要点：

- 所有函数 **panic-safe**（`catch_unwind`）并做空指针检查。
- 错误码为负，包含独立的 `BUSY`、`QUEUE_FULL`、`CAPACITY`、`CLOSED`、`BUDGET`。返回句柄的提交接口可通过 `kokoro_last_handle_error()` 获取本线程的状态。
- 结构体均为 `#[repr(C)]`，数组通过指针 + 数量传递；可选 float 数组为 NULL 时使用默认值。
- C 侧负责驱动 `kokoro_engine_render_interleaved`，可以将结果送入任意音频 API。
- C 控制调用可并发执行并与渲染重叠；整个引擎只创建共享引用，Renderer 的 `UnsafeCell` 由非阻塞原子标志独占访问。并发 render 返回 `KOKORO_ERR_BUSY`；destroy 前必须停止并等待所有调用。
- ABI 在 0.1 未冻结；接口变更会在 CHANGELOG 标注。
- `kokoro_engine_schedule_instance` 返回可查询的对象实例；`kokoro_engine_poll_voice_event` 通过 `KokoroVoiceEvent` 返回目标与实际帧、素材版本、对象、实例、Voice、Bus 及虚拟化原因。0.4 扩大了该结构，调用方须重新编译。

---

## 12. Offline Renderer 与确定性

- `kokoro-backend::render_offline(renderer, frames) -> AudioBuffer`：调用 `renderer.render_planar_offline`，无需声卡。即时播放按提交顺序等待预读，预约播放到期时等待预读。消费时保留插值和变速跳帧所需的前瞻数据；等待期间采样时钟保持不变。
- `render_offline_to_wav` / `write_wav_file`：16-bit PCM WAV 写出（`hound`）。
- `render_offline_with_logic` 逐内部块发布计划，渲染后执行维护。异步开流、重新预读和 I/O 完成时刻受后台进度影响。对已就绪的 PCM：
  - 相同配置、相同命令序列、相同分块调用 → 相同 PCM 输出。
  - 测试 `interleaved_and_planar_render_match`、`renderer_splits_large_callbacks_deterministically` 验证了两种驱动方式与不同 Block 大小下时钟/输出行为一致。
- `render_planar` / `render_interleaved` 支持任意帧数，内部自动按 `max_block_size` 切块，因此宿主回调大于或小于 Engine Block 都不会出错。

---

## 13. 目录结构

```text
kokoro/
├── Cargo.toml                     # workspace、统一依赖与 profile
├── Cargo.lock / .github/workflows/ci.yml
├── LICENSE / README.md / CHANGELOG.md
├── crates/
│   ├── kokoro-types/src/lib.rs
│   ├── kokoro-dsp/src/{lib,effect,smoothed,gain,pan,biquad,delay,limiter,compressor,reverb,chorus}.rs
│   ├── kokoro-decoder/src/{lib,stream}.rs + tests/testdata.rs
│   ├── kokoro-assets/src/lib.rs
│   ├── kokoro-spatial/src/lib.rs
│   ├── kokoro-mixer/src/lib.rs
│   ├── kokoro-engine/src/{lib,config,error,event,parameters,snapshot,command,rng,shared,stream,voice,control,renderer,instance,loader,logic,plan,source}.rs
│   │   └── control/{bank,mix,objects}.rs
│   ├── kokoro-engine/tests/{admission,async_load,engine,middleware,pipeline,realtime,regressions,streaming,virtualization,voice_envelope,voice_policy,voice_timeline}.rs
│   ├── kokoro-backend/src/{lib,error,offline,cpal_backend}.rs
│   ├── kokoro-ffi/src/{lib,middleware}.rs + include/kokoro.h + tests/{ffi.rs,header.c}
│   └── kokoro/src/lib.rs
├── examples/
│   ├── offline-render/src/main.rs
│   ├── standalone-player/src/main.rs
│   └── stress-test/src/main.rs
├── testdata/                  kokoro-testdata，仅测试和示例依赖，含音频、合成 HRTF 和事件清单
└── docs/{ARCHITECTURE,VOICE_MANAGEMENT,STABILITY,ROADMAP,PROGRESS,BENCHMARKS,API,TESTING,AUTHORING,GLOSSARY,MIDDLEWARE}.md
```

---

## 14. Voice 管理与虚拟通道（0.4 实现）

Voice 管理通过 `create_engine_with_voice_management` 显式启用；普通 `create_engine` 保持既有语义。启用后，Renderer 在创建阶段预分配真实、虚拟和预约暂存槽，并在回调中执行有界预算复核、槽位交接、虚拟时间推进和流式恢复。`EngineControl::tick_logic` 可在回调外发布带版本的优先级计划；Renderer 只采用仍完整、版本匹配且实例有效的计划。当前没有独立的 Audio Logic 线程。

组真实 Voice 上限、`reserved_real`、Max Within Radius、每事件虚拟化策略、恢复位置、有限音超时和效果器驻留预算均已实现。流式恢复通过控制侧维护与后台 worker 完成交接，音频回调不等待 I/O。完整状态表、容量推导、策略边界及验收证据见 [VOICE_MANAGEMENT.md](VOICE_MANAGEMENT.md) 与 [STABILITY.md](STABILITY.md)。

---

## 15. 决策记录（ADR 摘要）

| 决策 | 选择 | 理由 |
| --- | --- | --- |
| 线程间通信 | 独立的命令、回收与通知 SPSC 队列 | 音频端无需等待控制端发布 |
| Voice 引用 | 单调 `u64` Handle | 避免 generation/ABA；无须回传响应 |
| Event 传递 | `Arc<RegisteredEvent>` 随命令移动 | 复用只读定义与冷却状态；Clip 资源自动保活 |
| 缓冲布局 | Planar f32 | DSP 处理更简单；Backend/Godot 输出时交错化 |
| 重采样 | 统一到引擎采样率，降采样与加速播放前低通，原速直通 | 抑制折叠频率；变速使用预计算系数限制回调成本 |
| Effect 处理 | 固定链、Block + 显式 `frames` | 简单、可预测；避免动态图调度 |
| Godot 接入 | 单个全局 `AudioStreamPlayback` | 避免与 Godot 双份播放实例/Bus 管理重复 |
| 线程安全 | `rtrb` + 原子 Stats；控制侧 Mutex | 音频线程完全不触碰锁 |
| 垃圾回收 | 音频线程不 drop 堆对象，回收到 Control | 避免音频线程触发 free/allocator 非确定性 |
| 确定性 | 固定 RNG 种子、无时间/随机系统调用 | 离线测试与回归对比可复现 |
