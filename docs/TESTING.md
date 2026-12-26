# Kokoro 测试与验证

Kokoro 的核心原则：**音频引擎不能只靠“听起来正常”判断质量**。因此从 0.1 起就建立了无设备依赖的离线渲染测试体系，并把实时安全约束当作可验证的不变量。

---

## 1. 运行测试

```bash
# 全量测试（推荐）
cargo test --workspace

# 仅核心运行时
cargo test -p kokoro-engine

# 仅解码（需要仓库内 testdata/）
cargo test -p kokoro-decoder

# FFI 端到端
cargo test -p kokoro-ffi

# 离线示例（不依赖声卡）
cargo run -p offline-render -- /tmp/kokoro_offline.wav

# 编译检查（含 examples / tests）
cargo check --workspace --all-targets

# Lint（-D warnings 视为错误）
cargo clippy --workspace --all-targets -- -D warnings

# 生成 rustdoc
cargo doc --workspace --no-deps --open
```

2026-12-26 macOS arm64 / Apple M5 Pro / Rust 1.98 本地验证：**231 个 Rust 测试通过，0 失败**（含文档测试）。严格 Clippy、rustfmt、rustdoc 和 `kokoro` 无默认特性检查通过。C 头文件程序与独立仓库 Godot 4.7.2 Dummy/CoreAudio 冒烟测试单独运行（本轮均通过），不计入 Rust 测试数。覆盖契约见 [STABILITY.md](STABILITY.md)。

---

## 2. 测试矩阵

| 测试目标 | 位置 | 数量 | 重点验证 |
| --- | --- | ---: | --- |
| 基础类型 | `crates/kokoro-types/src/lib.rs` | 4 | Planar 布局、交错化、缩放混音、时间换算、配置校验 |
| DSP | `crates/kokoro-dsp/src/*.rs` | 18 | 平滑 ramp、内置效果器频响/尾音/reset、非有限参数与数值稳定性 |
| DSP 自动化 | `crates/kokoro-dsp/tests/automation.rs` | 3 | Biquad 连续改参和分块一致性、Delay 平滑与重置历史、准备前设置参数 |
| 解码 | `crates/kokoro-decoder/src/lib.rs` + `tests/testdata.rs` | 10 | 内存/文件 WAV、线性重采样、OGG/FLAC/立体声 fixture、增量 Streaming 分块/重采样一致性 |
| 资源 | `crates/kokoro-assets/src/lib.rs` | 7 | 重采样、同名映射、模式冲突、卸载后保活与预算、缓存命中的元数据一致性 |
| 空间 | `crates/kokoro-spatial/src/lib.rs` | 5 | 右向量、声像、behind 判定、衰减模型、Doppler 数学 |
| Mixer | `crates/kokoro-mixer/src/lib.rs` | 4 | 子 Bus 路由与音量、Mute/Solo、效果链、Send/Return 与 Solo 传播 |
| 引擎 | `crates/kokoro-engine/tests/engine.rs` | 28 | 见下（含运行时效果器参数、RTPC Gain/Pitch/Pan、Switch/State、Sequential/Shuffle、Cooldown、Loop Region、Send/Return、Snapshot 效果参数、Sample-Accurate 调度、每 Voice 效果/尾音） |
| 管线 | `crates/kokoro-engine/tests/pipeline.rs` | 2 | 真实 WAV fixture 加载播放、边播边注销事件 |
| 引擎内部 | `crates/kokoro-engine/src` | 13 | 控制锁隔离、开流期间替换、部分线程启动失败后重试、恢复时提前预读、命令消费上限、欠载与 EOF、Seek 时旧流的失败通知、计划通道三缓冲交接、Renderer 优先级采用与版本重试、未来生效帧 |
| 生命周期与 PCM | `crates/kokoro-engine/tests/regressions.rs` | 23 | 抢占、调度、重载、快照、Biquad 与追加效果尾音、连续复制和逐帧渲染一致性 |
| 中间件 | `crates/kokoro-engine/tests/middleware.rs` | 32 | 对象与实例通知、迟到与取消、同块抢占和冷却、静音、反向建 Bus、整块电平、短音效峰值、混音和效果器快照、批量重载与容量、版本冲突、流上限和并发关停、通知溢出、统计一致性、实例状态与拒绝原因查询、RTPC 分层清除回落、通知溢出下实例状态一致、暂停实例跨 `tick_logic` 恢复、命令积压统计、注册表淘汰、计划版本与过期计划不复活已停止实例 |
| 虚拟化策略 | `crates/kokoro-engine/tests/voice_policy.rs` | 11 | 策略校验、阈值 Continue/Kill/Virtualize、超限 Kill 拒绝与虚拟起播、有限 PlayFromElapsedTime 推进/EOF/超时/暂停冻结、循环 Restart/Resume、路由增益（音量/Mute/Solo/Send 绕过静音父 Bus）、reserved_real 保护/借用/严格限制、效果内存预算与交接重置、虚拟淡化/反转、保留额度校验 |
| 分配检测 | `crates/kokoro-engine/tests/realtime.rs` | 8 | PCM 与流式虚拟化、128 路虚拟恢复排序、半径移动重评与显式虚拟化控制、回收积压、Streaming/Seek/Emitter、拒绝加载前不复制、100 条预约、对象销毁、批量姿态、混音层与 `tick_logic` 计划采用 |
| Streaming | `crates/kokoro-engine/tests/streaming.rs` | 22 | 单许可虚拟化与恢复、Restart/PlayFromElapsedTime 策略、迟到回复、并发配置、循环区域回绕、暂停唤醒、开流失败回滚、并发 Seek、倍速 EOF 与尾音 |
| 异步加载 | `crates/kokoro-engine/tests/async_load.rs` | 8 | 取消、满预算时命中缓存、原始采样率、同步与异步重采样帧数和 PCM 对齐 |
| 后端 | `crates/kokoro-backend/src/lib.rs` | 4 | 离线流式与整段 PCM 对齐、预约与即时起播顺序、暂停和 Seek、16-bit WAV 往返、离线 `tick_logic` 驱动 |
| FFI | `crates/kokoro-ffi/src/lib.rs` + `tests/ffi.rs` | 5 | C ABI 端到端调用、并发渲染 BUSY、输出初始化、错误码与线程隔离、版本化 Voice 管理配置/诊断/显式虚拟化与恢复 |
| 文档示例 | `crates/kokoro/src/lib.rs` | 1 | 门面 crate doctest 编译 |
| 压力测试工具 | `examples/stress-test/src/main.rs` | 7 | TimingStats 分位数/均值、CLI 解析与默认值、logic 模式参数与默认秒数、virtual/managed 模式参数与默认值、RSS 中间采样失败 |

### `kokoro-engine/tests/engine.rs` 28 个集成测试覆盖

1. `types_are_send_and_control_is_sync` — `EngineRenderer: Send`，`EngineControl: Send + Sync`（编译期约束）。
2. `plays_generated_tone_and_finishes` — 440 Hz 正弦播放、峰值、零点数（音高正确性）、左右声道一致、时钟推进、结束后静音、统计计数。
3. `bus_volume_and_event_gain_stack` — Event/Clip/Bus 增益叠加、平滑预热、Bus Mute。
4. `weighted_and_random_clip_selection` — 权重为 0 的 Clip 永不选中；随机选择两种 Clip 均会出现。
5. `concurrency_reject_and_steal_oldest` — Event 并发 `Reject` 与 `StealOldest`。
6. `global_voice_stealing_prefers_lowest_priority` — 全局 Voice 抢占优先级与同优先级最老；低优先级请求被拒绝。
7. `pause_resume_and_fade_out` — 暂停输出静音且 Voice 保活、恢复、10ms 淡出后的幅度与结束统计。
8. `spatial_panning_attenuation_and_moving_emitter` — 右侧声源声像、线性距离衰减（含中心 -3dB 等功率声像期望值）、移动 Emitter 从右到左切换。
9. `bus_effect_chain_processes_audio` — Master 添加 `Gain(0.25)` 后输出正确缩放。
10. `interleaved_and_planar_render_match` — 相同输入下 `render_planar` 与 `render_interleaved` 逐样本一致。
11. `renderer_splits_large_callbacks_deterministically` — 大回调自动切块，时钟与确定性校验（相同随机化配置两次运行结果一致的前提）。
12. 其余测试覆盖：运行时效果器参数、RTPC Gain/Pitch/Pan、Switch/State、Send/Return、Snapshot、Sequential/Shuffle、Event Cooldown、Clip Loop Region、Sample-Accurate 调度、`schedule_event_after`/`schedule_event_quantized`、每 Voice 效果与重用清理、Voice 效果尾音、Snapshot 效果参数恢复。

### 确定性说明

- Renderer 的 RNG 使用固定种子，命令与随机化顺序确定。
- 相同配置、相同命令序列、相同帧数渲染结果确定；`render_planar` / `render_interleaved` 内部切块策略一致。
- 离线渲染适合做回归基准（可保存 WAV 哈希或样本对比）。

---

### 0.4 虚拟通道与流预算验收

首个用例使用内存 PCM、两个逻辑槽、一个真实槽、零流式额度及零过渡时长。先播放低优先级循环 A（恒定 0.25），再播放 64 帧的高优先级短音 B（恒定 0.75）。每次渲染 64 帧，断言三段输出依次全为 0.25、0.75、0.25，原 handle 有效，A 没有收到 `Stolen`。另一轮把 B 延长到 128 帧，在 B 的两个 Block 之间停止 A，B 结束后应静音。随后按 [设计第 8 节](VOICE_MANAGEMENT.md) 补充分块对照、流式乱序回复、分组与宿主回归。

PCM 虚拟化基础与增益/迟滞/组预算由 `crates/kokoro-engine/tests/virtualization.rs` 覆盖。流 worker 的带宽预算、并发 Seek 与取消生命周期由 `streaming.rs`、内部 stream 测试和 `stress-test --mode stream` 覆盖。该模式的实时时长按 wall clock 计算；离线渲染 600 秒 PCM 不能代替 10 分钟实时 Streaming 验收。

2026-12-26 macOS arm64 / Apple M5 Pro：`cargo run --release -p stress-test -- --mode stream --voices 32 --block-size 256 --sample-rate 48000 --seconds 600` 通过。目标音频 600 秒，wall 823.283 秒，32 会话，PCM 环负载峰值 3,072,000 bytes，欠载 0，峰值输出 15.9985；停止后 active voices、stream sessions 和 PCM 环负载均为 0。

`cargo test -p kokoro-engine --locked --test streaming managed::` 覆盖单许可下的会话归还、双流交接、原句柄续播、虚拟与真实 Seek、取消、文件重开失败，以及在 Ready 前后排入控制命令。`tests/realtime.rs` 检查渲染线程在交接、Seek、半径移动重评和显式虚拟化控制期间的分配与释放。上面的十分钟数据来自常规流式压力测试；虚拟化反复往返由如下 `stress-test --mode virtual` 实时长测单独验收。

`crates/kokoro-engine/tests/virtualization.rs` 的 `radius` 模块（8 项）覆盖 A–B–C 链式邻域、重叠簇独立、半径边界包含与刚超出、组隔离与无位置声源、移动重评与恢复、密集桶溢出诊断及硬上限、稀疏布局下与全对参考贪心算法完全一致，以及非法半径配置拒绝。`crates/kokoro-engine/tests/voice_policy.rs`（11 项）覆盖每事件策略、有限音虚拟推进/EOF/超时、循环恢复位置、路由增益、`reserved_real`、效果驻留预算/重置与虚拟化淡化。`crates/kokoro-ffi/tests/ffi.rs::ffi_voice_management_config_diagnostics_and_control` 覆盖 C 版本化配置/策略校验、组/半径事件、统计读取与显式虚拟化/恢复调用。

2026-12-26 macOS arm64 / Apple M5 Pro / Rust 1.98 实时虚拟化长测通过：

```bash
cargo run --release -p stress-test -- --mode virtual --voices 32 --real-voices 8   --block-size 256 --sample-rate 48000 --seconds 600 --cycle-seconds 6
```

结果（补齐 0.4 策略/虚拟时钟/路由/效果预算后的最终复测）：wall 600.002 秒（112,500 块，100 个周期，每周期降级、虚拟中 Stop、替换、批量恢复与 Seek），欠载 0，峰值会话 8，PCM 环负载峰值 768,000 bytes；100 次恢复延迟平均 159.48 ms、p95 197.38 ms、最大 213.96 ms；回调 allocator 操作 0（单回调最大 0），降级遗漏 0，命令错误 0；`peak_real=8`、`peak_virtual=32`、`virtualizations=924`、`realizations=800`；停止后 active/sessions/ring 均为 0，RSS 从 7.8 MB 到 12.4 MB（+4.7 MB）。`Assertions: PASS`。

同一模式扩大规模抽检（`--voices 1024 --real-voices 128 --seconds 12 --cycle-seconds 6`）通过：wall 12.001 秒（2,250 块，2 周期），欠载 0，峰值会话 128，PCM 环负载峰值 12,288,000 bytes，两次恢复延迟平均 113.23 ms、最大 139.77 ms，回调 allocator 操作 0（修复了恢复候选稳定排序的临时缓冲分配，并加入 `tests/realtime.rs::large_restore_sort_does_not_touch_allocator` 回归），`peak_real=128`、`peak_virtual=1024`、`virtualizations=1154`、`realizations=256`，停止后 active/sessions/ring 均为 0，`Assertions: PASS`。

---

## 3. 实时安全验证清单

新增或修改音频线程代码时逐项确认：

- [ ] 新增字段/结构是否在引擎/混音器构造时预分配？
- [ ] 音频线程路径中是否有 `Vec::push`（未预留容量）、`Box::new`、`String`/`format!`、`collect`、`HashMap` 插入？
- [ ] 是否在音频线程中调用 `std::sync::Mutex` / `RwLock` / channel 阻塞操作？
- [ ] 是否在音频线程中 drop `Arc`（可能释放最后引用）或 `Box<dyn AudioEffect>`？——应送入 garbage 队列。
- [ ] 是否读取文件、访问 Godot API、打印日志或做系统调用？
- [ ] `AudioEffect::process` 是否只处理 `frames` 指定的帧数，且不分配？
- [ ] 新命令是否固定大小/移动语义，不携带会在音频线程释放的临时堆对象？
- [ ] 是否有任何计算依赖当前系统时间而非 `sample_position`？

`kokoro-engine/tests/realtime.rs` 使用线程局部标记的 GlobalAllocator 检测实时 render 中的分配、扩容和释放，并覆盖垃圾积压场景。压力工具同时记录 deadline misses；超过 1% 回调预算违约时返回失败。所有模式（包括矩阵的每个配置）均检查 `--max-rss-growth-mb`；起始、中间或结束采样任一次失败都会使内存检查失败。

---

## 4. 手动验收清单

### 4.0 验收状态（2026-12-25）

| 项目 | 状态 | 说明 |
| --- | --- | --- |
| Rust 自动化 | 通过 | 231 项测试、Clippy、fmt、rustdoc、无默认特性、C 头文件程序 |
| Godot 自动冒烟（Windows） | 通过 | Godot 4.8，Dummy 与 WASAPI 驱动，导入退出码 0 |
| CPAL 实时播放（Windows） | 通过 | 默认设备 44.1 kHz / 2ch；10 分钟 Streaming 实时验收 `[SOAK] RESULT: PASS`（`underruns=0`、`dropped=0`、后端错误 0、`audio_time_seconds=600.3`，见 4.2） |
| 人工听感确认 | **待人工执行** | 当前环境仅 Windows 且无法替代人耳确认；按 4.1–4.3 逐项试听并记录 |
| macOS 平台 | 历史已验证 | Godot 4.7.2 导入、Dummy/CoreAudio 冒烟与 macOS 导出包通过（见 4.3/4.5） |
| Linux 平台 | 仅 CI | CI 运行测试/编译/C 头文件；未做真实音频设备播放验证 |
| CPAL 设备切换/错误 | **待实机复测** | 设备热插拔、系统切换默认设备、多采样率回退与错误计数需在真实声卡环境确认；当前 API 无设备选择接口 |

### 4.1 离线渲染

```bash
cargo run -p offline-render -- /tmp/kokoro_offline.wav
```

期望：

- 终端打印加载的 WAV 信息（44,100 Hz → 48,000 Hz，1.00 s）
- 输出文件存在，约 5 秒，48 kHz 立体声 16-bit
- 峰值约为 0.95（Master Limiter 生效）
- 统计中 `sample_position == 240000`、`audio_time_seconds ≈ 5.0`、`dropped_commands == 0`
- 用播放器试听：音乐循环、周期性 SFX、旋转声源可辨方向变化，结尾淡出

### 4.2 独立播放器（CPAL）

```bash
cargo run -p standalone-player

# 10 分钟实时 Streaming 验收（真实设备，循环区域，输出 [SOAK] RESULT）
cargo run --release -p standalone-player -- --soak-seconds 600
```

期望：

- 打印默认设备格式（如 `44100 Hz, 2 ch`）
- 播放约 1.2 秒后打印 `Stats: EngineStats { ... }`
- 无爆音、无断音；停止后程序正常退出
- `--soak-seconds` 模式每 10 秒打印进度，结束时要求 `stream_underruns=0`、`dropped_commands=0`、后端错误为 0，且设备时钟音频时长达到请求时长的 95% 以上；结果为 `[SOAK] RESULT: PASS`

2026-12-25 Windows x86_64 / Rust 1.96 Release 实测（默认设备 44100 Hz / 2ch）：

```text
Soak final: EngineStats { block_number: 60031, dropped_notifications: 0, stream_underruns: 0, active_voices: 0, scheduled_voices: 0, late_plays: 0, peak_voices: 1, total_plays: 1, completed_voices: 1, stolen_voices: 0, rejected_plays: 0, dropped_commands: 0, commands_processed: 3, sample_position: 26473759, audio_time_seconds: 600.3119954648527, master_peak: 0.35642582, last_block_frames: 441 }
[SOAK] RESULT: PASS (600.0s realtime streaming, 600.1s audio, underruns=0, dropped=0)
```

若设备不支持引擎格式：`CpalBackend::start` 会查找匹配配置或返回 `BackendError::ConfigMismatch`；`default_output_audio_config()` 可作为推荐创建配置。设备切换/热插拔与多采样率回退尚未在实机覆盖（见 4.0）。

### 4.3 Godot 适配层

Godot Demo 的首次导入与冒烟测试位于独立仓库 `kokoro-godot/demo`，详见该仓库 `docs/GODOT.md`。

### 4.4 压力测试与性能基准

工具：`examples/stress-test`（离线渲染，无音频设备依赖），完整基线结果见 [docs/BENCHMARKS.md](BENCHMARKS.md)。

```bash
# 36 组 Voice / Block / 采样率矩阵（Markdown 表格）
cargo run --release -p stress-test -- --mode matrix --markdown

# 高频 Play/Stop（60 秒音频）
cargo run --release -p stress-test -- --mode churn --voices 256 --block-size 128 --sample-rate 48000 --seconds 60

# 长时运行（10 分钟音频，每秒替换 1 个 Voice）
cargo run --release -p stress-test -- --mode long --voices 256 --block-size 256 --sample-rate 48000 --minutes 10

# 单配置稳态（可叠加 --spatial / --effects）
cargo run --release -p stress-test -- --mode steady --voices 256 --block-size 128 --sample-rate 48000 --seconds 5

# Audio Logic：密集对象更新 + 集中预约
cargo run --release -p stress-test -- --mode logic --objects 64 --schedule-burst 64

# 实时流式虚拟化往返长测（降级、恢复、Seek、Stop）
cargo run --release -p stress-test -- --mode virtual --voices 32 --real-voices 8 --block-size 256 --sample-rate 48000 --seconds 600 --cycle-seconds 6

# Voice 管理性能：L=1024,R=128 动态移动 + 半径限制 + 批量恢复
cargo run --release -p stress-test -- --mode managed --voices 1024 --real-voices 128 --block-size 256 --sample-rate 48000 --seconds 5
```

已完成的测试维度与结果摘要：

| 项目 | 目标 | 结果 |
| --- | --- | --- |
| Voice 数量 | 100 / 256 / 512 | 36 组矩阵全部 PASS |
| Block Size | 64 / 128 / 256 / 512 | 全部 PASS |
| Sample Rate | 44.1 kHz / 48 kHz / 192 kHz | 全部 PASS |
| 最紧组合 | 512 Voice / 192 kHz / Block 64 | 平均 121.1 µs，p99 143.1 µs，预算 333.3 µs，Load 36.3%，RTF 2.75× |
| 高频 Play/Stop | 60 秒音频，8 plays/Block | 180,000 次播放/停止，`dropped_commands=0`，RSS +0.1 MB |
| 长时运行 | 10 分钟音频，256 Voice，每秒替换 1 个 Voice | 112,500 Block，RSS +0.2 MB，前后半段均值 +0.0 MB |
| 实时 Streaming | `standalone-player --soak-seconds 600`，44.1 kHz / 2ch，循环区域 | 600.1 s 音频，`underruns=0`，`dropped_commands=0`，后端错误 0，PASS |
| 空间化 / 效果器 | 256 Voice 稳态抽检 | 仍远低于实时预算，全部 PASS |
| Audio Logic | 48 kHz / Block 256，256 Voice + 64 对象 + 64 预约/块（5 秒） | 渲染 p99 233.4 µs，`tick_logic` p99 6.9 µs，峰值待处理命令 192，`dropped_commands=0` |
| 实时流式虚拟化 | `virtual`，32 逻辑 / 8 真实流，600 秒实时 | 欠载 0，峰值会话 8，环负载峰值 768,000 B，恢复延迟 avg 159.48 / max 213.96 ms，回调分配 0，PASS |
| Voice 管理性能 | `managed`，L=1024 / R=128，48 kHz / Block 256，5 秒 | 渲染 p99 810.3 µs，超时率 0.533%（5/938，门槛 ≤1%），峰值真实 128 / 虚拟 1024，实际读帧 15,466,496，voice DSP 调用 0，RSS +0.8 MB，PASS |
| 不变量 | `active_voices` 回落、`completed + stolen == total_plays`、时钟一致 | 全部 PASS |

说明：压测工具使用 `--release` 构建；结果依赖机器性能，跨机器对比时请以相同环境复测。未单独计时的场景（单 Block 突发 512+ 命令、真实设备中断抖动、解码/重采样）见 `docs/BENCHMARKS.md` 第 6 节。

### 4.5 Godot 导出验证

Godot 导出验证流程与结果已迁移至 `kokoro-godot` 仓库 `docs/GODOT.md`。

## 5. FFI 边界测试

`crates/kokoro-ffi/tests/ffi.rs` 验证：

- `kokoro_engine_create(&default)` 返回非空
- 生成 WAV 字节 → `kokoro_engine_load_asset_bytes` → `register_event` → `play_event` → `render_interleaved`
- 输出峰值 > 0.4，结束后剩余帧静音
- `stats` 的 `total_plays`、`completed_voices`、`sample_position`
- `create_emitter`、`set_listener`、`create_bus`、`set_bus_volume`、`destroy`

后续可补充：空指针/非法 UTF-8/错误码路径、并发控制线程调用、panic 捕获路径。

---

## 6. CI 建议

仓库现有 `.github/workflows/ci.yml`，在 Windows/Linux/macOS 上运行测试、严格 Clippy、格式检查、FFI/Godot 编译和真实 C 头文件链接测试，另有 Rust 1.94 核心检查。下方保留最小任务示意。

```yaml
# 概念示例
jobs:
  test:
    steps:
      - cargo test --workspace
      - cargo check --workspace --all-targets
      - cargo doc --workspace --no-deps
```

注意：

- 本仓库的 CI 不验证 Godot 适配层。三平台构建和 Linux 无头冒烟测试的配置见独立仓库 [kokoro-godot](https://github.com/xmimu/kokoro-godot) 的 README。
- CPAL 测试在无音频设备的 CI 上只做编译检查；声卡播放放在手动/专用 runner。

---

## 7. 测试数据

`testdata/` 中 fixture：

| 文件 | 格式 | 参数 | 用途 |
| --- | --- | --- | --- |
| `tone_440_1s.wav` | WAV PCM 16-bit | 44.1 kHz mono 1.0 s | 解码/重采样/引擎管线 |
| `stereo_tone.wav` | WAV PCM 16-bit | 48 kHz stereo 0.5 s | 立体声解码、独立声道验证 |
| `tone_440_1s.ogg` | OGG Vorbis | 48 kHz stereo 1.0 s（ffmpeg 内置编码器生成） | OGG 解码 |
| `tone_440_1s.flac` | FLAC | 44.1 kHz mono 1.0 s | FLAC 解码 |

生成方式：WAV 由 Python 标准库合成；FLAC 由 `ffmpeg -c:a flac` 转码；OGG 由 `ffmpeg -ar 48000 -ac 2 -c:a vorbis -strict -2` 转码（当前 ffmpeg 未带 libvorbis）。如需替换为 libvorbis 音质更好的 fixture，只需保持测试断言范围合理。
