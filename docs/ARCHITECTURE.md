# Kokoro 架构设计

本文档描述 Kokoro 0.1 的总体架构、线程模型、核心数据结构和关键决策。目标读者是后续维护者与希望深入集成 Kokoro 的开发者。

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
│  │  Event Registry      │      │  Event selection / RNG    │ │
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
| `kokoro-decoder` | WAV/OGG/FLAC 解码、`decode_file` / `decode_bytes`、线性重采样 | types, symphonia |
| `kokoro-assets` | `AssetManager`、`AudioAsset`、按路径/名称缓存、卸载 | types, decoder |
| `kokoro-spatial` | Listener/Emitter 计算、衰减模型、等功率声像、Doppler 数学函数 | types |
| `kokoro-mixer` | 固定容量 Bus 树、音量/静音/独奏、效果链、混音 | types, dsp |
| `kokoro-engine` | Control/Renderer 拆分、命令队列、Voice/Event、并发/抢占、Stats | types, dsp, assets, mixer, spatial |
| `kokoro-backend` | CPAL 实时流、离线渲染、WAV 写出 | types, engine, cpal(可选), hound |
| `kokoro-ffi` | C ABI 包装、`include/kokoro.h` | types, engine, assets, spatial |
| `kokoro-godot` | GDExtension 类与自定义 AudioStream | godot, engine 等 |
| `kokoro` | 门面 crate、模块重导出、`prelude` | 所有核心 crate + backend |

> **约束**：`kokoro-engine` 及其以下 crate 永远不依赖 `godot` 或 `cpal`。

---

## 3. 线程与所有权模型

### 3.1 三个执行域

| 执行域 | 线程 | 职责 |
| --- | --- | --- |
| Control | 游戏主线程 / Godot 主线程 / 宿主线程 | 加载/解码资源、注册 Event、创建 Bus、发送命令、读取统计、回收垃圾 |
| Audio | Godot `_mix()`、CPAL callback 或离线调用者 | 独占 `EngineRenderer`：消费命令、Voice 管理、混音、DSP、空间化、输出 PCM |
| Background | `kokoro-stream-*` / `kokoro-asset-load` 线程 | Streaming 后台解码与预读、异步资产解码/重采样 |

0.1 中只有 Control 与 Audio 两个执行域；0.2 新增 Background 执行域，但音频线程仍保持零分配/零阻塞。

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
- `EngineShared`：`Arc` 共享，内部**只有原子变量**（统计、音频时钟、峰值）。

**拒绝** `Arc<Mutex<AudioEngine>>` 形式：音频线程不能等待控制线程，控制线程也不能在音频回调期间持有任何会阻塞的锁。

### 3.3 命令队列

使用 `crossbeam_queue::ArrayQueue<AudioCommand>`（有界、无锁、固定容量 `max_commands`）。

```rust
enum AudioCommand {
    Play { handle, event: Arc<EventDefinition>, options: PlayOptions },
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
    SetEmitterPosition { emitter, position },
}
```

- `EngineControl` 通过 `ArrayQueue::push` 入队；`EngineRenderer` 每个 Block 开头 `pop` 直到空。
- 队列满时 `push` 返回 `Err`，控制侧增加 `dropped_commands` 并返回 `EngineError::CommandQueueFull`。
- 命令顺序在单生产者下天然 FIFO，因此 `create_bus` 先于引用该 Bus 的 `Play` 到达。

### 3.4 Garbage 回收

音频线程不能 drop 可能触发堆释放的 Rust 对象。Kokoro 采用**垃圾回收队列**把对象归还 Control Thread：

```rust
enum Garbage {
    Event(Arc<EventDefinition>),   // Voice 结束后归还
    Effect(Box<dyn AudioEffect>),  // Effect 添加失败、Voice 结束/抢占时归还
    Name(Arc<str>),                // AddBus 失败时归还
    Stream(StreamHandle),          // Streaming Voice 结束/被 Seek 替换时归还
}
```

- `ArrayQueue<Garbage>` 容量 `max_voices + max_commands + 16`。
- Renderer 还有一个预分配的 `VecDeque<Garbage>`（`pending_garbage`），队列暂满时暂存，保证不丢对象、不误释放。
- Control 侧 `maintain()` / `stats()` / `KokoroAudioManager::process()` 会调用 `drain_garbage()` 真正释放。

### 3.5 音频线程实时安全契约

**必须遵守**：

1. 不分配/释放堆内存（所有缓冲、Vec 容量在引擎创建时预留）。
2. 不加锁、不等待、不做系统调用、不读写文件。
3. 不写日志、不调用 `format!`、不访问 Godot API。
4. `Arc::clone` / `Arc` 引用计数增减为原子操作，允许；但不要长期持有额外引用。
5. 所有可能失败并携带所有权对象的操作（`play` 被拒绝、效果添加失败）都必须把对象送入 garbage 队列。

**实现层面的保障**：

- `Voice`、`Mixer`、`EmitterSlot`、`AudioBuffer` 全部预分配。
- `EffectChain` 的 `Vec` 预留容量；`Delay` 的环形缓冲在 `prepare`（控制线程）分配。
- `VecDeque::with_capacity` 预分配 garbage 暂存区。
- Renderer 的降混/空间化只使用栈变量和预分配数组。
- 唯一的 `assert!` 在 `render_planar` 的声道数校验（属于调用方契约错误）。

---

## 4. 核心数据结构

### 4.1 标识符与 Handle

```rust
pub struct AssetId(pub u64);
pub struct EventId(pub u64);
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

- `EventDefinition` 由 Control 侧注册后存入 `Arc`，`Play` 命令只携带 `Arc` 的移动。
- Voice 持有同一个 `Arc<EventDefinition>`；Clip 的 `Arc<AudioAsset>` 因此自动保活，即使事件被注销也能播完当前 Voice。
- `EventDefinition` 注册时校验：名称非空、clips 非空、volume >= 0、pitch > 0、fade/randomization 范围、权重合法（WeightedRandom 总权重 > 0）、目标 Bus 已存在。

### 4.4 Voice

Voice 是音频线程上真正消耗资源的对象：

```rust
struct Voice {
    active: bool,
    handle: VoiceHandle,
    event: Option<Arc<EventDefinition>>,
    event_id: EventId,
    clip_index: usize,
    cursor: f64,                  // 源资产帧位置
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

Voice 池固定大小 `max_voices`，按线性扫描查找空闲槽位与 Handle（0.1 针对 128~512 Voice 足够；后续可替换为 Open-Addressing 表或 Slab）。

### 4.5 `EngineShared` 与 `EngineStats`

`EngineShared` 中只有 `AtomicU32` / `AtomicU64`：

- `active_voices`、`peak_voices`
- `total_plays`、`completed_voices`、`stolen_voices`、`rejected_plays`
- `commands_processed`、`dropped_commands`
- `sample_position`（音频时钟，单位帧）、`last_block_frames`
- `master_peak_bits`（主输出绝对峰值，f32 bits 单调 `fetch_max`）

`EngineControl::stats()` 返回快照，并顺带回收 garbage。

### 4.6 RTPC / Switch / State 参数系统

参数系统在 Renderer 内使用固定容量、无分配的槽位表保存（位于 `parameters.rs`）：

- `RtpcSlot { active, name: ShortName, value: f32 }`：全局连续参数，默认值 0.0。
- `SwitchSlot { active, group: ShortName, value: ShortName }`：全局 Switch 组当前值。
- `StateSlot { active, group: ShortName, state: ShortName }`：全局 State 组当前值。
- 名称统一为 1..=32 字节的内联 `ShortName`，Control 侧校验后通过指令下发；音频线程不分配/释放字符串。
- 容量由 `EngineConfig.max_rtpcs` / `max_switches` / `max_states`（默认各 64）决定，表满时新的未知组会被忽略。

**RTPC 绑定**：`EventDefinition.rtpc_bindings: Vec<RtpcBinding>`，每个绑定把某个全局 RTPC 值从 `[input_min, input_max]` 线性（clamp）映射到 `[output_min, output_max]`：

- `RtpcTarget::Gain`：乘到 Voice 增益上；多个绑定相乘，负值按 0 处理。
- `RtpcTarget::Pitch`：乘到播放速率上；最终 clamp `[0.01, 16.0]`。
- `RtpcTarget::Pan`：相加后 clamp `[-1, 1]`，以立体声 balance 方式应用（`pan > 0` 衰减左声道，`pan < 0` 衰减右声道）；Mono 输出忽略 pan。
- Voice 使用 `rtpc_gain` / `rtpc_pitch` / `rtpc_pan` 三个 `SmoothedValue`（5ms），每个 Block 根据当前 RTPC 值更新目标，逐帧平滑；新 Voice 以当前 RTPC 求值结果初始化，不会从默认值跳变。

**Switch / State**：`ClipDefinition` 可带 `switch_requirements` / `state_requirements`（`with_switch` / `with_state`）：

- 播放 Event 时，只考虑所有要求都匹配当前全局 Switch/State 的 Clip。
- `SelectionMode::Single` 取第一个匹配 Clip；`Random` / `WeightedRandom` 在匹配 Clip 中按原策略选择。
- 没有任何匹配 Clip 时，本次播放被拒绝并计入 `rejected_plays`。
- Switch / State 在 **Play 时**求值，不改变已经播放中的 Voice；RTPC 则对存量 Voice 实时生效。

---

## 5. 一次播放的生命周期

```text
Game Thread                                   Audio Thread
    │
    │ control.play_event_with("SFX.Gun", opts)
    │  ├─ 查 Event Registry -> Arc<EventDefinition>
    │  ├─ 校验选项
    │  ├─ 分配 VoiceHandle(monotonic)
    │  └─ push AudioCommand::Play
    │──────────────────────────────────────────────▶│
    │                                               │ render_block()
    │                                               │ 1. flush garbage
    │                                               │ 2. process commands
    │                                               │    └─ handle_play:
    │                                               │        ├─ 并发限制检查 / StealOldest
    │                                               │        ├─ 找空槽 / 全局 Voice Stealing
    │                                               │        ├─ 选择 Clip（RNG）
    │                                               │        ├─ 计算随机音量/音高
    │                                               │        └─ Voice::activate
    │                                               │ 3. mixer.begin_block
    │                                               │ 4. render_voices -> 加入 Bus
    │                                               │ 5. mixer.process -> Master 输出
    │                                               │ 6. 更新原子统计/时钟
    │◀──────────────────────────────────────────────│
    │                                               │ 下一 Block: Play 生效并输出声音
```

### 并发与 Voice Stealing

1. **Event 级并发**：若 `event.concurrency.max_instances > 0` 且当前同一 `event.id` 的 active Voice 数达到上限：
   - `Reject`：拒绝新请求，`rejected_plays += 1`，事件 Arc 进 garbage。
   - `StealOldest`：立即停止该事件最老的 Voice（最小 Handle），`stolen_voices += 1`，然后继续启动新 Voice。
2. **全局 Voice 池**：若没有空槽：
   - 选出 `(priority, handle)` 最小的 active Voice（即优先级最低、同优先级最老）。
   - 若 `victim.priority <= 新 Voice priority`，抢占该 Voice；否则拒绝新请求。
   - 抢占为立即停止（不淡出），保证活跃数不超过 `max_voices`。

### 停止、暂停与淡出

- `stop(handle)`：使用事件默认 `fade_out_ms`；`fade_out_ms == 0` 或播放中已暂停时立即停止；否则进入 `stopping` 状态，按线性包络淡出，结束后释放并 `completed_voices += 1`。
- `stop_with_fade(handle, ms)`：自定义淡出时间；`0` 等同立即停止。
- `stop_all()` / `stop_all_with_fade(ms)`：遍历所有 active Voice。
- `pause(handle)`：输出静音且不推进 cursor / 淡出 / 平滑状态；Voice 仍占槽位。
- `resume(handle)`：继续。
- 自然结束（非循环且 cursor 到达末尾）与淡出结束都会进入 `completed_voices`。

### Voice 渲染细节

- **播放速率**：`rate = (base_pitch * pitch_factor * rtpc_pitch_smoothed).clamp(0.01, 16.0)`。
  - 因为 Asset 已重采样到 Engine 采样率，`rate = 1.0` 即原速。
  - 采样点使用线性插值：`x0 + (x1 - x0) * frac`。
- **声道映射**：
  - 源 mono → 输出 stereo：左右相同。
  - 源 stereo → 输出 stereo：L/R 独立。
  - 源 stereo → 输出 mono：`(L+R) * 0.5`。
- **循环**：`LoopMode::Loop` 时 cursor 按源长度取模；`LoopMode::Once` 到达末尾后结束。
- **增益**：
  `sample_out = sample_in * base_gain * user_volume_smoothed * fade_in * fade_out * rtpc_gain_smoothed * spatial_gain * rtpc_pan_balance`
  （`rtpc_pan_balance` 仅立体声；Mono 忽略）
- **Fade-in**：前 `fade_in_frames` 帧线性 0→1；`fade_in_ms = 0` 时无淡入。
- **Fade-out**：`stopping` 时剩余淡出帧线性 1→0。
- **空间化**：每个 Block 根据 Listener / Emitter 位置计算目标左右增益，通过 `SmoothedValue`（5ms）逐帧平滑，避免移动声源时出现 click。
- **随机化**：XorShift64 固定种子 `0x6b6f_6b6f_726f_5f01`，选择 Clip 与随机音量/音高共享一个 RNG，离线渲染可完全复现。
  - `volume_randomization = r`：因子 ∈ `[1-r, 1+r]`，下限裁剪到 0。
  - `pitch_randomization = r`：偏移 ∈ `[-r, +r]` 半音，因子 `2^(semitones/12)`。
- **选 Clip**：
  - `Single`：第 0 个。
  - `Random`：均匀随机。
  - `WeightedRandom`：按权重累加采样；总权重 <= 0 时回退第 0 个。

### 空间化接线条件

- 当 `event.spatial.enabled == true` 且 `PlayOptions` 提供了 `position` 或 `emitter` 时，Voice 启用空间化。
- 若提供了 `position` / `emitter` 但事件没有开启 spatial，也会自动启用并使用 `event.spatial.config` 的默认/事件配置（`spatial_enabled = (event.spatial.enabled || has_position) && has_position`）。
- `set_voice_position` 会把 Voice 切到 `Fixed(position)` 并启用空间化。
- `EmitterId` 在 Renderer 的 `EmitterSlot` 表中查找；找不到时退化为 Listener 位置（中心、无衰减）。
- 0.1 中 `rate_scale`（Godot `_mix` 参数）与 Doppler 未接入 Voice 渲染。

---

## 6. Mixer

### 6.1 预分配与容量

`MixerConfig { audio, max_buses, max_effects_per_bus }`。

- `Mixer::new` 一次性创建 `max_buses` 个 `BusSlot`，每个包含：
  - 固定大小的 `scratch: AudioBuffer`（`max_block_size` 帧）
  - `EffectChain::new(max_effects_per_bus)`
  - `SmoothedValue` 音量（5ms）
- 第 0 个槽位固定为 Master（`BusId::MASTER`），其余初始 inactive；`add_bus` 只做原位激活，不分配。

### 6.2 Bus 树与处理顺序

- 新 Bus 的 `parent` 必须已经存在（默认 Master），因此父 Bus 的槽位索引永远小于子 Bus。
- `Mixer::process` 逆序（从高索引到低索引）处理，保证**子先于父**。
- 每个 Bus：
  1. `begin_block(frames)` 清空所有 active Bus 的 scratch 前缀。
  2. 引擎将每个 Voice 的渲染结果 `add_to_bus(bus_id, voice_scratch, frames)` 累加进目标 Bus 输入。
  3. `process(frames, out)`：
     - 计算 Solo 可听性（见下）。
     - 对每个 active Bus：如果 `audible && !muted`，按帧推进音量平滑并乘到 scratch，再运行 `EffectChain::process(scratch, frames)`；Master 写入输出缓冲；其他 Bus 加到父 Bus 的 scratch。
     - 如果不可听，只推进音量平滑，不处理效果、不向上传递。

### 6.3 Mute / Solo 语义

- 没有 Solo 时：`audible = true`。
- 有任意 Solo 时：
  - 初始化 `audible = solo`；
  - 逆序把子 Bus 的 `audible` 向上传播给父 Bus（父 Bus 是 Solo 的后代路径）；
  - 因此 Solo 某条 Bus 时，其祖先（含 Master）也保持可听，兄弟 Bus 静音。
- `muted` 与 Solo 相互独立：muted 的 Bus 始终不输出，即使被 Solo 或作为 Solo 的祖先。

### 6.4 Send / Return 路由

- 每个 Bus 预留 `max_sends_per_bus`（默认 4）个 `SendSlot { active, target, gain: SmoothedValue }`，在 `Mixer::new` 中预分配。
- Send 为 **post-fader**：Bus 经过音量平滑与效果链处理后的信号，除送往父 Bus 外，还按 Send 增益累加到目标 Bus 的输入 scratch。
- 目标 Bus 必须先于源 Bus 创建（`target.id < source.id`，Return Bus 应预先创建），这样在逆序处理时目标会在后续步骤中处理并应用自己的效果链。
- Master 不能作为 Send 源，禁止自 Send；`set_bus_send` 可新增或更新（5ms 平滑）Send 增益，默认 0..16。
- Solo 传播同时沿父 Bus 与 Send 目标传播，Solo 源 Bus 时其 Return Bus 保持可听。
- Snapshot：Control 侧跟踪 Bus 音量/Mute/Solo、Send 增益与通过 `set_bus_effect_param` 设置过的效果器参数；`save_snapshot(name)` 捕获当前状态，`apply_snapshot(name)` 通过常规 Bus/Send/EffectParam 命令恢复（沿用 5ms 平滑），不在快照中的 Send 会被静音（gain=0）。Snapshot 不包含效果器拓扑变化。

### 6.5 音量平滑

- Bus 音量使用 `SmoothedValue`（线性、5ms），初始 1.0。
- 用户 `set_bus_volume` 设置目标值；`process` 每帧推进一次，不会产生突变 Click。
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
    fn tail_frames(&self) -> usize { 0 }
    fn latency_frames(&self) -> usize { 0 }
}
```

- `process` 接收显式 `frames`：Buffer 始终按 `max_block_size` 分配，但每次只处理本次回调的实际帧数，使延迟/尾音在变长回调下保持正确。
- `prepare` 在 `EngineControl::add_bus_effect` 中自动调用（控制线程）；用户无需手动 prepare。

### 7.2 内置效果器

| 效果 | 说明 |
| --- | --- |
| `Gain` | 线性增益，`SmoothedValue` 5ms 平滑；`set_gain` / `set_gain_immediate`。 |
| `Pan` | 等功率立体声声像，`pan ∈ [-1, 1]`，5ms 平滑；Mono 不变。 |
| `Biquad` | RBJ 二阶滤波器：`FilterKind::LowPass` / `HighPass`，TDF-II，每声道独立状态。 |
| `Delay` | 反馈延迟线，`delay_ms` / `feedback` / `mix`；环形缓冲在 `prepare` 分配，`max_delay_ms` 默认 2000ms。 |
| `Limiter` | 瞬时 attack + 指数 release 的峰值限幅器，保证幅度不超过 threshold；用作 Master 安全限幅。 |
| `Compressor` | 立体声联动前馈压缩器，参数 `threshold_db` / `ratio` / `attack_ms` / `release_ms` / `makeup_db` / `knee_db`；dB 域 one-pole 包络，makeup 平滑。 |
| `Reverb` | Freeverb 风格混响（每声道 8 Comb + 4 Allpass，左右延迟微差），参数 `room_size` / `damping` / `wet` / `dry` / `width`；缓冲在 `prepare` 分配。 |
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

### 7.4 当前边界（0.1 / 0.2 第一阶段）

- 支持运行时通过 `EngineControl::set_bus_effect_param` / `AudioCommand::SetBusEffectParam` 修改 Bus 效果器参数；名称使用固定 32 字节内联 `ShortName`，音频线程不分配/释放堆字符串。
- 不支持每 Voice 效果链。
- 不支持效果器移除（避免音频线程 drop）。
- 没有动态 DSP Graph；Master/Bus 的 Effect Chain 是固定顺序。
- 暂无 RTPC/参数自动化曲线与效果器旁路开关（0.2 后续）。

---

## 8. Asset Pipeline

```text
Path / bytes
   │  kokoro-decoder（Symphonia）
   ├── DecompressOnLoad（默认，load_file / load_bytes）
   │      DecodedAudio @ 原始采样率
   │      resample_linear → 引擎采样率
   │      AudioAsset { source: AssetSource::Decoded(Arc<AudioBuffer>) }
   │
   └── Streaming（load_file_streaming / load_bytes_streaming）
          StreamDecoder::open 探测元数据
          AudioAsset { source: AssetSource::Streaming(Arc<StreamingSource>) }
          播放时：控制线程创建 StreamSession（每活跃 Streaming Voice 一个后台解码线程
                  + rtrb 无锁环形缓冲，预填充 2048 帧/或到 EOF）
                  → Producer 解码/重采样为 stereo StreamFrame → Audio Thread 逐帧消费
   │
   ▼
ClipDefinition { asset: Arc<AudioAsset>, ... }
   │  EventDefinition::clips
   ▼
Arc<EventDefinition> ── Play command ──▶ Audio Thread（只读，不分配）
```

- 支持的容器/编码：WAV、OGG/Vorbis、FLAC、PCM（由 workspace `symphonia` features 启用）。
- 解码与重采样默认在控制线程完成，产物通过 `Arc<AudioBuffer>` 共享给音频线程。
- Streaming：`AudioAsset.source` 为 `AssetSource::Streaming`；控制线程在播放时（对含 Streaming Clip 的 Event 在控制侧预选 Clip）创建 `StreamSession`，后台线程使用 `StreamDecoder` 增量解码并以 `rtrb` 环形缓冲推送 stereo 帧。缓冲容量约为 `target_rate / 4`（0.25 秒，2048..65536 帧）。音频线程通过 `StreamHandle` 无锁消费；欠载时输出静音并保留游标，下一块重试。Event 为 `Loop` 时 Producer 在 EOF 自动重新打开源，Voice 无需回绕。Voice 结束后 `StreamHandle` 进入 garbage 队列，控制线程停止并 join 后台线程。
- Streaming Seek：控制侧维护 `VoiceHandle -> VoiceStream { stream_id, source, looping }` 映射；`seek_voice(handle, seconds)` 创建从目标帧开始的新 `StreamSession`（Producer 通过跳过目标帧实现 Seek，循环时按源总帧数取模），发送 `AudioCommand::SeekStream` 替换 Voice 的 `StreamHandle` 并重置插值状态，旧 Stream 经 garbage 队列停止/join。
- 异步加载：`load_asset_file_async` / `load_asset_bytes_async` 在 `kokoro-asset-load` 线程中完成解码与重采样，通过 mpsc 把结果交给控制线程；控制线程在 `poll_asset_load` 时注册资产并返回 `AssetId`。
- 内存预算：`AssetManager` 统计解码 PCM 字节与 Streaming 编码字节；`set_memory_budget` 后新资产超过预算返回 `AssetError::MemoryBudgetExceeded`，`unload` 会扣减占用。
- 每个活跃 Streaming Voice 启动一个后台线程（适合音乐/环境等少量并发流）；暂无 Future/回调风格 API、Streaming 循环区域与 10 分钟 Streaming 长时压测。
- `AssetManager`：
  - `load_file(path)`：按规范化路径缓存，返回 `AssetId`。
  - `load_bytes(key, bytes, extension)`：按 `key` 缓存（Godot 适配层用 `res://` 路径作 key）。
  - `insert_buffer(name, buffer, original_sample_rate)`：注册已解码/生成的内存音频。
  - `get` / `get_by_name` / `unload` / `clear`。
- `load_asset_bytes` 通过 `Cursor<Vec<u8>>` 支持 Godot `FileAccess` 读到的打包资源，导出后仍可用。
- `unload_asset` 只移除 AssetManager 中的映射；已经注册的 Event 仍持有 `Arc<AudioAsset>`，已播放的 Voice 仍持有 `Arc<EventDefinition>`，因此不会出现悬垂指针。要真正释放内存需同时注销相关 Event 并等待 Voice 结束。
- 重采样使用线性插值，低通滤波非带限；后续可替换为高阶重采样器而不影响上层 API。

### 8.1 Event 选择、调度与 Voice 效果

- **Event 运行时状态**：Renderer 预分配 `max_event_states` 个 `EventStateSlot { event_id, sequence, shuffle_offset, last_trigger_sample, has_triggered }`，供 `Sequential` / `Shuffle`、Event Cooldown 使用；控制侧对含 Streaming Clip 的 Event 保留对应镜像状态并负责预选 Clip。
- **Loop Region**：`ClipDefinition.loop_start_frames` / `loop_end_frames` 在 Voice 渲染解码资产时于 `loop_end_frames` 回绕到 `loop_start_frames`；Streaming 资产暂不支持循环区域，循环为整段素材循环。
- **Sample-Accurate Scheduler**：`AudioCommand::Play` 可携带 `scheduled_at` 绝对采样位置；Voice 在 Block 开始前计算 `start_frame = scheduled_at - block_start`，在 Block 内前段输出静音并从精确帧开始渲染。`schedule_event_after` / `schedule_event_quantized` 提供相对时间与 Grid/Beat 边界辅助。
- **每 Voice 效果**：每个 Voice 预分配 `EffectChain::new(max_effects_per_voice)`；`add_voice_effect` 在控制线程 `prepare` 后通过命令插入；渲染来源后对 Voice scratch 运行效果链。有尾音的效果会延长 Voice 生命周期（`tail_remaining` 按 `EffectChain::tail_frames()` 消耗静音尾音），Voice 结束/抢占/被拒绝时效果通过 `EffectChain::pop` 逐个归还 garbage，避免音频线程 drop。Voice 重用前会清空/重置状态，防止效果泄漏。

---

## 9. Spatial Audio

### 9.1 数据

- Listener：`position`、`forward`（默认 `-Z`）、`up`（默认 `+Y`）。
- `Listener::right()` = `normalize(forward × up)`（默认 `+X`）。
- 每个 `EmitterSlot`：`active`、`id`、`position`；预分配 `max_emitters.max(1)` 个。

### 9.2 衰减模型

```rust
pub enum AttenuationModel {
    None,
    Linear,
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

- `KokoroAudioEmitter3D` 每帧调用 `set_emitter_position`；Renderer 更新 `EmitterSlot`。
- Voice 渲染时每个 Block 计算目标左右增益，通过 `SmoothedValue` 逐帧过渡，避免更新步进造成 click。
- `doppler_pitch()` 数学函数已实现并测试（靠近源音高升高），但 0.1 未接入 Voice（需要速度数据），列入 0.2。

---

## 10. Godot Adapter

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
| `AudioEvent` | `Resource` | 数据驱动事件定义（导出属性，见 docs/GODOT.md） |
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
  - 遍历导出的 `events` 与 `banks`，通过 `FileAccess::file_exists` / `get_file_as_bytes` 读取音频字节，调用 `EngineControl::load_asset_bytes` 解码，创建并注册 Event。
- `KokoroAudioManager::add_event(event)`：GDScript 运行时创建 `AudioEvent` 后立即注册（Demo 使用）。
- `KokoroAudioManager::reload_events()`：重新遍历导出资源。
- `KokoroAudioManager::process()`：每帧调用 `control.maintain()` 回收 garbage。
- Bus 名称在事件/效果器/音量设置时**按需创建**（`ensure_bus`）；空名或 `"Master"` 映射到 `BusId::MASTER`。
- Bus 效果器便捷方法：`add_gain_effect` / `add_lowpass_effect` / `add_highpass_effect` / `add_delay_effect` / `add_limiter_effect`。
- AudioEvent 没有单独的 `AudioBank` 编译器；`.tres` 中直接配置事件即可。

### 10.4 版本与构建

- `godot` crate 0.5.6，启用 `api-4-5`；`.gdextension` 的 `compatibility_minimum = 4.5`。
- 输出库类型 `cdylib`，入口符号 `gdext_rust_init`。
- `examples/godot-demo/build.sh` 负责 `cargo build --release -p kokoro-godot` 并复制动态库到 `examples/godot-demo/bin/`。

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
- 错误码为负：`KOKORO_ERR_NULL=-1`、`UTF8=-2`、`ENGINE=-3`、`PANIC=-4`、`INVALID=-5`。
- 结构体均为 `#[repr(C)]`，数组通过指针 + 数量传递；可选 float 数组为 NULL 时使用默认值。
- C 侧负责驱动 `kokoro_engine_render_interleaved`，可以将结果送入任意音频 API。
- ABI 在 0.1 未冻结；接口变更会在 CHANGELOG 标注。

---

## 12. Offline Renderer 与确定性

- `kokoro-backend::render_offline(renderer, frames) -> AudioBuffer`：仅调用 `renderer.render_planar`，不需要 Backend。
- `render_offline_to_wav` / `write_wav_file`：16-bit PCM WAV 写出（`hound`）。
- `EngineRenderer` 的所有状态（RNG 种子、命令顺序、播放顺序）确定：
  - 相同配置、相同命令序列、相同分块调用 → 相同 PCM 输出。
  - 测试 `interleaved_and_planar_render_match`、`renderer_splits_large_callbacks_deterministically` 验证了两种驱动方式与不同 Block 大小下时钟/输出行为一致。
- `render_planar` / `render_interleaved` 支持任意帧数，内部自动按 `max_block_size` 切块，因此宿主回调大于或小于 Engine Block 都不会出错。

---

## 13. 目录结构

```text
kokoro/
├── Cargo.toml                     # workspace、统一依赖与 profile
├── rust-toolchain.toml?           # 未固定，要求 Rust >= 1.94
├── LICENSE / README.md / CHANGELOG.md
├── crates/
│   ├── kokoro-types/src/lib.rs
│   ├── kokoro-dsp/src/{lib,effect,smoothed,gain,pan,biquad,delay,limiter,compressor,reverb,chorus}.rs
│   ├── kokoro-decoder/src/{lib,stream}.rs + tests/testdata.rs
│   ├── kokoro-assets/src/lib.rs
│   ├── kokoro-spatial/src/lib.rs
│   ├── kokoro-mixer/src/lib.rs
│   ├── kokoro-engine/src/{lib,config,error,event,parameters,snapshot,command,rng,shared,stream,voice,control,renderer}.rs
│   ├── kokoro-engine/tests/{engine,pipeline,streaming,async_load}.rs
│   │                              + tests/{engine,pipeline}.rs
│   ├── kokoro-backend/src/{lib,error,offline,cpal_backend}.rs
│   ├── kokoro-ffi/src/lib.rs + include/kokoro.h + tests/ffi.rs
│   ├── kokoro-godot/src/{lib,audio_stream,audio_event,audio_manager,nodes}.rs
│   └── kokoro/src/lib.rs
├── examples/
│   ├── offline-render/src/main.rs
│   ├── standalone-player/src/main.rs
│   ├── stress-test/src/main.rs
│   └── godot-demo/{project.godot,kokoro.gdextension,build.sh,main.gd,main.tscn,addons/,audio/,bin/}
├── testdata/{tone_440_1s.wav,tone_440_1s.ogg,tone_440_1s.flac,stereo_tone.wav}
└── docs/{ARCHITECTURE,ROADMAP,PROGRESS,BENCHMARKS,API,TESTING,GODOT}.md
```

---

## 14. 后续扩展点（已在架构上预留）

1. **Streaming**：在 `AssetSource` 中增加 `Streaming`，由 Background 线程解码到环形缓冲；Voice 读取接口抽象为 `SourceReader`。
2. **RTPC / State / Switch**：独立于 Godot 节点，在 Control 侧维护参数表，通过命令下发；Voice 渲染时读取参数计算增益/滤波/选 Clip。
3. **Send / Return / Snapshot**：Mixer 已把 Bus 处理与 Scratch 累加分开，可在 `add_to_bus` 阶段增加额外 Send 路由；Snapshot 可作为一组命令批处理。
4. **Sample-Accurate Scheduler**：Renderer 已有 `sample_position` 时钟；可扩展 `AudioCommand::Schedule` 与 Pending Voice 槽。
5. **DSP Graph / 每 Voice 效果**：`AudioEffect` trait 与 `EffectChain` 已独立；可在 Voice 上增加预分配效果链。
6. **Bank Compiler**：`EventDefinition` 与 Runtime 数据已经分离，可定义 `CompiledBank` 二进制格式。
7. **Godot Editor 插件**：现有 API 已覆盖 Event/AudioEvent/Bus/Profile 所需操作；编辑器插件只需在 GDScript 侧调用/调用扩展方法。
8. **其他宿主**：核心无引擎依赖；`EngineControl` + `EngineRenderer` 可被 Bevy/Fyrox 或 C ABI 直接驱动。

---

## 15. 决策记录（ADR 摘要）

| 决策 | 选择 | 理由 |
| --- | --- | --- |
| 线程间通信 | 有界无锁 `ArrayQueue` + garbage 队列 | 音频线程零阻塞、零分配；控制侧简单 |
| Voice 引用 | 单调 `u64` Handle | 避免 generation/ABA；无须回传响应 |
| Event 传递 | `Arc<EventDefinition>` 随命令移动 | 避免音频线程查表、加锁；Clip 资源自动保活 |
| 缓冲布局 | Planar f32 | DSP 处理更简单；Backend/Godot 输出时交错化 |
| 重采样 | 加载时重采样到引擎频率 + 播放时线性插值 | 降低音频线程计算量；Asset 采样率统一 |
| Effect 处理 | 固定链、Block + 显式 `frames` | 简单、可预测；避免动态图调度 |
| Godot 接入 | 单个全局 `AudioStreamPlayback` | 避免与 Godot 双份播放实例/Bus 管理重复 |
| 线程安全 | `Arc<ArrayQueue>` + 原子 Stats；控制侧 Mutex | 音频线程完全不触碰锁 |
| 垃圾回收 | 音频线程不 drop 堆对象，回收到 Control | 避免音频线程触发 free/allocator 非确定性 |
| 确定性 | 固定 RNG 种子、无时间/随机系统调用 | 离线测试与回归对比可复现 |
