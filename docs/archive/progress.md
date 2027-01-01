# 历次开发快照与平台验收

> 历史归档。本页前半按原进度文件保留，后半汇集各轮发布和测试记录。当前命令见[测试入口](../TESTING.md)。当前范围见[项目状态](../STATUS.md)。旧路径、版本号与“本轮”等措辞按记录时理解。

## 2027-01-01 · 0.5 / 0.6 深化

按[深化计划](plan-05-06.md)推进。[SOFA 离线编译、Rust 和 C 加载](../HRTF.md)及独立 Godot 适配器的文件和字节接口已在 macOS arm64 本地验证，尚未发布。Godot 4.7.2 导出包以 Dummy 44.1 kHz、CoreAudio 48 kHz 通过冒烟。当前 256 点上限会丢弃部分尾部，默认拒绝有损裁剪。

双耳启动时关闭，外部 HRIR 默认最近邻。[内置 Viking T](../HRTF.md#测量数据和分发边界) 在 44.1 / 48 kHz 使用时间对齐双线性插值，分别为 166 / 128 抽头。1,513 个方向逐样本复现，两种整圈垂直留出 ITD p95 为 13.3 / 14 µs，ILD p95 均不超过 0.924 dB。分发时保留[署名、许可与变更说明](../../crates/kokoro-hrtf/THIRD_PARTY_NOTICES.txt)。MIT KEMAR 保留为[离线校准](../reports/hrtf/calibration.md)和回归参考。ARI、CIPIC 和 [HUTUBS](hrtf.md#hutubs-独立复测) 测量数据不随内置库交付。

0.5.1 支持全局 RTPC 控制总线音量、滤波和发送，六种曲线、优先级覆盖、加法、乘法、平滑和[整批绑定](../MIXING.md)。0.6.3 支持[事件与声部选档](../HRTF.md#事件与声部的空间档位)。C 的 `KokoroEventDesc` 已加入 `spatial_profile`。新接口见 [API](../ARCHITECTURE.md)。

增加[双耳优先级和自适应降级](../HRTF.md#预算与回收)，覆盖 128 路运动声源、四视角和高采样率参数模型。设备回调测试与离线计时分开记录。快速转头对照样本支持匹配全段 RMS，仍需耳机盲听。

本机工作区 454 项、混音与空间渲染及接口 Release 413 项、离线工具 39 项通过。另有快速转头样本的增益检查。严格 Clippy、rustdoc、格式检查和 C 头文件程序通过。头文件与 macOS 动态库的 129 个函数名一致。远程三平台 CI 未运行。

## 历史快照

> **快照时间**：2026-12-29
>
> **最新发布版本**：[v0.4.0](https://github.com/xmimu/kokoro/releases/tag/v0.4.0)（Voice 管理、虚拟化与流式预算）。10 个核心库版本统一为 `0.4.0`，27 个内部依赖约束均为 `^0.4.0`。C ABI 和 Rust 迁移要点见[变更记录](../../CHANGELOG.md)。
>
> 已处理[五卷复查](middleware-review-04.md)中的并发收紧、循环校验、等待超时、流带宽、集中起播、空间组隔离、增益过渡和混叠。Godot 适配由独立仓库维护。
>
> **工作树**：0.5 / 0.6 Rust、C 和 Godot 本地集成，未发布。核心仓库 86 个 Rust 源文件（含测试与示例）。
>
> **Windows x64 自动化验证**：工作树默认、全特性和 Release 各 `387 passed / 0 failed`。fmt、严格 Clippy、严格 rustdoc、Rust 1.94.1 检查和 C 头文件程序通过。相对 0.4.0，`KokoroVoiceEvent` 布局不变；Rust 穷举匹配需处理六个新增通知和 `AttenuationModel::Curve`。具体范围见[测试记录](../TESTING.md)。

**2026-12-29 · 0.5 / 0.6 Rust 核心集成**：

- [0.5 动态混音](../MIXING.md)：全局 RTPC 控制指定 Bus 滤波器和 Send，绑定按优先级回落。补齐旁路淡化和整批路由图切换。水下、战斗、对白全部 36 种进出顺序通过。
- 补偿默认关闭，按指定 Bus 对齐直达、子 Bus、Send 和旁路。三档变速可运行时切换；优化后 32 路 1.25 倍速 Balanced 块均值中位数降低约 37%。[变速与双耳抽测](benchmarks.md)另列出超时与测试条件。
- [0.6 空间音频](../SPATIAL_AUDIO.md)：最多四个视角合成一份输出，可配置距离曲线、Doppler、宿主遮挡和低通、八个球形区域。双耳模式默认关闭，可选内置参数模型或外部 HRIR。补偿与双耳组合回归确认独立 UI 不延后，耳间时差保持。
- C 头文件与 DLL 120 个导出函数一致。独立 Godot 适配器已通过本地 4.8 Dummy 和 WASAPI 联调。未打包第三方 HRIR，未进行耳机定位听评、新功能跨平台 CI 或设备长测。

**2026-12-29 · 0.4.x 开发里程碑（不单独发布）**：

- A：`diagnose_bank_update` 收集字段错误和并发收紧警告；`audio_check --batch` 读取轻量 JSON，离线解码、检查条件样例和预计并发流负载。坏清单输出 14 条错误、1 条警告，退出 1。失败保留运行注册表、ID、预算与顺序选片进度。
- B：`VoiceTrace::write_json_line` 在宿主导出记录，Rust/C 可开启流和路由通知。`footstep_trace` 同帧脚步通过条件、并发、虚拟化、流等待和路由静音五种验收。停止轮询后，音频持续推进，终态和回收可独立完成。
- [核心 `cefaeec`](https://github.com/xmimu/kokoro/actions/runs/52460990130) 与 [Godot `c1fdd23`](https://github.com/xmimu/kokoro-godot/actions/runs/52461131618) 均通过三平台 CI。Windows Godot 4.8 按构建脚本预写扩展清单，Dummy / WASAPI 通过。以上结果只覆盖 0.4.x。

**0.4.0 发布验收**：核心 `7e55d82` 已通过[三平台 CI 与 MSRV](https://github.com/xmimu/kokoro/actions/runs/52282323391)。[kokoro-godot `13c607f`](https://github.com/xmimu/kokoro-godot/commit/13c607fb9838f8eb58c2c37d7e7d13a8b151d227) 锁定该核心提交，Windows Godot 4.8 的工作区 Demo 和干净工程均通过 Dummy / WASAPI。CPAL 实际声卡运行 600 秒，欠载与后端错误均为 0。三个实时模拟负载各运行 600 秒，合计 337,500 块、零欠载、3 次渲染超时；另完成 60 分钟音频的离线 DSP 测试。[验收范围](../TESTING.md)与[耗时、内存](benchmarks.md)已记录。

**复查后进展**：

- 按组隔离半径计算，`max_radius_checks` 按每组每内部块计费，工作量超限可报告 `RadiusBudget`。对象重要性保持命令优先，已覆盖移动和计划在同块到达的组合。
- 采用按 ID 排序的发声点表、同帧评分复用和计划句柄索引。压测单独统计预热前首块及同帧预约；8 个真实流在 384,000 帧/秒预算下完成 120 秒模拟回调，欠载、超时和回调分配均为 0。详见[基准](benchmarks.md)。
- 提前交付 `validate_bank_update`、单文件 `audio_check` 和 Rust/C 播放追踪。混音层已独立过渡；滤波器 RTPC、Send 自动化、完整工程校验器和编辑器仍按[路线图](../STATUS.md#后续里程碑)分期交付。

**2026-12-25 0.3.0 发布快照**：

- 低频策略：`EngineControl::tick_logic` 在回调外重建并发布带版本计划（实例 ID、代次、VoiceHandle、优先级、生效帧）；Renderer 每块从预分配三缓冲无锁读取最新完整计划，校验对象/路由版本、条目预算和实例存活，过期计划不复活已停止实例，版本不匹配或不完整时下一块重试。
- 实例可观测性：控制侧有界实例注册表保留非终态记录，按 FIFO 淘汰终态；Rust `instance_state` / `instance_reject_reason`、C `kokoro_engine_instance_status` 与状态常量、Godot `instance_status` 均可不依赖通知队列查询，拒绝原因在终态可见前写入。
- 驱动与统计：`EngineStats::pending_commands` 暴露控制侧命令队列深度（不改变 C `KokoroStats` 布局）；`kokoro-backend` 新增 `render_offline_with_logic`，`offline-render` 示例每块显式调用 `tick_logic`；`stress-test --mode logic` 记录密集对象更新与集中预约的分位数和命令积压。
- 测试与验收：新增 RTPC 分层清除回落、通知溢出下实例状态一致、暂停实例跨 `tick_logic` 保持状态并恢复、离线 `tick_logic` 驱动、命令积压统计与 `--mode logic` 参数解析等回归（Rust 测试由 178 增至 191）；Release 基准两组配置（256/64/64 与 512/128/128）超时 0、`dropped_commands=0`、峰值待处理命令分别为 192 与 384，渲染 p99 分别为 233.4 µs 与 588.1 µs（见 [BENCHMARKS.md](benchmarks.md)）。C 头文件程序、Godot 4.8 冒烟、严格 Clippy 与 rustfmt 通过。

**2026-12-25 0.2.0 / 0.2.1 发布快照**：

- 发布 `0.2.0`（Streaming、RTPC/State/Switch、Send/Return、Snapshot、Sample-Accurate 调度、每 Voice 效果、异步加载轮询、C ABI 同步）与 `0.2.1`（对象/实例、共享流线程、生命周期与背压修复、静音与路由修正、原子重载、可观测性）。
- 稳定性修订：命令/垃圾/通知分离 SPSC 环；每引擎最多 2 个共享流线程，流启动失败可重试，恢复时唤醒预读；流式循环区域按 Clip 边界回绕并支持 Seek；C ABI 并发渲染返回 `BUSY`、新增错误码与按线程状态。
- 测试与验收：Rust 178 项全部通过；严格 Clippy、rustfmt、rustdoc、`kokoro` 无默认特性、C 头文件程序通过；Godot 4.8 Windows 首次导入退出码 0，Dummy/WASAPI 冒烟 PASS；CPAL 默认设备（44.1 kHz / 2ch）冒烟与 10 分钟实时 Streaming 验收通过（600.1 s 音频，`underruns=0`、`dropped_commands=0`、后端错误 0，见 [TESTING.md](../TESTING.md) 4.0/4.2）。
- 仍需人工完成：真实设备人工听感确认、macOS/Linux 本轮复测、CPAL 设备热插拔/多采样率实机验证（详见 [TESTING.md](../TESTING.md) 4.0）。异步加载仍为 `AssetLoadHandle` 轮询，不提供 Future/回调风格 API。

**2026-12-24 未发布改动**：已接入对象与实例、局部参数、延迟接纳、流管理器、独立用户音量与混音层、原子批量重载。Windows 测试从 138 增至 158 项；C 头文件程序、Godot 4.8 Dummy/WASAPI、Release 矩阵 36/36、60 秒高频启停与 10 分钟离线音频通过。见 [中间件设计](../ARCHITECTURE.md)、[测试](../TESTING.md) 和 [基准](benchmarks.md)。下文第 1–6 节为 2026-12-23 的历史快照，线程、路由和调度以新设计为准。

---

## 1. 本轮完成摘要

本轮从空目录搭建了完整的 Kokoro 工作区，并完成了 0.1 阶段几乎所有工程内容：

- 11 个 Cargo crate（10 个核心/适配 crate + 1 个门面 crate）
- 3 个 Rust 示例程序（离线渲染、CPAL 独立播放、压力测试）
- Godot 4.5+ Demo 与 GDExtension 适配层（已拆分至独立仓库 `kokoro-godot`，曾在 Godot 4.7.2 实测）
- 4 个测试音频 fixture（WAV / OGG / FLAC / 立体声 WAV）
- 完整的文档体系（README + 7 篇 docs + CHANGELOG）
- 48 个自动化测试（0.1 基线）；0.2 完成后增至 92 个，覆盖 DSP、解码、资源、Mixer、引擎线程模型、空间音频、FFI、Streaming/Async、调度与压力测试工具

### 本轮实测命令与结果

| 命令 | 结果 |
| --- | --- |
| `cargo test --workspace` | 通过：92 passed，0 failed |
| `cargo check --workspace --all-targets` | 通过，无 warning / error |
| `cargo clippy --workspace --all-targets -- -D warnings` | 通过，0 warning |
| `cargo run -p offline-render -- /tmp/kokoro_offline.wav` | 成功：加载 44.1 kHz WAV → 重采样 48 kHz；渲染 240,000 帧（5.0 s）；输出 WAV 峰值 0.950（Limiter 生效）；`peak_voices=5`、`total_plays=15`、`dropped_commands=0` |
| `cargo build -p kokoro-godot` | 成功：生成 `target/debug/libkokoro_godot.dylib`（6.4 MB，dev profile） |
| `kokoro-godot/tools/build.sh`（拆分前为 `./examples/godot-demo/build.sh`） | 成功：release 生成 4.0 MB `libkokoro_godot.dylib`；release 库下 Dummy/CoreAudio 冒烟测试仍 PASS |
| `cargo check -p standalone-player` | 通过 |
| Godot 4.7.2 `--import`（加载 GDExtension） | 成功：`Initialize godot-rust (API v4.5, runtime v4.7.2)`，无类冲突/注册错误 |
| Godot 4.7.2 `--headless -- --smoke-test`（Dummy 音频） | 成功：44100 Hz，`[SMOKE] RESULT: PASS`，音频时钟推进到 32768 帧，3 个事件播放、峰值 0.458 |
| Godot 4.7.2 `--display-driver headless --audio-driver CoreAudio -- --smoke-test` | 成功：自动匹配设备 192000 Hz / 2ch，`[SMOKE] RESULT: PASS`，时钟 147456 帧（0.768s），峰值 0.454，无 ObjectDB 泄漏警告 |
| `cargo run -p standalone-player`（CPAL / CoreAudio） | 成功：设备格式 192000 Hz / 2ch，播放约 1.2s，`sample_position=230912`、`peak_voices=2`、`completed_voices=2`、`master_peak=0.714`、`dropped_commands=0` |
| `cargo run --release -p stress-test -- --mode matrix --markdown` | 通过：Voice × Block × 采样率 36 组全部 PASS；最紧 512 Voice / 192 kHz / Block 64：平均 121.1 µs、p99 143.1 µs、预算 333.3 µs、Load 36.3%、RTF 2.75× |
| `cargo run --release -p stress-test -- --mode churn ... --seconds 60` | 通过：180,000 次播放/停止，RTF 43.07×，`dropped_commands=0`，RSS +0.1 MB，结束后 `active_voices=0` |
| `cargo run --release -p stress-test -- --mode long --minutes 10` | 通过：600 秒音频/112,500 Block，RTF 21.70×，598 次 Voice 替换，RSS 7.0→7.2 MB（+0.2 MB），前后半段均值 +0.0 MB |
| `cargo run --release -p stress-test -- --mode steady ... --features` | 通过：256/512 Voice 抽检，512 Voice 3s Load 11.5%（含 Compressor/Reverb/Chorus + Send + RTPC/Switch/State/Snapshot），RTF 8.68×，RSS +0.0 MB |
| Godot `--export-pack "macOS"` | 成功：PCK 包含原始 `audio/*.wav`（`importer="keep"`），不再只有导入 `.sample` |
| Godot `--export-release "macOS" /tmp/kokoro_export/KokoroDemo.app` | 成功：生成完整 `.app`（约 166 MB），包含 `Kokoro Audio Demo.pck` 与 `Contents/Frameworks/libkokoro_godot.dylib` |
| 导出应用 `--headless -- --smoke-test` | 成功：`[SMOKE] RESULT: PASS`（44100 Hz） |
| 导出应用 `--display-driver headless --audio-driver CoreAudio -- --smoke-test` | 成功：`[SMOKE] RESULT: PASS`（48000 Hz，真实 CoreAudio） |

---

## 2. 0.1 交付矩阵

| 类别 | 目标 | 状态 | 证据 |
| --- | --- | --- | --- |
| 架构 | 独立 Runtime（无 Godot 依赖） | 已完成 | `kokoro-engine` 及其依赖 crate 均不依赖 `godot` / `cpal` |
| 架构 | Control/Audio 线程分离 + 锁自由命令队列 | 已完成 | `crates/kokoro-engine/src/control.rs`, `renderer.rs`；`types_are_send_and_control_is_sync` |
| 架构 | 音频线程零分配、垃圾回收 | 已完成 | 预分配池 + `Garbage` 队列；`unregisters_event_while_playing_safely` |
| 运行时 | 多 Voice + Handle + 暂停/恢复/停止 | 已完成 | 11 个 engine 测试 |
| 运行时 | Event 随机/加权随机、随机音量/音高 | 已完成 | `weighted_and_random_clip_selection` |
| 运行时 | 并发限制与 Voice Stealing | 已完成 | `concurrency_reject_and_steal_oldest`, `global_voice_stealing_prefers_lowest_priority` |
| 混音 | Bus 树、音量/Mute/Solo、Effect Chain | 已完成 | `crates/kokoro-mixer` 3 tests + engine 测试 |
| DSP | Gain / Pan / Biquad(LP/HP) / Delay / Limiter | 已完成 | `crates/kokoro-dsp` 7 tests |
| 解码 | WAV / OGG / FLAC + 线性重采样 | 已完成 | `crates/kokoro-decoder` 7 tests（含 fixture） |
| 资源 | AssetManager 缓存/卸载/内存加载 | 已完成 | `crates/kokoro-assets` 2 tests + pipeline 测试 |
| 空间 | Listener / Emitter / 衰减 / 等功率声像 / 移动 Emitter | 已完成 | `crates/kokoro-spatial` 5 tests + engine 空间测试 |
| 后端 | Offline Render + WAV 导出 | 已完成 | `kokoro-backend` 集成测试 + `offline-render` 示例 |
| 后端 | CPAL 实时输出 | 已完成 | CoreAudio 实机运行成功（192000 Hz / 2ch，1.2s，2 Voice 完成）；`standalone-player` 示例 |
| FFI | C ABI + 头文件 + 测试 | 已完成 | `crates/kokoro-ffi/include/kokoro.h`；`ffi_end_to_end_offline` |
| Godot | 自定义 AudioStream + Manager + Event/Bank + Nodes | 已完成 | 在 Godot 4.7.2 中 `--import` 与 headless/CoreAudio smoke test 均 PASS；已修复类名冲突（`KokoroAudioListener3D` 等） |
| 文档 | README / 架构 / 路线图 / 进度 / API / 测试 / Godot | 已完成 | `README.md`, `docs/*.md`, `CHANGELOG.md` |
| 示例 | 离线示例 + 独立播放示例 + Godot Demo | 已完成 | 三个示例均已运行验证；Godot Demo 支持 `--smoke-test` |

图例：已完成 = 完成并验证；部分完成 = 代码/构建完成，缺少实机验收；待办 = 未执行。

---

## 3. 8 周计划对照（来自最初的方案）

原计划：Week 1 → Week 8 交付 0.1。本轮在实现顺序上按模块推进，对应关系如下：

| 原计划周次 | 原定交付 | 当前状态 | 说明 |
| --- | --- | --- | --- |
| Week 1 | 项目骨架 + GODOT 音频输出 | 已完成 | Workspace、核心 crate、`kokoro-godot` 已完成；Godot 4.7.2 中扩展加载、`_mix` 回调与音频时钟均已验证 |
| Week 2 | Runtime + Voice | 已完成 | `EngineControl` / `EngineRenderer`、命令队列、VoicePool、Play/Stop/Pause、Volume/Pitch、Loop、多 Voice 混音均有测试 |
| Week 3 | Asset + Decoder | 已完成 | Symphonia 解码 WAV/OGG/FLAC、重采样、AssetManager、缓存/卸载已完成；Streaming MVP 已在 0.2 第四阶段补齐 |
| Week 4 | Mixer + Bus | 已完成 | Master/SFX/Music 树、路由、音量/静音/独奏、平滑全部完成 |
| Week 5 | DSP | 已完成（范围收敛） | `AudioEffect`、Gain、Pan、Biquad LP/HP、Delay、Limiter、参数平滑、EffectChain 完成；Reverb/Compressor/Chorus 延后 0.2 |
| Week 6 | Event System | 已完成（核心） | EventDefinition、随机/加权随机、Event 实例（1:1 Voice）、并发、优先级、Voice Stealing 完成；Layered/Container 延后 0.2 |
| Week 7 | Spatial Audio | 已完成（基础） | Emitter/Listener、距离衰减、声像、移动声源完成；Doppler 数学已测试但未接入；HRTF/Occlusion 延后 0.3 |
| Week 8 | 整合、测试、性能分析 | 已完成 | 离线渲染 + 全套自动化测试 + FFI 测试 + Godot Demo 实机冒烟 + CPAL 实机运行 + 36 组矩阵/高频 churn/10 分钟长时压测 + macOS 导出包验证全部完成 |

---

## 4. 测试明细

| Crate / 测试目标 | 测试数 | 覆盖内容 |
| --- | ---: | --- |
| `kokoro-types` | 4 | Planar 布局、交错化、混音、ms↔frames、配置校验 |
| `kokoro-dsp` | 17 | 平滑 ramp、Gain 平滑、Pan 硬左、Biquad 频响、Delay 回声、Limiter 限幅、Compressor 压缩/静音/makeup、Reverb 干声/尾音/reset、Chorus 干声/延迟/无 NaN |
| `kokoro-decoder` | 10 | 内存/文件 WAV、重采样、OGG/FLAC fixture、增量 StreamDecoder 分块/重采样/与离线一致性 |
| `kokoro-assets` | 4 | 加载重采样、名称映射与卸载、Streaming 资产注册、内存预算 |
| `kokoro-spatial` | 5 | 右方向、声像、behind、衰减模型、Doppler |
| `kokoro-mixer` | 4 | 子 Bus 路由、Mute/Solo、效果链、Send/Return 与 Solo 传播 |
| `kokoro-engine` | 40 | 正弦播放/零点、音量叠加、随机/加权/Sequential/Shuffle 选 Clip、并发/抢占、暂停/淡出、空间/移动 Emitter、效果链、Planar/Interleaved 一致、确定性、资产管线、边播边注销、运行时效果器参数、RTPC、Switch/State、Send/Return、Snapshot（含效果参数）、Streaming 播放/循环/停止/条件选择/文件流/Seek、Cooldown、Loop Region、Sample-Accurate 调度、异步加载、内存预算、每 Voice 效果与尾音 |
| `kokoro-backend` | 1 | 离线渲染 + WAV 往返 + `render_offline_to_wav` |
| `kokoro-ffi` | 2 | `KokoroEngine` C ABI 端到端离线播放/统计；0.2 效果器/参数/RTPC/Send/Snapshot/Streaming/Async/调度/Voice Effect |
| `kokoro` doctest | 1 | 门面 crate 文档示例编译 |
| `stress-test` 单元测试 | 4 | TimingStats 分位数/均值/极值、CLI 解析与默认值校验 |
| **合计** | **92** | 全部通过 |

---

## 5. 已完成的实机验收与待办

### 已完成实机验证（2026-12-23，Godot 4.7.2 + CoreAudio）

1. **Godot 4.7.2 扩展加载**
   - `--import` 成功初始化 `godot-rust (API v4.5, runtime v4.7.2)`。
   - 发现并修复 Godot 4.5+ 内置 `AudioListener3D` 类名冲突：Kokoro 节点改名为 `KokoroAudioListener3D` / `KokoroAudioEmitter3D`；管理器改为 `KokoroAudioManager`（Autoload 名仍为 `AudioManager`）。
2. **Godot headless 冒烟测试**
   - 命令：`godot --headless --path kokoro-godot/demo -- --smoke-test`（拆分前路径为 `examples/godot-demo`）
   - 结果：`[SMOKE] RESULT: PASS`；音频时钟从 0 推进到 32768 帧；Music 循环 1 个 Voice 持续活跃；`SFX.Shoot` 与空间事件各播放一次并完成；`dropped_commands=0`。
3. **Godot + CoreAudio 实机音频驱动**
   - 命令：`godot --display-driver headless --audio-driver CoreAudio --path kokoro-godot/demo -- --smoke-test`（拆分前路径为 `examples/godot-demo`）
   - Engine 自动匹配 `AudioServer` 混音率 192000 Hz；`[SMOKE] RESULT: PASS`；时钟 147456 帧（0.768s）；无 ObjectDB 泄漏警告。
4. **CPAL 独立播放**
   - `cargo run -p standalone-player` 在 192000 Hz / 2ch 设备上成功播放 1.2s，两个 Voice 完成，峰值 0.714，无丢命令。
5. **ObjectDB 泄漏警告**
   - Godot 4.7 在立即退出且全局 Playback 仍活跃时会报告 1 个泄漏实例（AudioStreamPlayback 释放竞态）。
   - 已添加 `AudioManager.shutdown()` 并在 Demo 冒烟测试中停止流后等待 0.1s 再退出，警告消失；正常退出时由 `_exit_tree` 自动调用停止逻辑。

### 已完成压力测试与性能基线（2026-12-23）

工具：`examples/stress-test`；完整数据与分析见 [docs/BENCHMARKS.md](benchmarks.md)。

- 矩阵：100/256/512 Voice × Block 64/128/256/512 × 44.1k/48k/192k 共 36 组全部 PASS；无丢命令/抢占/拒绝，时钟与 drain 不变量通过。
- 最紧配置 512 Voice / 192 kHz / Block 64：RTF 2.75×，平均 121.1 µs，p99 143.1 µs，实时预算 333.3 µs，Load 36.3%。
- 高频 churn（60 秒音频、18 万次 Voice 生命周期）：RTF 43.07×，RSS +0.1 MB，`dropped_commands=0`。
- 长时（10 分钟音频、256 Voice、每秒替换 1 个 Voice）：RTF 21.70×，RSS +0.2 MB，前后半段均值 +0.0 MB，无泄漏趋势。
- 空间化与效果器抽检：256 Voice 下 Load 5.2% / 4.7%，均远低于实时预算。
- 结论：当前未发现必须优化的瓶颈；Voice 线性扫描暂不优化，保留为 0.2 可选改进。

### 已完成 Godot 导出包验证（2026-12-23，Godot 4.7.2 + macOS 模板）

- 解决导出关键问题：Godot 默认把 WAV 作为资源导入，PCK 中不包含原始文件，导致导出后 `FileAccess` 读不到音频。已将 Demo 的 `audio/*.wav.import` 改为 `importer="keep"`（Godot Import 面板选择 `Keep File (exported as is)`），PCK 即包含原始 `audio/*.wav`。
- 导出配置：`kokoro-godot/demo/export_presets.cfg`（拆分前为 `examples/godot-demo/`；macOS 预设、`include_filter="*.wav"`、bundle id `com.kokoro.demo`）；`project.godot` 启用 `rendering/textures/vram_compression/import_etc2_astc=true`（Godot 4.7.2 universal/arm64 macOS 导出必需）。
- 本地安装了 Godot 4.7.2 导出模板（仅 macOS 模板：`~/Library/Application Support/Godot/export_templates/4.7.2.stable/macos.zip` + `version.txt`）。
- 验证结果：`--export-pack` 生成 193 KB PCK 且包含原始 wav；`--export-release "macOS"` 生成约 166 MB `.app`，包含 `Contents/Resources/Kokoro Audio Demo.pck` 与 `Contents/Frameworks/libkokoro_godot.dylib`；导出应用在 `--headless`（44100 Hz）与 CoreAudio（48000 Hz）冒烟测试均为 `[SMOKE] RESULT: PASS`。
- 说明：导出使用 ad-hoc 签名，Godot 自动写入 `Disable Library Validation` 授权；正式分发仍需开发者签名与公证。

### 仍需补充

1. **听感确认**
   - 自动冒烟测试与导出验证已覆盖 PCM、时钟、统计、PCK/扩展加载；最终音质与音量平衡建议由人工试听确认。
2. **代码级待改进（非阻塞 0.1）**
   - Voice 查找为线性扫描；压测显示 512 Voice 稳态与 60 秒高频 churn 均未出现热点，0.2 可保持现状或换为固定容量开放寻址表。
   - Godot `_mix` 忽略 `rate_scale`；`get_length()` 返回 0；仅立体声。
   - 主输出不自动限幅（Demo 已给 Master 添加 Limiter；CPAL 输出做 clamp）。
   - `AssetManager` 解码与重采样在控制侧同步执行，大文件可能阻塞主线程。
   - C ABI 尚未冻结。

## 6. 0.2 进展（2026-12-23）

### 第一阶段：运行时参数命令 + DSP 扩展

已完成：

- 运行时 Bus 效果器参数命令：`AudioCommand::SetBusEffectParam`（固定 32 字节内联名称）；`EngineControl::set_bus_effect_param` / `set_master_effect_param`；非法 Bus、非有限值、空/超长名称会返回 `EngineError`。
- 新增 DSP：`Compressor`（立体声联动、软拐点可选、dB 域 attack/release、平滑 makeup）、`Reverb`（Freeverb 风格）、`Chorus`（立体声调制延迟、反馈、参数平滑）；所有缓冲在 `prepare` 预分配，`process` 零分配。
- Godot：`KokoroAudioManager` 新增 `add_compressor_effect` / `add_reverb_effect` / `add_chorus_effect` / `set_bus_effect_param`；Demo 已添加新效果与运行时参数修改。

### 第二阶段：RTPC / State / Switch

已完成：

- 全局参数系统：`EngineControl::set_rtpc` / `set_switch` / `set_state`；`AudioCommand::SetRtpc` / `SetSwitch` / `SetState`；Renderer 预分配固定容量槽位表（默认 64，可用 `EngineConfig.max_rtpcs/max_switches/max_states` 调整），名称为 1..=32 字节内联 `ShortName`，音频线程零分配。
- RTPC：`RtpcBinding` 将全局连续参数线性映射到 `RtpcTarget::{Gain, Pitch, Pan}`（支持多绑定乘/加组合）；Voice 使用 `SmoothedValue`（5ms）平滑，存量 Voice 实时响应，新 Voice 以当前值初始化。
- Switch / State：`ClipDefinition::with_switch` / `with_state` 为 Clip 添加条件；Play 时在满足条件的 Clip 中执行 Single/Random/WeightedRandom 选择；没有匹配 Clip 时拒绝播放并计入 `rejected_plays`。
- Event 校验：RTPC 名称/范围、Switch/State 组和值名称、输入范围非空/有限、输出范围有限；非法配置返回 `EngineError::InvalidValue`。
- Godot：`KokoroAudioManager` 新增 `set_rtpc` / `set_switch` / `set_state`；`AudioEvent` 新增 Clip 条件数组与 RTPC 并行数组；Demo Music 事件通过 `MusicEnergy` RTPC 驱动增益，smoke 通过。
- 测试：`cargo test --workspace` 65 passed（DSP 17、Engine 20 等）；`cargo clippy --workspace --all-targets -- -D warnings` 通过。

### 第三阶段：Send / Return 与 Snapshot

已完成：

- Mixer 预分配 `max_sends_per_bus`（默认 4）个 `SendSlot`；`set_bus_send(source, target, gain)` 添加/更新 post-fader Send（5ms 平滑，0..16）。
- Send 目标必须比源 Bus 更早创建（`target.id < source.id`），Master 不能作为 Send 源且禁止自 Send；Solo 传播会沿 Send 目标传播，Return Bus 在源 Bus Solo 时保持可听。
- `EngineControl::set_bus_send` 与 `AudioCommand::SetBusSend`；Godot `KokoroAudioManager::set_bus_send`（两者都新建时自动先创建 target）。
- Snapshot：Control 侧跟踪 Bus 音量/Mute/Solo 与 Send 增益；`save_snapshot` / `apply_snapshot` / `remove_snapshot` / `snapshot`；恢复时通过常规命令应用（5ms 平滑），快照外的 Send 会被增益置 0（静音）。Godot 对应 `save_snapshot` / `apply_snapshot` / `remove_snapshot`。
- Demo：新建 `Reverb` Return Bus，SFX 经 Send 发送到 Reverb；smoke 中验证 Snapshot 保存/应用/删除。
- 测试：`cargo test --workspace` 68 passed（DSP 17、Engine 22、Mixer 4 等）；`cargo clippy --workspace --all-targets -- -D warnings` 通过。

### 第四阶段：Streaming / 后台解码（MVP）

已完成：

- `kokoro-decoder::StreamDecoder`：增量解码 + 有状态线性重采样，`StreamSource::{File, Bytes}`、`StreamChunk`、`stream.channels/source_sample_rate/target_sample_rate/total_source_frames/estimated_target_frames/read_chunk`。
- `kokoro-assets`：`AudioAsset.source: AssetSource::{Decoded, Streaming}`、`StreamingSource`；`AssetManager::load_file_streaming` / `load_bytes_streaming`；`decoded_buffer` / `streaming_source` / `is_streaming` 访问器。
- `kokoro-engine`：
  - `EngineControl::load_asset_file_streaming` / `load_asset_bytes_streaming`；`EngineError::Stream(String)`。
  - 每个活跃 Streaming Voice 创建 `StreamSession`：后台线程用 `StreamDecoder` 解码并写入 `rtrb` 无锁环形缓冲（容量约 0.25 秒，预取 2048 帧）；`LoopMode::Loop` 时 Producer 在 EOF 自动重开源；控制线程等待预取完成确保启动无欠载。
  - 含 Streaming Clip 的 Event 在控制侧选择 Clip（镜像 Switch/State 与独立 RNG），通过 `AudioCommand::Play` 携带 `StreamHandle` 与 `preselected_clip`；播放被拒绝/结束/停止/抢占时 `StreamHandle` 进入 garbage 队列，控制线程停止并 join 后台线程。
  - Voice 渲染支持 Streaming 逐帧插值、播放速率/RTPC Pitch、音量/RTPC Gain/Pan、空间化、淡入淡出与欠载静音重试；所有关键路径音频线程零分配。
- Godot：`AudioEvent.streaming` 导出属性；`AudioManager` 在 streaming 模式下调用 `load_asset_bytes_streaming`；Demo Music 事件启用 Streaming 并通过 headless smoke。
- 测试：`cargo test --workspace` 76 passed（Decoder 10、Assets 3、Engine 26 等）；`cargo clippy --workspace --all-targets -- -D warnings` 通过。
- 该阶段当时尚未支持 Seek、异步加载回调/Future、内存预算策略、长时间 Streaming 压测、C ABI Streaming 接口；这些已在第五阶段补齐（Seek/异步轮询/内存预算/C ABI）。

### 第五阶段：0.2 完善（Event / 调度 / 每 Voice 效果 / 异步加载 / C ABI）

已完成：

- **Streaming 完善**：
  - `EngineControl::seek_voice(handle, seconds)`：为 Streaming Voice 创建从目标帧预填充的新 `StreamSession`，通过 `AudioCommand::SeekStream` 替换 `StreamHandle` 并重置插值；旧 Stream 经 garbage 停止/join；控制侧维护 `VoiceHandle -> VoiceStream` 映射，Stream 结束自动清理。
  - `LoadMode::{DecompressOnLoad, Streaming}` 与 `load_asset_file_with_mode` / `load_asset_bytes_with_mode`（资产 + 引擎层）。
  - 异步加载：`load_asset_file_async` / `load_asset_bytes_async` 返回 `AssetLoadHandle`；后台 `kokoro-asset-load` 线程解码/重采样，`poll_asset_load` 在控制侧注册并返回 `AssetId`；支持错误传播。
  - 内存预算：`set_memory_budget` / `memory_usage_bytes`（资产 + 引擎层）；`AssetError::MemoryBudgetExceeded`；计数解码 PCM + Streaming 编码字节，`unload` 扣减。
- **Event 增强**：
  - `SelectionMode::Sequential`（按合格 Clip 顺序循环）与 `SelectionMode::Shuffle`（随机起点 + 互质步长仿射置换，每轮覆盖全部合格 Clip）；控制侧 Streaming 预选同步支持。
  - `ClipDefinition::with_loop_region(start_frames, end_frames)` 与 Voice 解码播放回绕（Streaming 暂按整段素材循环）。
  - `EventDefinition::with_cooldown_ms`（`EventStateSlot` 记录最近触发采样，冷却内拒绝并计入 `rejected_plays`）。
  - Godot `AudioEvent` 同步支持 `cooldown_ms`、`clip_loop_start_frames`、`clip_loop_end_frames` 与 selection_mode 3/4。
- **Sample-Accurate 调度**：`schedule_event` / `schedule_event_with` / `schedule_event_id`（绝对采样位置，Block 内前段静音、精确帧启动）；`schedule_event_after` / `_with` 相对延迟；`schedule_event_quantized` 下一 Grid/Beat/Bar 边界；Godot/C ABI 同步。
- **每 Voice 效果链与尾音**：
  - `Voice` 预分配 `EffectChain::new(max_effects_per_voice)`（默认 4）；`EngineControl::add_voice_effect` 控制线程 `prepare` 后插入；效果链在 Voice 渲染输出后处理。
  - `Delay` / `Chorus` / `Reverb` 的 `tail_frames` 驱动 Voice 尾音保持（`tail_remaining`）；Voice 结束/抢占/拒绝时通过 `EffectChain::pop` 逐个归还 garbage，避免音频线程 drop；Voice 重用前重置，测试验证效果不泄漏。
  - Godot 便捷方法 `add_voice_{gain,lowpass,highpass,delay,limiter,compressor,reverb,chorus}_effect`；C ABI 同步。
- **Snapshot 增强**：记录通过 `set_bus_effect_param` 设置过的 Bus 效果器参数（`EffectParamState`），`apply_snapshot` 恢复；新增回归测试。
- **C ABI 同步**：扩展 `KokoroEngineConfig`、`KokoroEventDesc`、`KokoroRtpcBinding`；新增效果器添加/参数、RTPC/State/Switch、Send/Snapshot、Streaming/Seek、异步加载轮询、内存预算、调度与每 Voice 效果函数；FFI 测试覆盖扩展路径。
- **压力测试扩展**：`stress-test --features` 加入 Compressor/Reverb/Chorus、Send/Return、RTPC 绑定与运行时 RTPC/Switch/State/Send/Snapshot 更新；256/512 Voice 抽检 PASS，RSS 无增长。
- 测试：`cargo test --workspace` 92 passed（Engine 40、Decoder 10、Assets 4、FFI 2 等）；`cargo clippy --workspace --all-targets -- -D warnings` 通过。

仍需后续（不阻塞 0.2 核心完成）：

- Streaming 长时（10 分钟）实时压力验收与 Streaming 循环区域：0.2.1 已实现循环区域并记录实时验收；异步 Future/回调风格 API 仍待后续。
- Event Instance 解耦：Layered / Multi-track / Blend Container；Steal 淡出细化。
- Backend: 设备切换错误处理、真实设备 CPAL 复测与 Bus Meter；动态 Bus 删除/重建（Bus Meter 已在 0.2.1 提供）。
- DSP：带限/多相重采样；动态 DSP Graph；RTPC 滤波器映射。
- 交互式音乐 / Beat/Bar 段落切换原列入 0.3，最新规划见下节。

## 7. 下一步（建议顺序）

1. **混音与 DSP**。按目标设备复测高并发、分数变速、流式与双耳联合负载，确认质量档和预算。
2. **设备验证**。补充人工听感、设备热插拔和 macOS CoreAudio 实机复测，记录目标设备的恢复延迟。
3. **空间音频**。用获授权的实测 HRIR 和耳机评估定位与切换，复测多视角动态运动下的 CPU 预算。
4. **后续**：0.7 音乐与多层容器，0.8 Bank 编译，0.9 Godot Editor 与 Profiler。验收条件见[路线图](../STATUS.md#后续里程碑)。

## 8. 维护约定

- 每次版本发布更新 `CHANGELOG.md` 与 `docs/PROGRESS.md` 快照。
- 新增音频线程代码必须检查 `docs/TESTING.md` 的实时安全清单。
- 新增 crate 必须更新 `README.md` 与 `docs/ARCHITECTURE.md` 的 crate 表。
- 修改公共 API 同步更新 `docs/API.md`；Godot 适配层文档在独立仓库 `kokoro-godot`。

## 各版测试与平台记录

### 0.5 / 0.6 本地集成

2026-12-29，Windows x64 / Rust 1.96.0。以 `cefaeec` 为起点，合并动态混音、空间音频、补偿与重采样 `21035a4`、双耳与滤波遮挡 `21c64b4`，补门面和宿主联动回归。工作区默认、全特性、Release 各 **387 项通过**。全目标全特性严格 Clippy、严格 rustdoc、rustfmt、Rust 1.94.1 全目标、无默认特性的 `kokoro` 检查和 MSVC `/W4 /WX` C 头文件程序通过。未进行本次新功能的跨平台 CI、第三方实测 HRIR 听评或设备长测。

- [延迟补偿](../../crates/kokoro-engine/tests/latency.rs)：两条音乐路径处理延迟相差 17 帧，同帧 37 触发 UI 和两条音乐路径。UI 仍在帧 37 输出，音乐两路左耳在帧 54 叠加，右耳保留合成 HRIR 的两帧时差，在帧 56 叠加。对照分块 1/7/64/257，另覆盖旁路、创作回声和超预算回滚。
- [C 头文件程序](../../crates/kokoro-ffi/tests/header.c) 验证控制接口、预算失败和返回 Bus 电平。头文件与 DLL 的 120 个函数名一致。`ffi.rs` 在提交后覆盖原始 HRIR 数组，验证 PCM 仍使用已复制的脉冲，非法替换保留旧版本。
- 独立 Godot 集成分支在 Windows Godot 4.8 的 Dummy / WASAPI（44100 Hz）上通过。分屏区域发送与 RTPC 联动，切换内置模型到外部合成脉冲，清除 RTPC 后返回电平归零。停止后双耳池计费归零，丢命令、丢通知、流欠载均为 0。

### 0.4.x 离线验收

2026-12-29，Windows x64 / Rust 1.96.0，本地工作树：`cargo test --workspace --locked` 默认、`--all-features` 和 `--release` 各 **328 项通过，0 失败**。`cargo fmt --all -- --check`、全目标全特性严格 Clippy、严格 rustdoc、Rust 1.94.1 工作区全目标检查和 `kokoro` 无默认特性检查通过。MSVC `/W4 /WX` 编译链接 `tests/header.c`，运行当前 DLL，验证同一轮询入口的静音、去重、恢复及空指针处理。未重跑远程 CI、独立 Godot 适配器、声卡或长测。

```bash
cargo test --locked -p kokoro --no-default-features --examples
cargo run --locked -p kokoro --no-default-features --example audio_check -- --batch testdata/audio_check.json
# 预期状态 1；CI 验证失败样本时应断言该退出码
cargo run --locked -p kokoro --no-default-features --example audio_check -- --batch testdata/audio_check_invalid.json
cargo run --locked -p kokoro --no-default-features --example footstep_trace -- mute
```

- 合法清单退出 0；坏清单的 JSONL 含 14 条错误、1 条警告。`Footstep` 的第 0 片引用失效，第 1 片 `loop_end_frames=48001` 超过 48000。另测加权选片、条件冲突、未命中样例、重名、无效 Bus、坏文件、并发上限和流式/内存预算边界。`middleware.rs` 验证失败后原定义身份、顺序选片、预算和 ID 不变，收紧并发的警告不阻止合法更新。
- `footstep_trace` 在第 37 帧预约同一事件的两个实例，验证此前 PCM 为零、此后左右声道只含一份 0.25，解析每条 JSONL 核对对象、实例、Voice、素材和时间。参数 `conditions` 在命令处理帧 0 报 `Rejected(Conditions)`；`reject`、`virtual`、`stream`、`mute` 分别在帧 37 报 `Rejected(Concurrency)`、`Virtualized(OverLimit)`、`StreamWaiting`、`RouteMuted`。`stream` 使用极低带宽和非阻塞渲染入口；离线等待预读会掩盖该情形。
- `streaming.rs` 用托管 Seek 控制等待，帧 37 到期，帧 96 `StreamReady` 并 `Started`。`middleware.rs` 验证 Send 绕过静音父级、Solo 和开关切换。`realtime.rs` 检测开启诊断后的托管流恢复，以及 80 次触发均不轮询通知、持续 `maintain()` 的情形：溢出可见，PCM、时钟、实例终态、资产回收正确，回调内分配、扩容和释放均为零。

### 既往版本

2026-12-28 五卷复查修订后，Windows x64 / Rust 1.96.0：`cargo test --workspace --locked` 默认配置、`--all-features`、`--release` 各 **321 项通过，0 失败，0 忽略**（含文档测试）。严格 Clippy、rustfmt、严格 rustdoc、Rust 1.94.1 全工作区全目标检查和 `kokoro` 无默认特性检查通过。当时头文件和 DLL 的 104 个函数名一致，C 程序链接运行通过。`KokoroVoiceEvent` 扩大后不再支持用旧头文件调用轮询。10 个库均在本地离线打包并通过包内编译验证。核心 `7e55d82` 的 [Windows、Linux、macOS 和 MSRV CI](https://github.com/xmimu/kokoro/actions/runs/52282323391) 全部通过。次日的声卡、长测与 Godot 验收见第 4 节。

2026-12-26 macOS arm64 / Apple M5 Pro / Rust 1.98 历史验证：**268 个 Rust 测试通过，0 失败**（含文档测试）。严格 Clippy、rustfmt、rustdoc、`kokoro` 无默认特性检查和 C 头文件链接测试通过。覆盖契约见 [STABILITY.md](../ARCHITECTURE.md#回收背压与可观测性)。

---

## 2. 测试矩阵

| 测试目标 | 位置 | 数量 | 重点验证 |
| --- | --- | ---: | --- |
| 基础类型 | `crates/kokoro-types/src/lib.rs` | 4 | Planar 布局、缩放混音、时间换算、配置校验 |
| DSP | `crates/kokoro-dsp/src/*.rs` | 18 | 平滑、内置效果器、尾音/reset、数值稳定性 |
| DSP 自动化 | `crates/kokoro-dsp/tests/automation.rs` | 7 | 参数平滑、取消滤波目标保留尾音、限幅上限、准备前设参、驻留大小及延迟饱和 |
| 解码 | `crates/kokoro-decoder/src` + `tests/testdata.rs` | 11 | WAV/OGG/FLAC、重采样、定位和分块一致性 |
| 资源 | `crates/kokoro-assets/src/lib.rs` | 8 | 重采样、缓存模式、重复热重载、卸载保活与预算 |
| 空间 | `crates/kokoro-spatial` | 11 | 声像、衰减、Doppler、多视角、区域边界、HRIR 校验与内置模型 |
| Mixer | `crates/kokoro-mixer/src` | 9 | Bus 路由、Mute/Solo、效果链、Send/Return 与整批规划 |
| 后端 | `crates/kokoro-backend/src/lib.rs` | 5 | 离线流式、调度、暂停/Seek、WAV 往返、跨内部块驱动与多声道错误 |
| 引擎内部 | `crates/kokoro-engine/src` | 23 | 控制锁隔离、流生命周期、最低水位优先、循环定位、命令上限、计划版本与重试、变速等价性 |
| 接纳 | `crates/kokoro-engine/tests/admission.rs` | 9 | 并发、抢占、保留槽、淡出与虚拟化接纳 |
| 异步加载 | `crates/kokoro-engine/tests/async_load.rs` | 8 | 取消、缓存命中、预算、重采样一致性 |
| 引擎 | `crates/kokoro-engine/tests/engine.rs` | 28 | RTPC、Switch/State、选择、调度、效果与空间音频 |
| 中间件 | `crates/kokoro-engine/tests/middleware.rs` | 41 | 对象/实例、快照、Bank 多条诊断与并发收紧、独立层包络与容量、路由追踪及状态查询 |
| 管线 | `crates/kokoro-engine/tests/pipeline.rs` | 2 | WAV fixture 加载播放、播放期间注销事件 |
| 分配检测 | `crates/kokoro-engine/tests/realtime.rs` | 14 | 通知溢出、虚拟化、变速、发声点、计划索引、混音层、Bus 自动化、多视角、区域、双耳与补偿切换 |
| 双耳 | `crates/kokoro-engine/tests/binaural.rs` | 13 | 方向平滑、遮挡、尾音、暂停、Seek、槽位复用和预算 |
| 补偿 | `crates/kokoro-engine/tests/latency.rs` | 6 | 分组对齐、旁路、耳间时差、重排与预算 |
| 变速 | `crates/kokoro-engine/tests/resampling.rs` | 4 | PCM 和流式频谱、切档、短循环、背压 |
| 动态混音 | `crates/kokoro-engine/tests/mix_automation.rs` | 9 | 滤波、Send、优先级、旁路与尾音、路由计划及背压 |
| 空间渲染 | `crates/kokoro-engine/tests/spatial_audio.rs` | 11 | 多视角、Doppler、遮挡、虚拟化与逐 Voice 区域发送 |
| 门面集成 | `crates/kokoro/tests/spatial_mix.rs` | 1 | 区域、RTPC Send、快照及诊断分块一致性 |
| 生命周期与 PCM | `crates/kokoro-engine/tests/regressions.rs` | 23 | 抢占、调度、快照、尾音和逐帧一致性 |
| Streaming | `crates/kokoro-engine/tests/streaming.rs` | 35 | 单许可交接、等待与恢复追踪、等待时限、恢复对齐、循环回滚、频谱、Seek、欠载与 EOF |
| 虚拟化 | `crates/kokoro-engine/tests/virtualization.rs` | 24 | 逻辑容量、半径竞争、同块重要性、暂停持槽、溢出隔离、每组整块预算与替换顺序 |
| Voice envelope | `crates/kokoro-engine/tests/voice_envelope.rs` | 5 | 虚拟化/停止淡化与欠载时钟 |
| Voice policy | `crates/kokoro-engine/tests/voice_policy.rs` | 16 | 有限音超时、源帧与尾音、关闭后计费、满队列时 Bus/Voice 析构重入 |
| Voice timeline | `crates/kokoro-engine/tests/voice_timeline.rs` | 15 | 交接取消、候补提前结束、变速循环滤波、RTPC 平滑越阈与四种路由的跨块一致性 |
| FFI | `crates/kokoro-ffi/src/lib.rs` + `tests/ffi.rs` | 14 | C ABI、并发渲染、字符串与数组校验、HRIR 复制、有限音超时、Voice 管理与诊断 |
| 文档示例 | `crates/kokoro/src/lib.rs` | 1 | 门面 crate doctest 编译 |
| 检查与追踪示例 | `crates/kokoro/examples` | 3 | 好坏清单、预算边界、双角色脚步的五种原因与 JSONL 导出 |
| 压力测试工具 | `examples/stress-test/src/main.rs` | 9 | TimingStats、CLI 参数、RSS 采样、回调超时门槛与模式解析 |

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

### 0.4 复查新增验收

对应[修订前实验](middleware-review-04.md)，性能数据见[基准](benchmarks.md)。默认、全特性和 Release 比修订前各多 21 个测试。以下场景必须同时核对状态和实际输出：

- 同 ID 的上限降至 1，两个旧声存活时即时和预约播放均拒绝；停止一条后 `StealOldest` 恢复一换一。已知长度的 WAV 缩短后，失效循环区间在完整解码和流式下均拒绝发布。
- 10 ms 的有限音等待唯一流许可，在采样帧 480 结束；`PlayFromElapsedTime` 的 2,400 帧短音按时到达 EOF，许可归还后都不能补播。预读仍有效时验证第一段 PCM 对齐当前游标。
- 同一组内用 5、6、9、10 次检查验证局部替换，交换低优先级声音提交顺序得到相同结果。一个组溢出时另一个组可独立降级、恢复。无计划、先发计划、后发计划三种情况下，同块对象重要性命令都在半径重评前生效。
- 0 dB 层进入时已有层继续渐变。5 ms RTPC 降至零后在 1/64/257 帧分块下同帧交接。96→48 kHz 和 2 倍速分别检查折叠频率与通带；加速循环回绕后滤波窗口不能再读取前奏。
- `audio_check` 在 `testdata/tone_440_1s.wav` 的 `[36000,48000)` 输出预约帧 37 和实际起播帧 37。改为 `[36000,49000)` 或 2 倍速仅给 48,000 帧/秒，分别以范围和带宽错误退出。C 头文件程序通过同一轮询函数验证即时播放、预约帧、实例和素材来源、虚拟化原因、空指针及队列排空行为。

### 0.4 虚拟通道与流预算验收（以下保留修订前数据）

2026-12-28 Windows x64 Release 复测：36 组矩阵全部通过。以下三项使用 48 kHz、256 帧回调，均通过回调超时率和 RSS 检查，停止后活跃实例与流会话均归零。`managed` 与 `virtual` 的回调分配计数均为 0。新增 `managed --features` 的四组混合负载各测 938 块，超时和回调分配均为 0，见[性能基准](benchmarks.md)。下文 600 秒长测为历史记录。

| 模式 | 配置 | 回调超时 | 流式欠载 |
| --- | --- | ---: | ---: |
| `managed` | 1024 逻辑 / 128 真实，5 秒音频 | 0 / 938 | 不适用 |
| `stream` | 32 个流，实时 6 秒 | 0 / 1125 | 0 |
| `virtual` | 1024 逻辑 / 128 真实，实时 12 秒，6 秒一周期 | 0 / 2250 | 0 |

基础用例使用内存 PCM、两个逻辑槽、一个真实槽和零过渡时长，无需配置流管理器。低优先级循环 A（0.25）让位给 64 帧短音 B（0.75），随后恢复 A，原 handle 有效且没有 `Stolen`。若等待期间停止 A，B 结束后应静音。分块对照、流式乱序回复、分组与宿主回归见[设计第 8 节](../ARCHITECTURE.md#真实槽虚拟化与恢复)。

PCM 虚拟化基础与增益/迟滞/组预算由 `crates/kokoro-engine/tests/virtualization.rs` 覆盖。流 worker 的带宽预算、并发 Seek 与取消生命周期由 `streaming.rs`、内部 stream 测试和 `stress-test --mode stream` 覆盖。该模式的实时时长按 wall clock 计算；离线渲染 600 秒 PCM 不能代替 10 分钟实时 Streaming 验收。

2026-12-26 macOS arm64 / Apple M5 Pro：`cargo run --release -p stress-test -- --mode stream --voices 32 --block-size 256 --sample-rate 48000 --seconds 600` 通过。目标音频 600 秒，wall 823.283 秒，32 会话，PCM 环负载峰值 3,072,000 bytes，欠载 0，峰值输出 15.9985；停止后 active voices、stream sessions 和 PCM 环负载均为 0。

`cargo test -p kokoro-engine --locked --test streaming managed::` 覆盖单许可下的会话归还、双流交接、原句柄续播、虚拟与真实 Seek、取消、文件重开失败，以及在 Ready 前后排入控制命令。`tests/realtime.rs` 检查渲染线程在交接、Seek、半径移动重评和显式虚拟化控制期间的分配与释放。上面的十分钟数据来自常规流式压力测试；虚拟化反复往返由如下 `stress-test --mode virtual` 实时长测单独验收。

`crates/kokoro-engine/tests/virtualization.rs` 的 `radius` 模块覆盖 A–B–C 链式邻域、重叠簇、边界、组隔离与无位置声源、移动重评与恢复、暂停持槽、邻居替换、溢出诊断、参考算法对照及非法配置。`voice_policy.rs` 覆盖显式策略、有限音虚拟推进/EOF/超时、循环恢复位置、路由增益、`reserved_real`、效果预算和满队列回滚。`crates/kokoro-ffi/tests/ffi.rs::ffi_voice_management_config_diagnostics_and_control` 覆盖 C 版本化配置/策略校验、组/半径事件、统计读取与显式虚拟化/恢复调用。

`voice_timeline.rs` 对照 1、64、257、512 帧回调：第 64 帧将高优先级声的音量设为零，48 kHz、5 ms 平滑、零交接淡化时，阈值设为 -60 dB 和 -12 dB 时低优先级声分别在第 304、244 帧恢复。`streaming.rs` 的 `pending_stream_does_not_reserve_a_render_slot_or_block_pcm` 用句柄核对顺序：预读完成前先验证 PCM 恢复和非零输出，再调用 `maintain()` 等待就绪并验证高优先级流恢复。

2026-12-26 macOS arm64 / Apple M5 Pro / Rust 1.98 实时虚拟化长测通过：

```bash
cargo run --release -p stress-test -- --mode virtual --voices 32 --real-voices 8   --block-size 256 --sample-rate 48000 --seconds 600 --cycle-seconds 6
```

结果（补齐 0.4 策略/虚拟时钟/路由/效果预算后的最终复测）：wall 600.002 秒（112,500 块，100 个周期，每周期降级、虚拟中 Stop、替换、批量恢复与 Seek），欠载 0，峰值会话 8，PCM 环负载峰值 768,000 bytes；100 次恢复延迟平均 159.48 ms、p95 197.38 ms、最大 213.96 ms；回调 allocator 操作 0（单回调最大 0），降级遗漏 0，命令错误 0；`peak_real=8`、`peak_virtual=32`、`virtualizations=924`、`realizations=800`；停止后 active/sessions/ring 均为 0，RSS 从 7.8 MB 到 12.4 MB（+4.7 MB）。`Assertions: PASS`。

同一模式扩大规模抽检（`--voices 1024 --real-voices 128 --seconds 12 --cycle-seconds 6`）通过：wall 12.001 秒（2,250 块，2 周期），欠载 0，峰值会话 128，PCM 环负载峰值 12,288,000 bytes，两次恢复延迟平均 113.23 ms、最大 139.77 ms，回调 allocator 操作 0（修复了恢复候选稳定排序的临时缓冲分配，并加入 `tests/realtime.rs::large_restore_sort_does_not_touch_allocator` 回归），`peak_real=128`、`peak_virtual=1024`、`virtualizations=1154`、`realizations=256`，停止后 active/sessions/ring 均为 0，`Assertions: PASS`。

## 历史手动验收

### 0.4 发布候选验收（2026-12-29）

Windows 11 x64 26100，i7-14700KF，Rust 1.96.0，Release。核心 `7e55d8229e6109036a9cc03b681cecc22c9a2423`；独立 `kokoro-godot` 适配器 `13c607fb9838f8eb58c2c37d7e7d13a8b151d227`，其 9 个核心依赖均锁定到上述提交。以下分开记录实际声卡、模拟回调和离线输出。

**实际声卡：CPAL / WASAPI。** Windows 默认设备 RME Babyface Pro，44.1 kHz 双声道。按第 4.2 节 `--soak-seconds 600` 的逻辑运行，临时测试程序将 `Soak.Stream` 的 `PlayOptions` 音量设为 `0.0001`（−80 dB）并增加抽样计数。未更改系统音量或示例默认输出。48 kHz OGG/Vorbis 连续播放 600 秒，输出时间线循环区间 `[0.1 s, 0.5 s)`。停止清理后时钟为 26,462,734 帧（600.062 秒）。

- 一次起播、一次完成。5,978 次主总线抽样均检测到信号，峰值 0.00003564，最大抽样间隔 112.53 ms。后端错误、流欠载、命令和通知丢失、拒播、抢占均为 0。停止后活跃实例、流会话和环缓冲全部归零。
- 抽样无法排除间隔中的短促异常。本轮未做硬件回环录音、人工听音、热插拔或默认设备切换。第 4.2 节的原始命令会按示例默认音量播放测试音。

**Godot 4.8.stable.official.6b1d9928d。** 适配器的 rustfmt、严格 Clippy、Release 单元测试（1 项）和插件构建通过。先在工作区 Demo 导入并测试，再将 Windows 本地插件 ZIP 解包到无导入缓存的 Demo 副本，按构建脚本写入扩展清单后复测。两次导入均成功，四次冒烟均输出 `[SMOKE] RESULT: PASS` 并退出 0，未见泄漏警告。测试时将 Godot 输出总线设为 −60 dB，Kokoro Master 表头在此之前读取。

| 驱动 | 主工程 / 干净工程关停前采样帧 | 驱动验证 |
|---|---:|---|
| Dummy | 143,360 / 143,360 | `AudioServer.get_driver_name()` 为 `Dummy`，44.1 kHz |
| WASAPI | 147,968 / 147,456 | `WASAPI`，`IAudioClient3` 已激活，44.1 kHz 双声道，周期 441 帧 |

每次均接纳 10 次播放，出现预期的 2 次并发拒播和 1 次抢占。检查了流式音乐、Seek、效果、半径限制、虚拟化与恢复、热重载、对象实例、混音层和电平；关闭前丢命令、丢通知和欠载均为 0。故意以 Dummy 运行并要求 WASAPI，测试按预期退出 1，证明驱动回退会被识别。复测时在适配器目录运行：

```powershell
./tools/build.ps1 -Release
godot --headless --path demo --import
godot --display-driver headless --audio-driver Dummy --path demo --max-fps 60 --quit-after 600 -- --smoke-test --expect-audio-driver=Dummy
godot --display-driver headless --audio-driver WASAPI --verbose --path demo --max-fps 60 --quit-after 600 -- --smoke-test --expect-audio-driver=WASAPI
```

**按系统时钟模拟回调。** 32 路 WAV、32 逻辑 / 8 真实的默认带宽和紧带宽虚拟化各运行 600 秒。共 337,500 块，3 次渲染超时、零欠载，停止后资源归零。完整计时、带宽、恢复延迟和一小时离线 DSP 负载见[性能基准](benchmarks.md)。

**离线与专项回归。** 以下两个额外测试程序独立于工作区 Rust 测试计数：

- 两个引擎分别以整段解码和流式方式渲染，每组 600 秒，循环素材最后四分之一。WAV 48 kHz 原速和 2 倍速、立体声 WAV 48 kHz、FLAC 24 kHz、OGG 44.1 kHz 原速和 48 kHz 1.5 倍速，共比较 312,120,000 个声道样本。绝对误差超过 `1e-5` 的样本、非有限值、静音块和欠载均为 0。允许离线等待解码。
- C 程序使用当前头文件和 Release DLL，在 600 秒音频时间内完成 30,000 轮预约、起播、虚拟、恢复和停止，逐条验证 150,000 条 `KokoroVoiceEvent` 的来源、ID、采样帧和转换原因，并检查缓冲区两侧哨兵、静音段与终态。命令和通知均未丢失。

`offline-render` 生成的 5 秒立体声 WAV 峰值为 0.949982，无削波。唯一超过 20 ms 的连续双声道静音位于 4.30–4.40 秒，与 4 秒时停止、300 ms 淡出和 4.4 秒再次触发的编排一致。另以 Release 单线程复跑 `realtime`、`streaming`、`virtualization`、`voice_envelope`、`voice_policy`、`voice_timeline`，103 项全部通过。

### 4.0 历史验收状态（2026-12-25）

| 项目 | 状态 | 说明 |
| --- | --- | --- |
| Rust 自动化 | 通过 | 268 项测试、Clippy、fmt、rustdoc、无默认特性、C 头文件程序 |
| Godot 自动冒烟（Windows） | 通过 | Godot 4.8，Dummy 与 WASAPI 驱动，导入退出码 0 |
| CPAL 实时播放（Windows） | 通过 | 默认设备 44.1 kHz / 2ch；10 分钟 Streaming 实时验收 `[SOAK] RESULT: PASS`（`underruns=0`、`dropped=0`、后端错误 0、`audio_time_seconds=600.3`，见 4.2） |
| 人工听感确认 | **待人工执行** | 当前环境仅 Windows 且无法替代人耳确认；按 4.1–4.3 逐项试听并记录 |
| macOS 平台 | 历史已验证 | Godot 4.7.2 导入、Dummy/CoreAudio 冒烟与 macOS 导出包通过（见 4.3/4.5） |
| Linux 平台 | 仅 CI | CI 运行测试/编译/C 头文件；未做真实音频设备播放验证 |
| CPAL 设备切换/错误 | **待实机复测** | 设备热插拔、系统切换默认设备、多采样率回退与错误计数需在真实声卡环境确认；当前 API 无设备选择接口 |

### Windows 十分钟实时流式记录

2026-12-25 Windows x86_64 / Rust 1.96 Release 实测（默认设备 44100 Hz / 2ch）：

```text
Soak final: EngineStats { block_number: 60031, dropped_notifications: 0, stream_underruns: 0, active_voices: 0, scheduled_voices: 0, late_plays: 0, peak_voices: 1, total_plays: 1, completed_voices: 1, stolen_voices: 0, rejected_plays: 0, dropped_commands: 0, commands_processed: 3, sample_position: 26473759, audio_time_seconds: 600.3119954648527, master_peak: 0.35642582, last_block_frames: 441 }
[SOAK] RESULT: PASS (600.0s realtime streaming, 600.1s audio, underruns=0, dropped=0)
```
