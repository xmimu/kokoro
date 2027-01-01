# Kokoro API 参考

本文对应 0.7 开发版。与 0.6.1 的接口差异见[命名对照](NAMING_PLAN.md)和[诊断设计](DIAGNOSTICS_PLAN.md)。

本文介绍 Kokoro 的 Rust API 和 C ABI。[动态混音](mixing/MIX_AUTOMATION.md)和[空间音频](SPATIAL_AUDIO.md)分别说明总线自动化、监听者配置与声源路由。声明块为节选，完整签名以 rustdoc 和 [C 头文件](../crates/kokoro-ffi/include/kokoro.h) 为准。Godot GDScript API 由[独立适配器](https://github.com/xmimu/kokoro-godot)维护。生成 rustdoc：

```bash
cargo doc --workspace --no-deps --open
```

---

## 1. Rust：快速入门

```rust
use kokoro::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 1. 创建引擎：Control 在游戏线程，Renderer 交给音频线程或离线驱动
    let config = EngineConfig::new(AudioConfig::stereo_48k());
    let (control, mut renderer) = create_engine(config)?;

    // 2. 注册 Bus（Master 已存在）
    let sfx_bus = control.create_bus("SFX", None)?;
    control.set_bus_volume(sfx_bus, 0.8)?;
    control.add_bus_effect(sfx_bus, Box::new(Biquad::low_pass(6000.0, 0.7)))?;

    // 3. 加载资源并注册 Event
    let asset_id = control.load_asset_file("assets/shoot.ogg")?;
    let asset = control.asset(asset_id).unwrap();
    let event = EventDefinition::new("SFX.Shoot", sfx_bus)
        .with_clip(ClipDefinition::new(asset))
        .with_selection(SelectionMode::Random)
        .with_randomization(0.15, 1.5)
        .with_concurrency(4, ConcurrencyMode::StealOldest);
    control.register_event(event)?;

    // 4. 播放并保存 Handle
    let voice = control.play_event_with("SFX.Shoot", PlayOptions::new().with_volume(0.9))?;
    control.set_voice_pitch(voice, 1.1)?;

    // 5. 驱动渲染（这里演示 interleaved f32）
    let mut pcm = vec![0.0_f32; 512 * 2];
    renderer.render_interleaved(&mut pcm);
    Ok(())
}
```

---

## 2. `kokoro-types`

### ID / Handle

```rust
pub struct AssetId(pub u64);
pub struct EventId(pub u64);
pub struct BusId(pub u32);          // BusId::MASTER == BusId(0)
pub struct EmitterId(pub u32);
pub struct VoiceHandle(pub u64);    // 单调递增，从 1 开始
pub struct EventInstanceId(pub u64); // 0.3 起用于实例票据、状态查询和控制
```

- `BusId::raw(self) -> u32`
- `VoiceHandle::raw(self) -> u64`

### `AudioConfig`

```rust
pub struct AudioConfig {
    pub sample_rate: u32,
    pub channels: u16,        // 1 或 2
    pub max_block_size: usize,
}

impl AudioConfig {
    pub const fn stereo_48k() -> Self; // 48_000 Hz / 2 ch / block 512
    pub const fn stereo_44k() -> Self; // 44_100 Hz / 2 ch / block 512
    pub fn validate(&self) -> Result<(), &'static str>;
    pub fn ms_to_frames(&self, ms: f32) -> usize;
    pub fn frames_to_ms(&self, frames: usize) -> f32;
}
pub fn ms_to_frames(sample_rate: u32, ms: f32) -> usize;
pub fn frames_to_ms(sample_rate: u32, frames: usize) -> f32;
```

### `AudioBuffer`

Planar f32 缓冲，`data.len() == channels * frames`，通道优先存储。

构造：

- `AudioBuffer::new(channels, frames)`：零填充
- `AudioBuffer::from_planar(channels, frames, data)`

访问：

- `channels()`, `frames()`, `len()`, `is_empty()`
- `samples()`, `samples_mut()`
- `channel(i)`, `channel_mut(i)`
- `channel_prefix(i, frames)`, `channel_prefix_mut(i, frames)`
- `sample(channel, frame)`, `sample_mut(channel, frame)`

零分配/块处理：

- `clear()`, `clear_prefix(frames)`
- `copy_from(&src)`, `copy_prefix_from(&src, frames)`
- `copy_prefix_into_at(dst_frame, &src, frames)`
- `add_from_scaled(&src, gain)`, `add_prefix_from_scaled(&src, frames, gain)`
- `write_channel_prefix(channel, dst_frame, &[f32])`
- `interleave_prefix_into(frames, &mut [f32])`
- `peak()`, `peak_prefix(frames)`, `rms()`, `is_silent(epsilon)`, `clamp()`

---

## 3. `kokoro-engine`

### 配置与创建

```rust
pub struct EngineConfig {
    pub audio: AudioConfig,
    pub log_filter: LogFilter,      // 默认 Warn，全部分类
    pub max_voices: usize,          // 默认 128
    pub max_buses: usize,           // 默认 64
    pub max_effects_per_bus: usize,  // 默认 8
    pub max_sends_per_bus: usize,    // 默认 4
    pub max_effects_per_voice: usize,// 默认 4
    pub max_effect_memory_bytes: usize, // per-Voice 效果常驻预算，默认 16 MiB
    pub max_commands: usize,         // 默认 1024
    pub max_emitters: usize,         // 默认 256
    pub max_parameters: usize,            // 默认 64
    pub max_selectors: usize,         // 默认 64
    pub max_event_states: usize,     // 默认 2048（同时注册的 Sequential/Shuffle/Cooldown 事件）
}

impl EngineConfig {
    pub fn new(audio: AudioConfig) -> Self;
    pub fn validate(&self) -> Result<(), EngineError>;
    pub fn with_max_voices(self, n: usize) -> Self;
    pub fn with_max_buses(self, n: usize) -> Self;
    pub fn with_max_commands(self, n: usize) -> Self;
    pub fn with_max_effect_memory_bytes(self, bytes: usize) -> Self;
}

pub fn create_engine(config: EngineConfig) -> Result<(EngineControl, EngineRenderer), EngineError>;
```

### `PlayOptions`

```rust
pub struct PlayOptions {
    pub volume: f32,            // 初始用户音量，默认 1.0
    pub pitch: f32,             // 音高乘数（叠加在 event/clip pitch 上），默认 1.0
    pub emitter: Option<EmitterId>,
    pub position: Option<[f32; 3]>,
    pub bus: Option<BusId>,     // 覆盖事件目标 Bus
    pub priority: Option<u8>,   // 覆盖事件优先级
    pub spatial_profile: Option<SpatialProfile>, // None 继承事件
}
```

Builder：`new()`、`with_volume(v)`、`with_pitch(p)`、`on_emitter(id)`、`at_position([x,y,z])`、`on_bus(bus)`、`with_priority(p)`、`with_spatial_profile(profile)`。

### Event / Clip 定义

```rust
pub struct ClipDefinition {
    pub asset: Arc<AudioAsset>,
    pub weight: f32,
    pub volume: f32,
    pub pitch: f32,
    pub selector_requirements: Vec<SelectorRequirement>,
    pub loop_start_frames: u64,
    pub loop_end_frames: Option<u64>,
}
impl ClipDefinition {
    pub fn new(asset: Arc<AudioAsset>) -> Self;
    pub fn with_weight(self, w: f32) -> Self;
    pub fn with_volume(self, v: f32) -> Self;
    pub fn with_pitch(self, p: f32) -> Self;
    pub fn with_selector(self, name: impl Into<String>, value: impl Into<String>) -> Self;
    pub fn with_global_selector(self, name: impl Into<String>, value: impl Into<String>) -> Self;
    pub fn with_loop_region(self, start_frames: u64, end_frames: Option<u64>) -> Self;
}

pub enum SelectorScope { Inherited, GlobalOnly }
pub struct SelectorRequirement { pub name: String, pub value: String, pub scope: SelectorScope }

pub enum VoiceParameterTarget { Gain, Pitch, Pan }
pub struct ParameterMapping {
    pub parameter: String,
    pub target: VoiceParameterTarget,
    pub input_min: f32,
    pub input_max: f32,
    pub output_min: f32,
    pub output_max: f32,
    pub curve: ParameterCurve,
    pub mode: ParameterOperation,
    pub priority: i16,
    pub smoothing_ms: f32,
}
impl ParameterMapping {
    pub fn new(parameter, target, input_min, input_max, output_min, output_max) -> Self;
}

pub struct EventDefinition {
    pub id: EventId,                 // 注册时由 EngineControl 赋值
    pub name: String,
    pub clips: Vec<ClipDefinition>,
    pub parameter_mappings: Vec<ParameterMapping>,
    pub bus: BusId,
    pub volume: f32,
    pub pitch: f32,
    pub loop_mode: LoopMode,             // Once | Loop
    pub selection: SelectionMode,        // Single | Random | WeightedRandom | Sequential | Shuffle
    pub concurrency: ConcurrencySettings,
    pub priority: u8,
    pub spatial: SpatialSettings,
    pub spatial_profile: SpatialProfile, // Auto | Pan | Parametric | HrtfLow | HrtfMedium | HrtfHigh
    pub fade_in_ms: f32,
    pub fade_out_ms: f32,                // 默认 5.0
    pub volume_randomization: f32,       // [0,1]
    pub pitch_randomization: f32,        // 半音
    pub cooldown_ms: f32,                // 0 = 无冷却
    pub voice_group: Option<u32>,
    pub below_threshold: VoicePolicy,    // 默认 KillIfFiniteElseVirtual
    pub over_limit: VoicePolicy,         // 默认 KillIfFiniteElseVirtual
    pub on_realize: RealizePolicy,       // 循环 Restart/流式 Resume/有限 PlayFromElapsedTime
    pub max_virtual_ms: Option<f32>,     // 有限 Restart/Resume 虚拟化必填正值
}
pub enum VoicePolicy { ContinueToPlay, Kill, Virtualize, KillIfFiniteElseVirtual }
pub enum RealizePolicy { Auto, Restart, Resume, PlayFromElapsedTime }

pub struct ConcurrencySettings {
    pub max_instances: u32,              // 0 = 不限制
    pub mode: ConcurrencyMode,           // Reject | StealOldest
}
pub enum LoopMode { Once, Loop }
pub enum SelectionMode { Single, Random, WeightedRandom, Sequential, Shuffle }
pub enum ConcurrencyMode { Reject, StealOldest }
pub struct SpatialSettings { pub enabled: bool, pub config: SpatialConfig }

impl EventDefinition {
    pub fn new(name: impl Into<String>, bus: BusId) -> Self;
    pub fn with_clip(self, clip: ClipDefinition) -> Self;
    pub fn add_clip(&mut self, clip: ClipDefinition) -> &mut Self;
    pub fn with_parameter_mapping(self, binding: ParameterMapping) -> Self;
    pub fn add_parameter_mapping(&mut self, binding: ParameterMapping) -> &mut Self;
    pub fn with_volume(self, v: f32) -> Self;
    pub fn with_pitch(self, p: f32) -> Self;
    pub fn with_loop_mode(self, mode: LoopMode) -> Self;
    pub fn with_selection(self, mode: SelectionMode) -> Self;
    pub fn with_concurrency(self, max_instances: u32, mode: ConcurrencyMode) -> Self;
    pub fn with_priority(self, priority: u8) -> Self;
    pub fn with_spatial(self, config: SpatialConfig) -> Self;
    pub fn with_spatial_profile(self, profile: SpatialProfile) -> Self;
    pub fn with_fades(self, fade_in_ms: f32, fade_out_ms: f32) -> Self;
    pub fn with_randomization(self, volume_randomization: f32, pitch_randomization_semitones: f32) -> Self;
    pub fn with_cooldown_ms(self, cooldown_ms: f32) -> Self;
    pub fn with_voice_group(self, group: u32) -> Self;
    pub fn with_below_threshold(self, policy: VoicePolicy) -> Self;
    pub fn with_over_limit(self, policy: VoicePolicy) -> Self;
    pub fn with_on_realize(self, policy: RealizePolicy) -> Self;
    pub fn set_on_realize(&mut self, policy: RealizePolicy);
    pub fn with_max_virtual_ms(self, max_virtual_ms: f32) -> Self;
    pub fn with_bus(self, bus: BusId) -> Self;
}
```

默认值：`volume=1.0`、`pitch=1.0`、`LoopMode::Once`、`SelectionMode::Random`、`priority=128`、`max_instances=0` + `Reject`、`fade_in_ms=0`、`fade_out_ms=5`、spatial 关闭、随机化为 0、`cooldown_ms=0`。`Sequential` 按满足 Selector 条件的 Clip 顺序循环；`Shuffle` 使用随机起点 + 与 Clip 数互质的步长做仿射置换，每轮覆盖全部合格 Clip。

### `EngineControl`（Control Thread）

`#[derive(Clone)]`，`Send + Sync`，方法均为 `&self`。

#### 基础与统计

| 方法 | 说明 |
| --- | --- |
| `config(&self) -> &EngineConfig` | 引擎配置 |
| `audio_config(&self) -> AudioConfig` | 音频格式 |
| `maintain(&self)` | 控制线程回收已退休对象、归还流许可并推进托管流预读、重试和交接；每帧调用 |
| `poll_voice_event() -> Option<VoiceEvent>` | 读取播放/效果器执行结果与拒绝原因；源环溢出见 `dropped_notifications`，游戏游标丢失见 `trace_stats(0)` |
| `poll_voice_event_with_instance() -> Option<(VoiceEvent, Option<EventInstanceId>)>` | 从游戏游标取出一条通知，附带已知的实例 ID。旧播放接口无实例 ID |
| `poll_voice_trace() -> Option<VoiceTrace>` | 游戏游标的完整记录，包含 `session_id`、`sequence`、`event`、`instance`、`object`、`event_id`、`bus`、`asset_id`、`asset_revision`、`requested_sample`。原始目标帧与 `event.sample_position` 可以不同，热重载后保留原素材版本 |
| `set_playback_diagnostics(enabled: bool)` | 下个内部块采样开关，默认关闭。开启后，独立的详细追踪环报告流和路由状态变化，见[播放诊断](#播放诊断) |
| `stats(&self) -> EngineStats` | 返回最近完整内部块的统计；主循环仍须单独调用 `maintain()`。`pending_commands` 实时计入生产者已预留、消费者尚未领取的命令，受物理队列容量限制；C `KokoroStats` 布局不变 |
| `sample_position(&self) -> u64` | 音频时钟（帧） |
| `audio_time_seconds(&self) -> f64` | 音频时钟（秒） |
| `instance_state(id) -> Option<InstanceState>` | 查询有界实例注册表中的当前状态；未知或已淘汰返回 `None` |
| `instance_reject_reason(id) -> Option<VoiceRejectReason>` | 查询被拒绝实例的原因；未知、未拒绝或已淘汰返回 `None` |
| `tick_logic() -> u64` | 重建并发布低频策略计划（活跃实例优先级），返回递增计划版本；由宿主或离线渲染同步驱动 |

`EngineStats` 字段：`block_number`、`active_voices`、`scheduled_voices`、`virtual_voices`、`peak_voices`、`total_plays`、`late_plays`、`completed_voices`、`stolen_voices`、`rejected_plays`、`dropped_commands`、`pending_commands`、`dropped_notifications`、`stream_underruns`、`commands_processed`、`sample_position`、`audio_time_seconds`、`master_peak`、`last_block_frames`。真实渲染槽占用数为 `active_voices - scheduled_voices - virtual_voices`，上限为 `max_voices`。`peak_voices` 统计逻辑实例峰值，包括块内已结束的虚拟声。

#### 对象和事件实例

```rust
// 假定 Footstep 已注册，绑定了 Speed 参数。
let actor = control.create_audio_object()?;
control.set_object_selector(actor, "Surface", "Metal")?;
control.set_object_parameter(actor, "Speed", 0.4)?;
let step = control.post_event("Footstep", actor,
    EventParameters::default().with_parameter("Speed", 0.8))?;
control.clear_instance_parameter(step.id, "Speed")?; // 回落到角色当前值
control.stop_instance(step.id)?;
control.destroy_audio_object(actor)?;
```

- `post_event(name, object, parameters)` 与 `schedule_instance(name, object, parameters, at_sample, policy)` 返回 `Result<EventInstance, EngineError>`。`EventParameters` 支持 `with_selector`、`with_parameter`、`with_options(PlayOptions)`。流预读异步进行。
- 票据含 `id: EventInstanceId`、`object: AudioObjectId`、`voice: VoiceHandle`。`state()` 返回 `Submitted / Scheduled / Playing / Finished / Stolen / Rejected / Cancelled`；暂停、停止淡出和尾音仍可能显示 `Playing`。票据可克隆，通知队列溢出不影响终态。通过 `voice` 调用已有 Pause/Seek/效果接口。
- 记 `R = max_voices`、`Q = max_commands`。默认模式 `L = R`，管理模式 `L = max_logical_voices`。实例注册表容量为 `2L + Q + min(⌊Q/4⌋, L+1) + 32`，计划最多 `2L` 条；实际命令环容量为 `Q + min(⌊Q/4⌋, R+1)`。`instance_state` / `instance_reject_reason` 可按 ID 查询。非终态记录全部保留；满时按插入顺序淘汰最早终态记录，无终态可淘汰则返回 `CapacityExceeded`。
- `tick_logic()` 由宿主或离线渲染按低频周期调用，发布带版本、对象/路由版本与生效帧的优先级计划。Renderer 每块从预分配三缓冲无锁读取最新完整计划，校验条目预算与版本，复核实例存活与非终态后才更新 Voice 优先级；版本不匹配、不完整或条目尚未到生效帧时下一块重试，过期计划不会复活已停止实例。
- `set_object_importance(object, bias: i16)` 调整存量和未来播放的优先级；`clear_object_selector(object, name)`、`clear_object_parameter(object, name)` 恢复下层值。`set_instance_parameter(id, name, value)` 与 `clear_instance_parameter` 作用于已有绑定。实例参数优先于对象。Selector 仅在提交时参与选片。
- `set_emitter_positions(iter)` 接受 `(EmitterId, [f32; 3])` 批次；同 ID 取最后值。`set_attenuation_position(Some(position))` 单独指定距离参考点，传 `None` 跟随 Listener。

#### 混音与资源发布

| 方法 | 语义 |
| --- | --- |
| `set_user_volume(bus, gain)` / `set_volume_slider(bus, value, range_db)` | 线性用户增益或 dB 滑杆，输入 0..1，零为静音，范围 0..144 dB，快照不覆盖 |
| `push_mix_layer(&[(bus, db)], fade_ms)` | 新增权重 1 的层，返回 `MixLayerId`。每 Bus 一项，偏移 −144..24 dB。每引擎 `kokoro_mixer::MAX_MIX_LAYERS`（64）个在用层，含队列和淡出，满时返回 `CapacityExceeded("mix layers")` |
| `set_mix_layer_weight(id, weight, fade_ms)` / `pop_mix_layer(id, fade_ms)` | 权重 0..1。每层独立做线性增益过渡，0ms 立即生效；同层更新可改时长。层增益相乘后限至 −144..24 dB。Pop 后 ID 立即失效，相关 Bus 全部淡出完成才归还容量 |
| `bus_meter(bus) -> Option<BusMeter>` | 最近内部块的门控后 `peak` / `rms`，含全部起播子段 |
| `configure_streams(limit)` / `configure_streams_with_bandwidth(limit, frames_per_second)` / `stream_usage()` | 首次开流前配置会话上限（`1..=2R+Q`，默认 `R+1`）和正的聚合解码帧率（默认采样率乘会话上限）。查询 `(已占许可数, PCM 环及 256 帧历史缓冲字节数)`。工作线程创建失败可重试配置，直接播放将按默认上限重试。成功初始化后上限固定。仅默认模式 Seek 需要额外许可 |
| `reload_asset_bytes(key, bytes, extension, mode)` | 保持 `AssetId` 更新缓存 `revision`，已注册 Clip 仍引用原版本 |
| `begin_bank_update()` / `commit_bank_update(update)` | `BankUpdate::load_bytes` 返回暂存的 `Arc<AudioAsset>`，用它创建 Clip，再 `add_event`；提交返回按添加顺序排列的 `Vec<EventId>`。失败不替换任何定义或素材 |
| `validate_bank_update(&update) -> Result<(), EngineError>` | 仅预检，复用提交时的引用、版本、定义和预算检查，不修改注册表或选片状态。之后仍须提交，提交时重新检查 |
| `diagnose_bank_update(&update) -> Vec<BankDiagnostic>` | 0.4.x：按定义顺序收集诊断，`warning` 为真表示并发上限收紧，仍允许提交。`event`、`clip`（从 0 开始）、`asset` 按适用范围填写；另有 `field`、`reason`、`suggestion`。整个资产快照失效时先重建批次 |
| `validate_stream_budget(limit, frames_per_second)` | 0.4.x：只检查配置范围，与 `configure_streams_with_bandwidth` 共用规则，不启动 worker、不占许可 |

#### 离线检查示例

```bash
cargo run --locked -p kokoro --no-default-features --example audio_check -- testdata/tone_440_1s.wav --stream --loop 36000 48000 --bandwidth 48000 --trace
```

单文件模式以 48 kHz 引擎帧检查循环和 `--pitch` 下的单流带宽。`--trace` 在第 37 帧预约，离线渲染 1024 帧并打印通知、峰值和流许可。改用 `--trace-jsonl trace.jsonl` 将通知写到新文件，目标已存在时拒绝覆盖。

**批量检查**：以下两条命令分别预期退出 0 和 1。示例和测试使用的 Serde 依赖仅在开发时引入。

```bash
cargo run --locked -p kokoro --no-default-features --example audio_check -- --batch testdata/audio_check.json
cargo run --locked -p kokoro --no-default-features --example audio_check -- --batch testdata/audio_check_invalid.json
```

按[合法清单](../testdata/audio_check.json)填写 JSON；未知字段或类型错误会终止解析。解析通过后，一次运行收集多条诊断，stdout 每行一个 JSON 对象：`source`、`code`（范围和字段）、`severity`、`event`、`clip`、`asset`、`field`、`reason`、`suggestion`。不适用的位置为 `null`；引用失败不会让后续 Clip 的索引前移。仅有警告时退出 0，无问题时 stdout 为空。详见[坏清单](../testdata/audio_check_invalid.json)。

- `assets` 和 `events` 必填。每个素材给出唯一 `key` 和相对清单位置解析的 `path`。`stream` 默认 false。每个 key 暂存一次；流式文件还会分块解码到 EOF，以发现空流、提前结束和无长度元数据时的循环越界。检查依赖当前解码器对坏包的处理，不提供文件完整性校验。`memory_bytes` 可选，统计暂存 PCM 和流式编码字节；检查进程的峰值内存可能更高。
- `buses` 可列出 Master 的子 Bus。事件含 `name`、`clips`、可选 `bus`（默认 Master）、`selection`（`single/random/weighted/sequential/shuffle`，默认 random）、`pitch`、`max_instances`（默认 0，不限）。可给 `previous_max_instances` 对比旧上限；从不限改为有限或下调时给出警告。`BankDiagnostic::concurrency_change` 可在宿主用已知旧上限做同样比较。
- Clip 引用 `asset`，可给 `weight`、`pitch`、`loop_start_frames`、`loop_end_frames`。任一 Clip 指定循环边界时按循环事件检查，范围按 48 kHz 的 `[start,end)` 表示，省略起点为 0，省略终点到 EOF。`ClipDefinition::validate_loop_region(Some(frames))` 可用实测引擎帧数复查；`None` 只检查顺序。
- Clip 的 `selector_requirements` 是条件数组，例如 `[{"name":"floor","value":"stone"},{"name":"weather","value":"rain","scope":"GlobalOnly"}]`。省略作用域时使用 `Inherited`。同名同作用域不能要求不同值。每个 `probes` 样例可给出 `global`、`object` 和 `submission` 三张名称到值的表，使用与运行时相同的查找顺序，至少应命中一个 Clip。见[完整清单](../testdata/audio_check.json)。
- `voices` 表示本次预计同时播放数，默认 1，超过该事件的非零上限视为错误。`stream_sessions` 和 `bandwidth` 可分别指定，省略的维度不比较。按事件取最快的流式候选，每路需求为 `ceil(48000 × clamp(事件 pitch × Clip pitch, 0.01, 16))` 帧/秒，乘 `voices` 后跨事件累加。即使共享文件，每路仍占一个会话；同一事件的多个备选 Clip 只算一次。保守估算包含条件互斥的候选，不预测 Parameter、预读突发、Seek、编解码器耗时或磁盘延迟。

检查使用独立引擎，不提交 Bank。正式源项目和依赖图见 [Authoring 规划](AUTHORING.md)。

#### 结构化日志

在创建引擎前可设置 `EngineConfig.log_filter`。默认接收所有分类的 Error 和 Warn。运行中用 `control.set_log_filter(filter)` 调整未来的记录。日志不改变操作返回值，也不启用流和路由追踪。

```rust
let filter = LogFilter {
    level: LogLevel::Info,
    categories: LogCategory::Engine as u32 | LogCategory::Bank as u32,
};
control.set_log_filter(filter);
for row in control.read_logs(32) {
    eprintln!("{row}");
}
```

级别从 0 到 5 依次为 Off、Error、Warn、Info、Debug、Trace，选定值是允许的最大详细程度。分类是位掩码，全部分类为 `LogFilter::ALL`。应用可在取出记录后转发给自己的日志库。每个引擎有独立的日志队列，多个输出可复用同一批数据。

| 分类 | 位值 | 诊断码 |
| --- | ---: | --- |
| Engine | 1 | 1001 启动、1002 关闭、1003 命令满、1004 追踪导出失败、1005 宿主操作失败、1006 Selector 逐条件匹配、1007 Parameter 来源与变更 |
| Device | 2 | 2001 音频设备失败 |
| Asset | 4 | 3001 素材加载失败、3002 素材就绪 |
| Bank | 8 | 4001 定义或预检失败、4002 提交失败、4003 发布成功、4004 并发上限收紧 |
| Streaming | 16 | 5001 流欠载、5002 播放期间流失败 |
| Mixing | 32 | 6001 混音层推入、改权重或撤销 |
| Spatial | 64 | 7001 宿主观察到自适应双耳声部上限下降 |
| Music | 128 | 8001 音乐描述或提交错误 |

- `LogRecord` 提供 `session_id`、宿主单调时间 `elapsed_ms`、`code`、`resource`、`field`、`clip`、`message`、`count` 和 `summary`。级别和分类由 `code.level()` 与 `code.category()` 取得。三个文本字段分别保留至多 192 字节的完整 UTF-8 字符。以诊断码和字段判断故障，文本供人阅读。
- 错误与警告按码、资源、字段和 Clip 聚合。首次立即入队，一秒内重复的次数在窗口结束后的读取消费时单独报告。`flush_logs()` 提前结束窗口，随后仍需读取。`count` 仅包含本条代表的次数。设备与播放流错误按两次观测之间的计数差报告。CPAL 与自定义后端都可用 `renderer.device_errors()` 取得计数器，设备回调只调用其 `report()` 方法。
- `diagnostic_stats()` 可查 `pending_logs`、`filtered_logs`、`merged_logs`。队列满、聚合键满、控制端写入遇到竞争分别计入 `dropped_logs`、`full_log_keys`、`busy_logs`。上限为 128 条待取日志、64 个聚合键。日志丢失不会再次生成日志。
- `diagnose_bank_update` 直接返回完整问题列表，调用方自行展示。需要补充资源路径或原始索引时，可在暂存前调用 `update.set_staging_logging(false)`，再用 `control.report_diagnostic` 报告暂存错误。调用 `validate_bank_update` 或 `commit_bank_update` 失败时核心会记录一次。批量 `audio_check` 输出 JSONL 的 `diagnostic_code` 字段保留数值码，`code` 仍定位到字段。

#### 播放诊断

```rust
// 播放前分别创建录制和分析器订阅。
let recorder = control.subscribe_trace(1024)?;
let profiler = control.subscribe_trace(256)?;
control.set_playback_diagnostics(true);

// 由宿主按帧调用，维护工作独立执行。
control.maintain();
control.dispatch_traces(256);
while let Some(event) = control.poll_voice_event() {
    handle_game_event(event);
}
let rows = control.read_trace(profiler, 64).unwrap();
control.write_trace_jsonl(recorder, 256, &mut writer)?;

// 录制和分析结束后释放缓冲。
control.unsubscribe_trace(recorder);
control.unsubscribe_trace(profiler);
```

- `poll_voice_event`、`poll_voice_event_with_instance` 和 `poll_voice_trace` 共用游戏游标。游戏游标为空时，一次轮询最多分发 64 条。只使用订阅时需主动 `dispatch_traces(budget)`，返回分发的源记录数。
- 每引擎最多 8 个显式订阅，从创建后产生的通知开始。基础容量 1–65536 条，详细容量为基础容量与 256 的较小值。`read_trace(id, limit)` 取走该订阅的记录，未知 ID 返回 `None`。只给同一 ID 配置一个消费者。
- `write_trace_jsonl(id, limit, writer)` 在锁外写入和刷新。成功后才移除这批记录。失败时换新文件重试，原文件可能留下部分内容。核心不管理文件路径、轮转或网络上传。
- 源环的丢失量见 `diagnostic_stats().dropped_notifications` 和 `dropped_details`。各订阅的待取量和独立丢失量见 `trace_stats(id)` 的 `pending`、`dropped`、`dropped_details`。查询游戏游标传 0。满时丢弃新记录，后续恢复不会回放丢失的内容。

`VoiceTrace::write_json_line` 接受 `std::io::Write`，仅在回调外调用。记录含进程内的引擎会话 `session_id`、渲染器发出顺序 `sequence`、`object_id`、`instance_id`、`handle`、`event_id`、`asset_id`、`asset_revision`、`bus_id`、`parent_id`、`sync_group`、`requested_sample`、`target_sample`、`sample_position`、`kind`、`reason`、`transition`。可选值缺失为 `null`，预约 0 帧会保留数字 0。按实例或 Voice 关联，跨 Voice 不保证按时间排序。`Started` 表示已接纳；同帧仍可能虚拟化、被抢占或没有可听路由。

| 排查方向 | 通知与判断 |
| --- | --- |
| 条件未命中 | `Rejected` + `Conditions`；没有选中素材，可早于预约帧返回 |
| 拒播 | 如 `Rejected` + `Concurrency`、`Cooldown`、`Priority` 或 `MissedStart`；入队前的失败直接检查提交结果 |
| 虚拟化 | `Virtualized` 携带 `transition`，如 `OverLimit`；`Realized` 表示恢复真实槽 |
| 同步组 | `Deferred` 记录新目标和原因，`Rejected` 或 `Cancelled` 表示不会再启动。见[音乐追踪](MUSIC.md#追踪与宿主) |
| 流等待 | `StreamWaiting` 表示已到期仍未就绪或正在恢复流；`StreamStarved` 表示渲染时遇到欠载。`StreamReady` 表示等到数据，`StreamWaitCancelled` 表示撤回等待。终态也会结束等待。未来预约仅有 `Scheduled` 时不能推断流未就绪 |
| 路由静音 | `RouteMuted` 表示父级和 Send 等全部输出路径估算增益为零，`RouteRestored` 表示重新有正增益。按渲染分段或接纳时的估算判断，考虑 Mute、Solo 和平滑增益，不检测素材静音、效果器输出或设备音量。可能同时触发阈值策略 |

后两类为可选通知。Rust 对 `VoiceEventKind` 的穷举匹配须覆盖可选通知及 `Deferred`。通知满时检查 `stats().dropped_notifications`，用实例票据或 `instance_state` / `instance_reject_reason` 核对终态；丢失的过程记录无法重放。[脚步示例](../crates/kokoro/examples/footstep_trace.rs) 可直接运行五种情形。

#### 音乐与容器

[时钟、预算与停止契约](MUSIC.md)适用于 Rust、C 和 Godot。用 `post_music(object, map, cue)` 创建父实例，`schedule_music(parent, cue)` 追加同步组。`MusicCue` 描述 Layer、Segment 或 Stinger 和 Beat / Bar 量化。每轨可选 Blend。C 对应 `kokoro_engine_post_music`、`kokoro_engine_schedule_music`，详见[头文件用例](../crates/kokoro-ffi/tests/header.c)。

#### 资源

| 方法 | 说明 |
| --- | --- |
| `load_asset_file(path) -> Result<AssetId, EngineError>` | 解码文件，按路径缓存 |
| `load_asset_bytes(key, bytes, extension) -> Result<AssetId, EngineError>` | 从内存解码，按 key 缓存 |
| `load_asset_file_streaming(path) -> Result<AssetId, EngineError>` | 注册文件 Streaming 资产（仅探测元数据，播放时后台解码） |
| `load_asset_bytes_streaming(key, bytes, extension) -> Result<AssetId, EngineError>` | 从内存注册 Streaming 资产（编码字节保留在 `Arc<[u8]>`） |
| `load_asset_file_with_mode(path, LoadMode) -> Result<AssetId, EngineError>` | 按 `LoadMode::{DecompressOnLoad, Streaming}` 加载文件 |
| `load_asset_bytes_with_mode(key, bytes, extension, LoadMode) -> Result<AssetId, EngineError>` | 按 `LoadMode` 加载内存字节 |
| `load_asset_file_async(path) -> Result<AssetLoadHandle, EngineError>` | 后台解码/重采样文件，返回轮询句柄 |
| `load_asset_bytes_async(key, bytes, extension) -> Result<AssetLoadHandle, EngineError>` | 后台解码/重采样内存字节 |
| `poll_asset_load(handle) -> Option<Result<AssetId, EngineError>>` | 轮询异步加载；`None` 表示仍在运行 |
| `set_memory_budget(Option<usize>)` / `memory_usage_bytes() -> usize` | 设置/查询资产内存预算（解码 PCM + Streaming 编码字节） |
| `register_asset_buffer(name, buffer, original_sample_rate) -> Result<AssetId, EngineError>` | 注册已解码 PCM |
| `asset(id) -> Option<Arc<AudioAsset>>` | 获取资产 |
| `asset_id(name) -> Option<AssetId>` | 优先查内存字节 key，再查文件主名或手动注册的 PCM 名称 |
| `unload_asset(id) -> Option<Arc<AudioAsset>>` | 移除映射；已有 Event/Voice/资产引用保活的 payload 仍计入预算，直到最后一个资产引用释放 |
| `cancel_asset_load(handle) -> bool` | 取消排队/正在解码的异步任务，或丢弃尚未轮询的结果；最多 16 个未完成轮询的加载句柄、2 个工作线程 |

文件按规范路径缓存，编码字节按显式 key 缓存。即使 key 与文件主名或手动注册的 PCM 名称相同，加载和热重载编码字节也只影响对应的字节资源。需要定位某个文件时，请使用加载时返回的 ID 或原路径。

整段解码、流式解码和手动注册 PCM 都会在重采样前将 NaN、正负无穷样本替换为零，保留原帧数和有限样本，包括超过满刻度的峰值。异步加载在工作线程完成样本处理。

异步加载在提交时检查缓存。同模式命中时返回可立即轮询的句柄，仍占一个句柄名额，无需新增解码预算。轮询前若该 ID 已卸载或已改为流式，轮询返回错误。当前仅提供轮询式 `AssetLoadHandle`，Future/回调风格 API 推迟到后续版本。

#### Event

| 方法 | 说明 |
| --- | --- |
| `register_event(EventDefinition) -> Result<EventId, EngineError>` | 注册并分配 ID。检查名称、引用的 Bus、权重、同名同作用域的 Selector 条件冲突及循环边界。PCM 和已知长度的流均按引擎帧验证 `[start,end)` |
| `replace_event(EventDefinition) -> Result<EventId, EngineError>` | 注册或原子替换定义，保留已有事件的 ID，校验失败保留原定义 |
| `unregister_event(name) -> bool` | 注销（已播 Voice 仍安全播完） |
| `event_id(name) -> Option<EventId>` | 名称查 ID |
| `event(id) -> Option<Arc<EventDefinition>>` | ID 查定义 |

注册和替换时，所有 Clip 必须持有本引擎当前版本的 `Arc<AudioAsset>`。批量更新时按该批次暂存的版本校验。外来素材、已卸载素材及被重载替换的旧版本都会返回 `InvalidValue`。此前已注册的事件及已播放的声部仍可使用原版本。

#### Bus

| 方法 | 说明 |
| --- | --- |
| `create_bus(name, parent: Option<BusId>) -> Result<BusId, EngineError>` | 父默认 Master；`parent` 必须已存在 |
| `bus_id(name) -> Option<BusId>` | 名称查 ID（`"Master"` 为 `BusId::MASTER`） |
| `bus_count() -> usize` | 已注册 Bus 数（含 Master） |
| `set_bus_volume(bus, volume) -> Result<(), EngineError>` | 平滑设置目标音量 |
| `set_bus_mute(bus, muted) -> Result<(), EngineError>` | 静音/取消静音 |
| `set_bus_solo(bus, solo) -> Result<(), EngineError>` | Solo/取消 Solo |
| `add_bus_effect(bus, Box<dyn AudioEffect>) -> Result<(), EngineError>` | 自动 `prepare` 后加入效果链 |
| `add_voice_effect(handle, Box<dyn AudioEffect>) -> Result<(), EngineError>` | 为指定 Voice 添加每 Voice 效果（自动 `prepare`；Voice 结束后归还 garbage；最多 `max_effects_per_voice` 个） |
| `set_bus_effect_param(bus, effect_name, param_name, value) -> Result<(), EngineError>` | 修改第一个同名效果器；名称 1..=32 字节，值需有限；未知效果/参数返回 `InvalidValue`；控制侧记录值供 Snapshot 恢复 |
| `add_bus_effect_with_id(bus, effect) -> Result<usize, EngineError>` | 添加效果器并返回稳定的插入索引 |
| `set_bus_effect_param_at(bus, index, param_name, value) -> Result<(), EngineError>` | 按插入索引独立控制同类型效果器实例 |
| `remove_bus_send(source, target) -> Result<(), EngineError>` | 删除 Send 并释放路由槽位 |
| `set_master_effect_param(effect_name, param_name, value) -> Result<(), EngineError>` | 修改 Master Bus 效果器参数 |
| `set_bus_send(source, target, gain) -> Result<(), EngineError>` | 添加/更新 post-fader Send；禁止环路、Master 作为源、自 Send；gain 0..16 |
| `replace_bus_sends(&[BusSendState])` | 控制端检查最终图及容量，块边界整批替换，保留相同边的增益平滑。空切片移除全部普通 Send，保留空间区域发送 |
| `set_bus_effect_bypass(bus, index, bypass, fade_ms)` | 按效果索引过渡，旁路继续处理效果历史和尾音。选定补偿组内的干声延迟与效果声明匹配 |
| `set_bus_latency_compensation(bus, max_frames)` | 默认关闭。1–65536 帧为组内路径处理延迟上限，0 撤销该组请求。对齐直达、子 Bus 和 Send 输入，保留创作回声与耳间时差；超预算保留原图 |
| `set_resampling_quality(ResamplingQuality)` | `Linear` / `Balanced`（默认）/ `High`。下个内部块同时切换 PCM 和流式变速，保留游标。首次 High 在控制端构造约 2.25 MiB [系数表](mixing/RESAMPLING_VALIDATION.md)，每渲染器另预分配 10 KiB 工作区 |
| `set_master_volume(volume) -> Result<(), EngineError>` | 便捷设置 Master 音量 |
| `save_snapshot(name) -> Result<(), EngineError>` | 保存当前 Bus 音量/Mute/Solo、Send 增益与已设置的效果器参数快照（同名覆盖） |
| `apply_snapshot(name) -> Result<(), EngineError>` | 发布单条原子命令，在 Block 边界恢复已记录的参数；已有增益沿用 5 ms 平滑。快照外的 Send 被删除并释放槽位；保存后追加的效果器及其参数保持当前值 |
| `remove_snapshot(name) -> bool` | 删除快照 |
| `snapshot(name) -> Option<Snapshot>` | 查询快照内容 |

#### Parameter / Selector

| 方法 | 说明 |
| --- | --- |
| `set_parameter(name, value) -> Result<(), EngineError>` | 设置全局连续参数（名称 1..=32 字节，值需有限；事件通过 `ParameterMapping` 映射到 Gain/Pitch/Pan） |
| `bind_bus_parameter(BusParameterMapping)` | 映射全局 Parameter 到 `BusParameterTarget::Volume`、`FilterFrequency`、`FilterQ` 或 `SendGain`。对象和实例覆盖只影响 Voice |
| `bind_bus_parameters(&[BusParameterMapping])` | 原子绑定，支持六种[曲线、叠加与平滑](mixing/MIX_AUTOMATION.md)。任一参数非法或命令提交失败时整批不生效 |
| `unbind_bus_parameter(name, target)` | 移除指定绑定，回落到下一个有效绑定或最新基础值。手动设参与快照修改基础值 |
| `clear_parameter(name)` | 释放全局值槽，保留绑定。没有局部覆盖的 Voice 退出该绑定，Bus 按优先级回落。显式写入 0 仍参与优先级比较 |
| `set_selector(name, value)` / `clear_selector(name)` | 写入或清除全局离散值。名称和值均为 1–32 字节 UTF-8 |
| `set_object_selector(id, name, value)` / `clear_object_selector(id, name)` | 为一个对象覆盖或恢复继承值。每个对象、全局表、单次提交分别受 `max_selectors` 限制 |

`clip.with_selector("Surface", "Wood").with_global_selector("Gameplay", "Combat")` 要求两个条件同时成立。前者按单次触发、对象、全局依次取首个已设置的值，后者只读全局。缺少值或值不符时跳过该 Clip。预约时已经选片，之后改值不会改变预约结果。写入 Selector 不触发快照或混音层。

同一次 `set_parameter` 的 Voice 和 Bus 更新共用一条命令。快照不保存绑定和旁路。删除普通 Send 后，绑定休眠，重建时使用当前值。范围、示例和队列语义见[动态混音](mixing/MIX_AUTOMATION.md)。

#### 空间

| 方法 | 说明 |
| --- | --- |
| `set_listener(Listener) -> Result<(), EngineError>` | 恢复单视角，速度清零，保留槽 0 距离参考点 |
| `set_listeners(&[SpatialListener])` | 同时设置 1–4 组摄像机、距离参考点、速度和功率权重，合为一份输出 |
| `set_listener_pose(pos, forward, up) -> Result<(), EngineError>` | 便捷设置 |
| `create_emitter() -> Result<EmitterId, EngineError>` | 分配 Emitter ID（受 `max_emitters` 限制） |
| `set_emitter_position(emitter, [x,y,z]) -> Result<(), EngineError>` | 更新位置并清零速度，批量位置更新同理 |
| `set_emitter_motion(emitter, position, velocity)` | 一起提交位置（米）与速度（米/秒）；Doppler 参与真实及虚拟播放速率 |
| `set_emitter_occlusion(emitter, slot, Occlusion { sample_frame, amount })` | 按发声点与视角槽 0..3 记录遮挡。拒绝未来测量帧，忽略旧帧，遮挡量 0..1 |
| `set_emitter_occlusion_filtered(emitter, slot, result, cutoff_hz)` | 同一测量同时提交遮挡量与低通截止频率 `Some(20.0..=采样率/2)`；`None` 或普通遮挡调用清除低通 |
| `set_binaural(mode)` / `set_binaural_with_budget(mode, tap_pairs_per_frame)` | `BinauralMode::Off`（默认）、`Parametric` 或 `Hrir(HrirBank)`；仅立体声空间 Voice。默认预算每帧 32768 对抽头，按真实槽上限核算，驻留字节与 Voice 效果共用预算 |
| `set_voice_spatial_profile(handle, Option<SpatialProfile>)` | 改变[空间档位](SPATIAL_AUDIO.md#事件与声部的空间档位)。`None` 恢复事件默认，`Some(SpatialProfile::Auto)` 显式选择自动档 |
| `set_reverb_zones(return_bus, &[ReverbZone])` | 最多 8 个球形区域，重叠取最大值。逐 Voice 发送到同一非 Master 返回 Bus。空数组淡出 |

区域发送在 Voice 效果链后、干声 Bus 前分出。要统一控制两路音量或静音，应使用共同父 Bus。参见[分屏与区域接入示例](SPATIAL_AUDIO.md)。

`HrirBank::new(sample_rate, &[HrirDirection { direction, left, right }])` 复制已解码、与引擎采样率一致的脉冲。支持 1–2048 个方向，每耳 1–256 个抽头，左右等长。坐标 +X 右、+Y 上、−Z 前。宿主负责数据许可、格式解析和采样率转换。

#### 播放

| 方法 | 说明 |
| --- | --- |
| `play_event(name) -> Result<VoiceHandle, EngineError>` | 默认选项播放 |
| `play_event_with(name, PlayOptions) -> Result<VoiceHandle, EngineError>` | 带选项播放 |
| `play_event_id(EventId, PlayOptions) -> Result<VoiceHandle, EngineError>` | 按 ID 播放 |
| `schedule_event(name, at_sample) -> Result<VoiceHandle, EngineError>` | 预约绝对采样帧，等待时不抢占；迟到默认立即播放 |
| `schedule_event_with_policy(name, at_sample, options, policy)` | `LatePolicy::{PlayImmediately, Skip, CatchUp, NextGrid(q)}`。CatchUp 仅支持内存 PCM，`q` 为正帧数。等待时发 Scheduled，取消发 Cancelled；到点才可能 Started 或 Rejected |
| `schedule_event_with(name, at_sample, PlayOptions)` / `schedule_event_id(id, at_sample, PlayOptions)` | 带选项/按 ID 调度 |
| `schedule_event_after(name, delay_seconds)` / `schedule_event_after_with(...)` | 相对当前音频时钟延迟调度 |
| `schedule_event_quantized(name, quantum_frames) -> Result<VoiceHandle, EngineError>` | 调度到当前时钟之后的下一个 Grid/Beat/Bar 边界 |
| `seek_voice(handle, position_seconds) -> Result<(), EngineError>` | 秒数从源起点计算。越过已知循环终点按循环长度取余，保留前奏。默认引擎同步预填充替换流；管理模式异步先关后开，支持单许可，虚拟期间只更新目标。成功表示已入队；已停止或停止中的声音可忽略命令。`maintain()` 推进交接并移除已退休映射，非流式或未知句柄返回 `InvalidValue`。详见 [流式资源交接](VOICE_MANAGEMENT.md#62-流式资源交接) |
| `stop(handle) -> Result<(), EngineError>` | 使用事件默认淡出 |
| `stop_with_fade(handle, fade_ms) -> Result<(), EngineError>` | 自定义淡出；0 立即 |
| `stop_immediately(handle) -> Result<(), EngineError>` | 立即停止 |
| `stop_all() -> Result<(), EngineError>` | 全部默认淡出 |
| `stop_all_with_fade(fade_ms) -> Result<(), EngineError>` | 全部自定义淡出 |
| `pause(handle)` / `resume(handle) -> Result<(), EngineError>` | 暂停/恢复。流式恢复成功入队后可提前预读，渲染器执行命令时才恢复播放 |
| `set_voice_volume(handle, volume) -> Result<(), EngineError>` | 用户音量（5ms 平滑） |
| `set_voice_pitch(handle, pitch) -> Result<(), EngineError>` | 音高乘数（乘在 event*clip pitch 上） |
| `set_voice_position(handle, pos) -> Result<(), EngineError>` | 固定位置并启用空间化 |

错误类型 `EngineError`：`InvalidConfig`、`CommandQueueFull`、`Closed`、`CapacityExceeded`、`Asset(AssetError)`、`EventNotFound`、`DuplicateEvent`、`EmptyEvent`、`BusNotFound`、`SnapshotNotFound`、`DuplicateBus`、`TooManyEmitters`、`InvalidValue`、`Stream(String)`。缓存模式冲突返回 `AssetError::LoadModeMismatch`。

快照类型：`Snapshot { pub name: String, pub buses: Vec<BusState>, pub sends: Vec<BusSendState>, pub effect_params: Vec<EffectParamState> }`，其中 `BusState { bus, volume, muted, solo }`、`BusSendState { source, target, gain }`、`EffectParamState { bus, index, effect, param, value }`（位于 `kokoro_engine` 根导出）。参数按实例索引记录，内置效果器的构造初值也参与捕获。

生命周期接口：`destroy_emitter(id)` 释放 Emitter 槽位，已有 Voice 脱离到最后位置；`replace_event(definition)` 原子替换定义，存量 Voice 保留旧定义。若同 ID 的已接纳数超过新非零上限，暂拒新触发并报告 `Concurrency`；降至恰好等于上限时可再次 `StealOldest`。持续循环需要显式停止。C/Godot 并发、通知、预算及背压契约详见 [STABILITY.md](STABILITY.md)。

### Voice 管理（Rust）

```rust
let config = EngineConfig::new(audio).with_max_voices(128);
let management = VoiceManagementConfig {
    max_logical_voices: 1024,
    groups: vec![VoiceGroupBudget::new(7, 128).with_max_within_radius(12.0, 2)],
    ..VoiceManagementConfig::new(1024)
};
let (control, renderer) = create_engine_with_voice_management(config, management)?;
```

| 方法 / 字段 | 说明 |
| --- | --- |
| `VoiceManagementConfig { max_logical_voices, virtualize_below_db, realize_above_db, virtualize_fade_ms, realize_fade_ms, evaluation_interval_ms, groups, radius_buckets, radius_bucket_capacity, max_radius_checks }` | 显式启用虚拟化；阈值进入低于恢复，淡化/评估周期非负/正，半径/桶/检查预算为正。默认阈值 -60/-54 dB、virtualize fade 0 ms、realize fade 5 ms、evaluation 20 ms。恢复候选的竞争按该周期评估；明确 Realize 请求会触发立即复核 |
| `VoiceGroupBudget::{new(id, max_real_voices), with_reserved_real_voices(n), with_max_within_radius(radius, max_count)}` | 组真实槽硬上限、保留真实槽（总和不超过 R）和可选同组半径上限（边界计入） |
| `max_radius_checks` | 每组、每内部块的距离检查上限，接纳、移动和恢复共用。无法判定的组保留已有决策，受影响的新触发可报告 `RadiusBudget`（拒播码 12 或虚拟化原因） |
| `EventDefinition::{with_below_threshold, with_over_limit, with_on_realize, with_max_virtual_ms}` | `Auto` 对有限音选 `PlayFromElapsedTime`，循环音按实际选中 Clip 选择 PCM `Restart` 或流式 `Resume`。混合循环事件注册后保留 `Auto`。管理模式下，有限音显式 `Restart/Resume` 必须提供有限正的 `max_virtual_ms`，即使只由宿主强制虚拟化。`over_limit` 禁止 `ContinueToPlay` |
| `EngineConfig::max_effect_memory_bytes / with_max_effect_memory_bytes` | per-Voice 效果器常驻字节预算（默认 16 MiB）；`AudioEffect::resident_bytes` 计费，交接时按 `supports_handoff_reset` 调用 `reset` |
| `control.voice_management_config() -> Option<VoiceManagementConfig>` | 查询创建策略 |
| `control.voice_management_diagnostics() -> VoiceManagementDiagnostics` | `real_voices / virtual_voices / scheduled_voices`、峰值、`virtualizations / realizations`、`radius_checks / radius_deferred / radius_bucket_overflows`、`source_frames_read / rendered_voice_blocks / dsp_calls / resident_effect_bytes / paused_voices / draining_voices / preparing_streams` |
| `control.set_voice_virtual(handle, bool)` / `virtualize_voice(handle)` / `realize_voice(handle)` | `true` 强制虚拟；`false` 或 `realize_voice` 解除强制虚拟并立即复核可听性和预算。符合条件才会恢复，实际恢复以 `Realized` 通知为准 |

C 侧对应版本化接口见 `kokoro.h`：`kokoro_engine_create_with_voice_management`、`kokoro_engine_voice_management_stats`、`kokoro_engine_register_event_with_voice_group`、`kokoro_engine_{register,replace}_event_with_voice_group_and_policy`（`KokoroEventVoicePolicy`）、`kokoro_engine_{set_voice_virtual,virtualize_voice,realize_voice}`。Godot 的 `KokoroAudioManager` 和 `AudioEvent` 接口见独立仓库 [kokoro-godot](https://github.com/xmimu/kokoro-godot) 的 `docs/GODOT.md`。

### `EngineRenderer`（Audio Thread）

```rust
impl EngineRenderer {
    pub fn config(&self) -> &EngineConfig;
    pub fn audio_config(&self) -> AudioConfig;

    /// 渲染任意帧数到 planar 输出；通道数必须匹配 Engine。
    pub fn render_planar(&mut self, out: &mut AudioBuffer);

    /// 仅限离线，流式数据不足时会等待解码，禁止在实时回调中使用。
    pub fn render_planar_offline(&mut self, out: &mut AudioBuffer);

    /// 渲染任意帧数到 interleaved f32；返回写入帧数。
    pub fn render_interleaved(&mut self, interleaved: &mut [f32]) -> usize;

    /// 渲染单个 Block（<= max_block_size），输出写入内部缓冲，
    /// 通常由 Offline/测试或高级集成使用。
    pub fn render_block(&mut self, frames: usize);
}
```

- `render_planar` / `render_interleaved` 自动按 `max_block_size` 切块。
- `render_offline` 与 `render_offline_to_wav` 使用 `render_planar_offline`。导出时请保留 `EngineControl`，以便后台线程持续解码。超时或卡住的文件读取可能延长导出时间。
- `render_offline_with_logic` 在每个内部块前调用 `control.tick_logic()`，渲染后调用 `control.maintain()`，尾部不足一块时也执行一轮。`offline-render` 示例通过此函数导出。托管流重新开流仍由后台异步执行，完成时间取决于预读进度。
- 每次 `render_block` 的顺序：检查余量 → 有界消费命令 → 收集到期项 → 按预约起点分段接纳、渲染和混音 → 发布整块统计。回收使用独立 SPSC 队列。

---

## 4. `kokoro-dsp`

```rust
pub trait AudioEffect: Send {
    fn name(&self) -> &'static str;
    fn prepare(&mut self, config: &AudioConfig);
    fn process(&mut self, buffer: &mut AudioBuffer, frames: usize);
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

内置效果器的 `resident_bytes` 估算装箱对象和自有缓冲容量，排除分配器开销。`source_frames_read` 按成功取得源样本的输出帧计数，排除效果尾音与欠载静音；变速时不等于解码帧数。关闭 Renderer 后效果器驻留计费归零。

运行时改参：Gain 范围 `0..=4`；Reverb 的五项参数、Compressor 的阈值、比率、拐点和补偿增益以 5 ms 平滑。Limiter 降低限幅阈值立即生效，升高用 5 ms 过渡，释放时间限制在 `1..=2000 ms`。动态处理器的时间常数更新保留检测包络。自定义效果的 `ParamKind` 范围用于提示，实际处理由效果器定义。

内置效果器：

| 类型 | 构造 | 参数名（`set_param`） |
| --- | --- | --- |
| `Gain` | `Gain::new(gain)` / `Gain::with_smoothing(gain, ms)` | `"gain"` |
| `Pan` | `Pan::new(pan)` / `Pan::with_smoothing(pan, ms)` | `"pan"`（-1..1） |
| `Biquad` | `Biquad::low_pass(freq, q)` / `Biquad::high_pass(freq, q)` / `Biquad::new(FilterKind, freq, q)` | `"frequency"`, `"q"` |
| `Delay` | `Delay::new(delay_ms, feedback, mix)` / `Delay::with_max_delay(..., max_delay_ms)` | `"delay_ms"`, `"feedback"`, `"mix"` |
| `Limiter` | `Limiter::new(threshold)` / `Limiter::with_release(threshold, release_ms)` / `Limiter::with_lookahead(threshold, frames)` | `"threshold"`, `"release_ms"`，限制采样峰值 |
| [`TruePeakLimiter`](mixing/TRUE_PEAK.md) | `TruePeakLimiter::new(ceiling, frames) -> Option<Self>`，16 倍检测 | 固定线性上限 0.01–1，固定总延迟 70–65535 帧 |
| `Compressor` | `Compressor::new(threshold_db, ratio, attack_ms, release_ms)` / `.with_makeup_db(db)` / `.with_knee_db(db)` | `"threshold_db"`, `"ratio"`, `"attack_ms"`, `"release_ms"`, `"makeup_db"`, `"knee_db"` |
| `Reverb` | `Reverb::new(room_size, damping, wet)` / `.with_dry(dry)` / `.with_width(width)` | `"room_size"`, `"damping"`, `"wet"`, `"dry"`, `"width"` |
| `Chorus` | `Chorus::new(rate_hz, depth_ms, delay_ms, mix)` / `.with_feedback(fb)` | `"rate_hz"`, `"depth_ms"`, `"delay_ms"`, `"mix"`, `"feedback"` |

其它：

- `FilterKind { LowPass, HighPass }`
- `SmoothedValue::new(value, sample_rate, smoothing_ms)`，`set_target` / `set_immediate` / `next` / `current` / `is_smoothing`
- `EffectChain::new(capacity)`，`push -> Result<(), Box<dyn AudioEffect>>`，`pop -> Option<Box<dyn AudioEffect>>`（音频线程归还 garbage 用，不 drop），`prepare` / `reset` / `process(&mut buffer, frames)` / `set_effect_param` / `iter` / `iter_mut` / `tail_frames` / `latency_frames`

---

## 5. `kokoro-decoder` 与 `kokoro-assets`

```rust
// decoder
pub fn decode_file(path: impl AsRef<Path>) -> Result<DecodedAudio, DecodeError>;
pub fn decode_bytes(bytes: &[u8], extension: Option<&str>) -> Result<DecodedAudio, DecodeError>;
pub fn sanitize_pcm(samples: &mut [f32]); // 将非有限样本原地清零
pub fn resample(buffer: &AudioBuffer, from_rate: u32, to_rate: u32) -> AudioBuffer; // 默认，降采样时低通
pub fn resample_linear(buffer: &AudioBuffer, from_rate: u32, to_rate: u32) -> AudioBuffer;

pub enum StreamSource {
    File(PathBuf),
    Bytes { data: Arc<[u8]>, extension: Option<String> },
}
pub struct StreamChunk { pub channels: u16, pub frames: usize, pub data: Vec<f32> }
impl StreamChunk { pub fn channel(&self, channel: usize) -> &[f32]; }
pub struct StreamDecoder { /* ... */ }
impl StreamDecoder {
    pub fn open(source: &StreamSource, target_sample_rate: u32) -> Result<Self, DecodeError>;
    pub fn channels(&self) -> u16;
    pub fn source_sample_rate(&self) -> u32;
    pub fn target_sample_rate(&self) -> u32;
    pub fn total_source_frames(&self) -> Option<u64>;
    pub fn estimated_target_frames(&self) -> Option<u64>;
    pub fn seek_to_frame(&mut self, frame: u64) -> Result<(), DecodeError>; // 输出帧，失败后重开以顺序解码
    pub fn read_chunk(&mut self, max_frames: usize) -> Result<Option<StreamChunk>, DecodeError>;
}

pub struct DecodedAudio { pub buffer: AudioBuffer, pub sample_rate: u32 }
impl DecodedAudio {
    pub fn frames(&self) -> usize;
    pub fn duration_seconds(&self) -> f32;
    pub fn resampled(&self, target_rate: u32) -> Result<DecodedAudio, DecodeError>;
}
```

`DecodeError`：`Io`、`UnsupportedFormat`、`NoAudioTrack`、`UnsupportedChannels(>2)`、`Decode`、`InvalidSampleRate`。

```rust
// assets
pub struct AudioMetadata {
    pub original_sample_rate: u32,
    pub sample_rate: u32,      // 等于引擎采样率
    pub channels: u16,
    pub frames: usize,
    pub duration_seconds: f32,
}
pub enum LoadMode { DecompressOnLoad, Streaming }
pub enum AssetSource {
    Decoded(Arc<AudioBuffer>),
    Streaming(Arc<StreamingSource>),
}
pub struct StreamingSource { pub source: StreamSource, pub target_sample_rate: u32 }
pub struct AudioAsset {
    pub revision: u64,         // 显式热重载保留 id 并递增 revision
    pub id: AssetId,
    pub name: Option<Arc<str>>,
    pub metadata: AudioMetadata,
    pub source: AssetSource,
}
impl AudioAsset {
    pub fn frames(&self) -> usize;
    pub fn duration_seconds(&self) -> f32;
    pub fn decoded_buffer(&self) -> Option<Arc<AudioBuffer>>;
    pub fn streaming_source(&self) -> Option<Arc<StreamingSource>>;
    pub fn is_streaming(&self) -> bool;
}

pub struct PreparedPcm(/* ... */); // 通过 PreparedPcm::from(buffer) 在后台完成样本清理
pub struct AssetManager { /* ... */ }
impl AssetManager {
    pub fn new(target_sample_rate: u32) -> Self;
    pub fn target_sample_rate(&self) -> u32;
    pub fn set_target_sample_rate(&mut self, sr: u32);
    pub fn len(&self) -> usize;
    pub fn is_empty(&self) -> bool;
    pub fn load_file(&mut self, path) -> Result<AssetId, AssetError>;
    pub fn load_bytes(&mut self, key: &str, bytes: &[u8], extension: Option<&str>) -> Result<AssetId, AssetError>;
    pub fn load_file_streaming(&mut self, path) -> Result<AssetId, AssetError>;
    pub fn load_bytes_streaming(&mut self, key: &str, bytes: &[u8], extension: Option<&str>) -> Result<AssetId, AssetError>;
    pub fn load_file_with_mode(&mut self, path, mode: LoadMode) -> Result<AssetId, AssetError>;
    pub fn load_bytes_with_mode(&mut self, key: &str, bytes: &[u8], extension: Option<&str>, mode: LoadMode) -> Result<AssetId, AssetError>;
    pub fn insert_buffer(&mut self, name: Option<String>, buffer: impl Into<PreparedPcm>, original_sample_rate: u32) -> Result<AssetId, AssetError>;
    pub fn insert_decoded_file(&mut self, path, buffer: impl Into<PreparedPcm>, original_sample_rate: u32) -> Result<AssetId, AssetError>;
    pub fn insert_resampled(&mut self, name: String, path: Option<PathBuf>, buffer: impl Into<PreparedPcm>, original_rate: u32) -> Result<AssetId, AssetError>;
    pub fn set_memory_budget(&mut self, budget_bytes: Option<usize>);
    pub fn memory_budget(&self) -> Option<usize>;
    pub fn memory_usage_bytes(&self) -> usize;
    pub fn get(&self, id: AssetId) -> Option<Arc<AudioAsset>>;
    pub fn is_current(&self, asset: &Arc<AudioAsset>) -> bool;
    pub fn get_by_name(&self, name: &str) -> Option<AssetId>;
    pub fn unload(&mut self, id: AssetId) -> Option<Arc<AudioAsset>>;
    pub fn clear(&mut self);
}
```

`AssetError` 可返回 `Decode(DecodeError)`、`NotFound`、`InvalidSampleRate`、`LoadModeMismatch` 或 `MemoryBudgetExceeded { used_bytes, requested_bytes, budget_bytes }`。同一路径或同一字节 key 已缓存为另一种加载模式时，普通加载返回 `LoadModeMismatch`。显式调用 `reload_bytes` 可以替换字节资源的模式。

---

## 6. `kokoro-spatial`

```rust
pub type Vec3 = [f32; 3];

pub struct Listener { pub position: Vec3, pub forward: Vec3, pub up: Vec3 }
impl Default for Listener { /* pos [0,0,0], forward [0,0,-1], up [0,1,0] */ }
impl Listener {
    pub fn at(position: Vec3) -> Self;
    pub fn forward_normalized(&self) -> Vec3;
    pub fn right(&self) -> Vec3;  // forward × up
}

pub enum AttenuationModel {
    None,
    Linear,
    Curve(AttenuationCurve), // 最多 6 个内部节点，归一化距离与增益
    InverseDistance { rolloff: f32 },
    Exponential { rolloff: f32 },
}

pub struct SpatialConfig {
    pub min_distance: f32,     // 默认 1.0
    pub max_distance: f32,     // 默认 100.0
    pub attenuation: AttenuationModel, // 默认 InverseDistance { rolloff: 1.0 }
    pub gain: f32,             // 默认 1.0
}

pub struct SpatialOutput {
    pub distance: f32,
    pub pan: f32,
    pub gain: f32,
    pub left_gain: f32,
    pub right_gain: f32,
    pub behind: bool,
}

pub fn spatialize(listener: &Listener, emitter_position: Vec3, config: &SpatialConfig) -> SpatialOutput;
pub fn spatialize_listeners(listeners: &[SpatialListener], position: Vec3, velocity: Vec3, occlusion: &[f32], config: &SpatialConfig) -> SpatialMix;
pub fn constant_power_pan(pan: f32) -> (f32, f32);
pub fn distance_gain(distance: f32, config: &SpatialConfig) -> f32;
pub fn doppler_pitch(listener_position: Vec3, listener_velocity: Vec3, emitter_position: Vec3, emitter_velocity: Vec3, speed_of_sound: f32) -> f32;
pub fn pan_2d(offset_x: f32, listener_range: f32) -> f32;
```

---

## 7. `kokoro-mixer`

```rust
pub struct MixerConfig {
    pub audio: AudioConfig,
    pub max_buses: usize,        // 默认 64
    pub max_effects_per_bus: usize, // 默认 8
    pub max_sends_per_bus: usize, // 默认 4
}

pub struct Mixer { /* ... */ }
impl Mixer {
    pub fn new(config: MixerConfig) -> Self;
    pub fn config(&self) -> &MixerConfig;
    pub fn contains_bus(&self, bus: BusId) -> bool;
    pub fn active_bus_count(&self) -> usize;
    pub fn capacity(&self) -> usize;
    pub fn add_bus(&mut self, id: BusId, name: Arc<str>, parent: Option<BusId>) -> Result<(), MixerError>;
    pub fn set_bus_volume(&mut self, bus: BusId, volume: f32) -> Result<(), MixerError>;
    pub fn set_bus_send(&mut self, bus: BusId, target: BusId, gain: f32) -> Result<(), MixerError>;
    pub fn send_gain(&self, bus: BusId, target: BusId) -> Option<f32>;
    pub fn set_send_gain(&mut self, bus: BusId, target: BusId, gain: f32) -> bool;
    pub fn set_effect_bypass(&mut self, bus: BusId, index: usize, bypass: bool, fade_ms: f32) -> bool;
    pub fn apply_routing_plan(&mut self, plan: &RoutingPlan) -> bool;
    pub fn apply_prepared_routing(&mut self, plan: &mut PreparedRouting) -> bool;
    pub fn send_count(&self, bus: BusId) -> usize;
    pub fn bus_volume(&self, bus: BusId) -> Option<f32>;
    pub fn set_bus_mute(&mut self, bus: BusId, muted: bool) -> Result<(), MixerError>;
    pub fn is_bus_muted(&self, bus: BusId) -> Option<bool>;
    pub fn set_bus_solo(&mut self, bus: BusId, solo: bool) -> Result<(), MixerError>;
    pub fn is_bus_solo(&self, bus: BusId) -> Option<bool>;
    pub fn push_effect(&mut self, bus: BusId, effect: Box<dyn AudioEffect>) -> Result<(), Box<dyn AudioEffect>>;
    pub fn effect_count(&self, bus: BusId) -> usize;
    pub fn set_effect_param(&mut self, bus: BusId, effect_name: &str, param: &str, value: f32) -> bool;
    pub fn estimated_route_gain(&self, bus: BusId) -> f32;
    pub fn estimated_route_gain_after(&self, bus: BusId, frames: usize) -> f32;
    pub fn begin_block(&mut self, frames: usize);
    pub fn add_to_bus(&mut self, bus: BusId, src: &AudioBuffer, frames: usize) -> bool;
    pub fn process(&mut self, frames: usize, out: &mut AudioBuffer);
}
```

`MixerError`：`TooManyBuses`、`DuplicateBus`、`UnknownParent`、`UnknownBus`、`MasterBusProtected`、`InvalidSend { source, target }`、`TooManySends(BusId)`。

> 一般用户直接使用 `EngineControl` 的 Bus API 即可，无需直接操作 `Mixer`。

---

## 8. `kokoro-backend`

`CpalStream::error_count()` 返回当前输出流累计收到的后端错误数，供宿主线程轮询。设备重开由宿主决定。

```rust
pub fn render_offline(renderer: &mut EngineRenderer, frames: usize) -> AudioBuffer;
pub fn render_offline_with_logic(control: &EngineControl, renderer: &mut EngineRenderer, frames: usize) -> AudioBuffer;
pub fn render_offline_to_wav(renderer: &mut EngineRenderer, frames: usize, path) -> Result<AudioBuffer, BackendError>;
pub fn write_wav_file(path, buffer: &AudioBuffer, sample_rate: u32) -> Result<(), BackendError>;
```

`cpal` feature（默认开启）：

```rust
pub struct CpalBackend;
impl CpalBackend {
    pub fn default_output_audio_config() -> Result<AudioConfig, BackendError>;
    pub fn start(renderer: EngineRenderer) -> Result<CpalStream, BackendError>;
}
pub struct CpalStream { /* ... */ }
impl CpalStream {
    pub fn error_count(&self) -> u64;
    pub fn play(&self) -> Result<(), BackendError>;
    pub fn pause(&self) -> Result<(), BackendError>;
    pub fn audio_config(&self) -> AudioConfig;
}
```

- `start` 会把 `EngineRenderer` 移动进 CPAL 回调；返回的 `CpalStream` 必须保持存活（Drop 即停止）。
- 自动匹配设备配置：优先默认配置，否则在 `supported_output_configs` 中查找匹配声道与采样率的配置（优先 F32）。
- 支持设备采样格式：F32/F64/I8/U8/I16/U16/I32/U32；其它格式返回 `UnsupportedSampleFormat`。
- 回调内先 clamp 到 `[-1, 1]` 再 `FromSample`。
- `BackendError`：`NoOutputDevice`、`UnsupportedChannelCount(u16)`（默认设备非单/双声道）、`ConfigMismatch`、`UnsupportedSampleFormat`、`Wav`、`Io`、`Cpal`。

---

## 9. `kokoro-ffi`（C ABI）

必填字符串为 `NULL` 时返回 `KOKORO_ERR_NULL`，非法 UTF-8 返回 `KOKORO_ERR_UTF8`；可选 `extension` 允许 `NULL`。返回句柄的入口失败时通过 `kokoro_last_handle_error()` 查询。管理模式请从 `kokoro_engine_voice_management_stats` 读取 `real_voices`，旧结构的 `active_voices` 同时包含预约和虚拟声。

`kokoro_engine_block_stats(engine, &block)` 一次读取 `KokoroBlockStats`，包含兼容的 `stats` 及 `block_number`、`scheduled_voices`、`late_plays`。`kokoro_engine_clear_object_selector`、`kokoro_engine_clear_object_parameter`、`kokoro_engine_clear_instance_parameter` 可解除对应的局部覆盖。

**0.7 开发版改变了 C ABI。** `KokoroEngineConfig`、`KokoroEventDesc`、`KokoroVoiceEvent`、`KokoroDiagnostics` 的布局和实例提交签名均已更新。用匹配的 [kokoro.h](../crates/kokoro-ffi/include/kokoro.h) 重编宿主并更新语言绑定。完整调用及错误处理见 [header.c](../crates/kokoro-ffi/tests/header.c)。

`kokoro_engine_post_event(engine, name, object, emitter, inputs, out_voice)` 和预约接口都在 `out_voice` 前接收可空的 `const KokoroEventParameters*`。单次输入的 `selectors` 与 `parameters` 分别是 `KokoroSelectorValue` 和 `KokoroParameterValue` 数组。每组名称唯一，长度分别由 `selector_count` 和 `parameter_count` 指定。所有数组和字符串只需在调用期间有效。非法输入使整个请求失败。

`kokoro_engine_post_event` 和 `kokoro_engine_schedule_instance` 返回实例 ID，可选 `out_voice` 接收 Voice ID。`kokoro_engine_instance_status(engine, instance, &state, &reason)` 查询实例状态与拒绝原因，状态码为 `KOKORO_INSTANCE_SUBMITTED`（0）到 `KOKORO_INSTANCE_CANCELLED`（6），`out_reason` 可为 `NULL`；`out_state` 为空返回 `KOKORO_ERR_NULL`，未知或已淘汰实例返回 `KOKORO_ERR_INVALID`。`kokoro_engine_schedule_event_with_policy` 返回 Voice ID，不能用于 `kokoro_engine_instance_status` 查询；策略 0..3 依次对应立即、跳过、追赶、下一网格。C 的 `push_mix_layer` 每层接受一条 Bus。新句柄接口失败返回 0，可查 `kokoro_last_handle_error()`。控制侧须周期调用 `kokoro_engine_maintain`。

头文件：`crates/kokoro-ffi/include/kokoro.h`。核心结构：

```c
typedef struct KokoroEngineConfig {
    uint32_t sample_rate;     // 48000
    uint16_t channels;        // 1 或 2
    uint32_t max_block_size;  // 512
    uint32_t max_voices;      // 128
    uint32_t max_buses;       // 64
    uint32_t max_emitters;    // 256
    uint32_t max_commands;    // 1024
    uint32_t max_sends_per_bus; // 4
    uint32_t max_parameters;       // 64
    uint32_t max_selectors;    // 64
    uint32_t max_event_states;// 2048
    uint32_t log_level;       // KOKORO_LOG_WARN
    uint32_t log_categories;  // KOKORO_LOG_ALL
} KokoroEngineConfig;

typedef struct KokoroSelectorRequirement {
    uint32_t clip_index;  // 从 0 开始
    uint32_t scope;       // KOKORO_SELECTOR_INHERITED 或 KOKORO_SELECTOR_GLOBAL_ONLY
    const char* name;
    const char* value;
} KokoroSelectorRequirement;
typedef struct KokoroParameterMapping {
    const char* parameter;
    uint32_t target;          // 0 gain / 1 pitch / 2 pan
    float input_min, input_max, output_min, output_max;
    uint32_t curve, steps;
    float exponent, start_slope, end_slope;
    uint32_t mode;
    float smoothing_ms;
    int16_t priority;
} KokoroParameterMapping;
typedef struct KokoroParameterChange { const char* name; float value; bool clear; } KokoroParameterChange;
/* Scope 0 event, 1 object, 2 instance. Curve and mode as for Bus bindings. */
int kokoro_engine_set_parameters(KokoroEngine*, uint32_t scope, uint64_t id, const KokoroParameterChange*, uint32_t count);

typedef struct KokoroEventDesc {
    const char* name;
    uint32_t bus_id;            // 0 = master
    uint32_t clip_count;
    const uint64_t* asset_ids;
    const float* clip_volumes;  // nullable
    const float* clip_pitches;  // nullable
    const float* clip_weights;  // nullable
    float volume;
    float pitch;
    uint32_t selection_mode;    // 0 single / 1 random / 2 weighted / 3 sequential / 4 shuffle
    uint32_t loop_mode;         // 0 once / 1 loop
    uint32_t priority;
    uint32_t max_instances;
    uint32_t concurrency_mode;  // 0 reject / 1 steal oldest
    uint32_t spatial_enabled;
    int32_t spatial_profile;    // 0..5, zero = Auto
    float fade_in_ms;
    float fade_out_ms;
    float volume_randomization;
    float pitch_randomization;
    float cooldown_ms;
    const uint64_t* clip_loop_starts;
    const uint64_t* clip_loop_ends;
    uint32_t parameter_mapping_count;
    const KokoroParameterMapping* parameter_mappings;
    uint32_t selector_requirement_count;
    const KokoroSelectorRequirement* selector_requirements;
} KokoroEventDesc;
```

完整函数列表见头文件或 `crates/kokoro-ffi/src/lib.rs`：

- 引擎：`kokoro_engine_config_default`、`kokoro_engine_create`、`kokoro_engine_create_with_effect_limits(config, per_bus, per_voice)`、`kokoro_engine_destroy`
- 资源：`load_asset_file`、`load_asset_bytes`、`load_asset_file_streaming`、`load_asset_bytes_streaming`、`load_asset_file_async`、`load_asset_bytes_async`、`poll_asset_load`、`cancel_asset_load`、`reload_asset_bytes`、`unload_asset`、`set_memory_budget`、`memory_usage_bytes`
- Bus / 效果：`create_bus`、`set_bus_volume/mute/solo`、`set_bus_send`、`remove_bus_send`、`add_*_effect`、`set_bus_effect_param`、`set_bus_effect_param_at`、`add_voice_*_effect`、`save_snapshot/apply_snapshot/remove_snapshot`
- Event：`register_event`、`replace_event`、`unregister_event`、`set_parameter`、`set_selector`、`clear_selector`
- 对象与实例：`create_audio_object`、`destroy_audio_object`、`set/clear_object_selector`、`set/clear_object_parameter`、`set_object_importance`、`post_event`、`schedule_instance`、`set/clear_instance_parameter`、`stop_instance`、`instance_status`
- 混音与调度：`set_user_volume`、`push_mix_layer`、`set_mix_layer_weight`、`pop_mix_layer`、`bus_meter`、`block_stats`、`schedule_event_with_policy`
- Voice 管理：`voice_management_config_default`、`create_with_voice_management`、`voice_management_stats`、`voice_management_enabled`、`set_voice_virtual`、`register/replace_event_with_voice_group_and_policy`
- 播放：`play_event`、`play_event_at`、`schedule_event`、`seek_voice`、`stop`、`stop_with_fade`、`stop_all`、`pause`、`resume`、`set_voice_volume/pitch/position`
- 空间：`create_emitter`、`destroy_emitter`、`set_emitter_position`、`set_listener`（9 个 float 分量）
- 渲染与统计：`render_interleaved`、`stats`、`diagnostics`、`poll_voice_event`、`maintain`、`audio_time_seconds`

除 `kokoro_voice_management_config_default` 和 `kokoro_event_voice_policy_default` 外，以上简写的函数均以 `kokoro_engine_` 开头。未知事件选择、循环、并发模式或 参数映射目标 会返回 `KOKORO_ERR_INVALID`。错误码：`KOKORO_OK=0`，`KOKORO_ERR_NULL=-1`，`UTF8=-2`，`ENGINE=-3`，`PANIC=-4`，`INVALID=-5`，`BUSY=-6`，`QUEUE_FULL=-7`，`CAPACITY=-8`，`CLOSED=-9`，`BUDGET=-10`；异步加载轮询状态 `KOKORO_LOAD_PENDING=1`。

`play_event`、`play_event_at`、`schedule_event` 和异步加载提交返回 0 时，用 **`kokoro_last_handle_error()`** 读取当前线程最近一次此类提交的状态。提交成功清零。渲染输出应是独占、对齐、容量足够的可写内存，允许尚未初始化。并发渲染返回 `BUSY`，不改写第二个缓冲区。

**预约和追踪**：`kokoro_engine_schedule_instance(engine, name, object, emitter, at, policy, grid, inputs, out_voice)` 沿用迟到策略编号，返回可查询的实例 ID；`emitter=0` 表示无发声点，`out_voice` 可为空。`kokoro_engine_poll_voice_event(engine, &trace)` 成功返回 1 并写入一条 `KokoroVoiceEvent`，空队列返回 0，出错返回负值。直接读取 `trace.handle`、`trace.kind`、`trace.reason`、实例和对象、事件与素材 ID、素材版本、Bus、原始预约帧和实际通知帧。`transition` 使用 `KOKORO_TRANSITION_*` 原因码；`has_requested_sample` 区分第 0 帧预约和即时请求；未知 Bus 为 `UINT32_MAX`。通知仍可能丢失，实例终态查 `kokoro_engine_instance_status`。

`kokoro_engine_set_playback_diagnostics(engine, true)` 成功返回 `KOKORO_OK`。`KokoroVoiceEvent` 新增 `session_id` 和 `sequence`，kind 0–10 不变。详细 kind 11–16 依次为 `KOKORO_VOICE_STREAM_WAITING`、`STREAM_STARVED`、`STREAM_READY`、`STREAM_WAIT_CANCELLED`、`ROUTE_MUTED`、`ROUTE_RESTORED`（均带 `KOKORO_VOICE_` 前缀）。关闭后已入队的记录仍可读。

#### C 日志与追踪订阅

建议用 `kokoro_engine_config_default()` 取得默认配置。以下接口名均带 `kokoro_engine_` 前缀，示例与生命周期检查见 [header.c](../crates/kokoro-ffi/tests/header.c)。

| 接口 | 用法 |
| --- | --- |
| `set_log_filter`、`flush_logs`、`read_logs` | 过滤、结束限频窗口、读取 `KokoroLogRecord` 数组。返回条数或负错误码。行内字符串为 NUL 结尾的 UTF-8，未知 Clip 为 `UINT32_MAX` |
| `set_log_callback`、`process_logs` | 可选回调仅在显式处理时同步接收一批记录和用户上下文。回调返回后借用的数组失效，需要留存请复制。没有回调时返回 0 并保留记录。回调与手动读取共用一个日志队列 |
| `subscribe_trace`、`dispatch_traces`、`read_trace` | 播放前订阅，宿主按预算分发，再读取该 ID 的 `KokoroVoiceEvent` 数组。批量读取成功返回条数，容量为零可传空指针 |
| `trace_stats`、`diagnostics`、`unsubscribe_trace` | 分别查询单个游标、引擎计数和释放订阅。关闭之前可主动取消订阅 |

处理日志期间重入处理、替换或注销回调返回 `KOKORO_ERR_BUSY`。应先停掉所有处理调用，成功注册空回调后再释放上下文。所有渲染和控制调用结束后才可销毁引擎，禁止在回调内销毁引擎或跨 ABI 抛异常。

#### 混音和空间控制接口

以下函数名省略 `kokoro_engine_`，播放入口返回声部句柄，设置入口返回状态码。均由控制线程调用，数组在调用期间须有效；空数组可用 `NULL, 0`，仍须符合各接口的最小数量。`KokoroEventDesc` 新增 `spatial_profile`，需使用当前头文件重编宿主。见 [C 联调用例](../crates/kokoro-ffi/tests/header.c)。

- `bind_bus_parameter` / `unbind_bus_parameter` 使用 `KokoroBusParameterTarget { kind, bus, index_or_target }`。`kind` 0/1 分别设置滤波器频率/Q，最后一个字段为效果索引；2 设置 Send 增益，最后一个字段为目标 Bus。3 设置总线音量，最后一个字段填 0。用 `bind_bus_parameters` 一次提交 `KokoroBusParameterMapping` 数组。`clear_parameter` 清除全局值。`set_bus_effect_bypass`、`replace_bus_sends` 和 `set_bus_latency_compensation` 沿用 Rust 语义。`set_resampling_quality` 接受 0 线性、1 均衡、2 高质量。
- `play_event_at_with_profile` 单次覆盖空间档位，`set_voice_spatial_profile` 运行中修改。两者可传 −1 恢复事件值。
- `register_spatial_event` 同时接收事件描述和 `KokoroSpatialEvent`，可指定曲线、组、可选策略和是否替换。`set_listeners` 提交 1–4 个视角；`set_emitter_motion` 提交位置与速度；`set_emitter_occlusion` 和 `set_emitter_occlusion_filtered` 使用同一组时间戳；`set_reverb_zones` 整组替换区域。
- `set_binaural(engine, true, KOKORO_DEFAULT_BINAURAL_TAP_BUDGET)` 开启内置模型。`set_hrir(engine, sample_rate, points, count, budget)` 切到外部模型，复制各 `KokoroHrirDirection` 的脉冲。传 `set_binaural(engine, false, 0)` 淡出任一模式。预算不足返回 `KOKORO_ERR_CAPACITY`，参数非法返回 `KOKORO_ERR_INVALID`。

C 侧典型流程：

```c
KokoroEngineConfig cfg = kokoro_engine_config_default();
KokoroEngine* engine = kokoro_engine_create(&cfg);

uint64_t asset = 0;
kokoro_engine_load_asset_file(engine, "shoot.ogg", &asset);

KokoroEventDesc desc = {0};
desc.name = "SFX.Shoot";
desc.bus_id = 0;
desc.clip_count = 1;
desc.asset_ids = &asset;
desc.volume = 1.0f; desc.pitch = 1.0f;
desc.selection_mode = 1; desc.priority = 128;
uint64_t event = 0;
kokoro_engine_register_event(engine, &desc, &event);

kokoro_engine_play_event(engine, "SFX.Shoot");

float pcm[512 * 2];
for (;;) {
    kokoro_engine_render_interleaved(engine, pcm, 512);
    // send pcm to your audio API
    kokoro_engine_maintain(engine);
}
```

---

## 10. Rust 门面 crate `kokoro`

```rust
pub use kokoro_assets as assets;
pub use kokoro_backend as backend;
pub use kokoro_decoder as decoder;
pub use kokoro_dsp as dsp;
pub use kokoro_engine as engine;
pub use kokoro_mixer as mixer;
pub use kokoro_spatial as spatial;
pub use kokoro_types as types;
pub const VERSION: &str;

pub mod prelude {
    // 常用类型与函数（见 README 示例）
}
```

Features：

- `default = ["cpal"]`
- `cpal`：启用 `kokoro-backend/cpal`

---

## 11. Godot GDScript API

Godot 4 适配层与 GDScript API 已拆分至独立仓库：[kokoro-godot](https://github.com/xmimu/kokoro-godot)，接口文档见该仓库 `docs/GODOT.md`。
