# Kokoro 开发进度（Progress Snapshot）

## 2027-01-02 · 0.7.0 音乐与容器、空间传播

[空间传播](SPATIAL_AUDIO.md#多层遮挡和滑动门)现可根据宿主的射线和门洞几何计算透射与绕射。Rust、C 和 Godot 使用同一套求解逻辑。

[多轨容器](MUSIC.md)可以在同一父实例上同步起播、混合、切换段落和插入提示音。已覆盖跨块和跨变速的采样帧、整组预留与失败回滚，见[本地验收](TESTING.md#07-音乐与容器)。

## 0.7 前置 B

[结构化日志和独立追踪订阅](API.md#结构化日志)已接入核心、C 和 Godot。基础通知、详细追踪和不同订阅者各自统计丢失。JSONL 写入或刷新失败后，可换新文件重试。见[本地联调](TESTING.md#07-前置-b-本地联调)及[回调基准](BENCHMARKS.md#07-诊断回调复测)。

## 0.7 前置 A

Rust、C、Godot 和离线检查工具已统一使用 Parameter、Selector 和 Mix Layer。选片在提交时完成，混音层通过独立句柄控制。详见[接口对照](NAMING_PLAN.md)、[本地联调](TESTING.md#07-前置-a-本地联调)与[后续诊断计划](DIAGNOSTICS_PLAN.md)。

## 2027-01-01 · 0.6.1 修复版

修复解码中的非有限样本、资源标识冲突、流式欠载时的渲染开销和声部复用时的状态残留。改进前瞻限幅器、双二阶滤波和增益平滑的精度。CI 现在还从解包后的 crate 运行测试。详见[变更记录](../CHANGELOG.md)。

## 2027-01-01 · 0.6.0 发布（含 0.5 混音里程碑）

按[深化计划](history/PLAN_05_06.md)推进。[SOFA 离线编译、Rust 和 C 加载](HRTF.md)及独立 Godot 适配器的文件和字节接口已在 macOS arm64 本地验证。Godot 4.7.2 导出包以 Dummy 44.1 kHz、CoreAudio 48 kHz 通过冒烟。当前 256 点上限会丢弃部分尾部，默认拒绝有损裁剪。

双耳启动时关闭，外部 HRIR 默认最近邻。[内置 Viking T](hrtf/HRTF_VIKING.md) 在 44.1 / 48 kHz 使用时间对齐双线性插值，分别为 166 / 128 抽头。1,513 个方向逐样本复现，两种整圈垂直留出 ITD p95 为 13.3 / 14 µs，ILD p95 均不超过 0.924 dB。分发时保留[署名、许可与变更说明](../crates/kokoro-hrtf/THIRD_PARTY_NOTICES.txt)。MIT KEMAR 保留为[离线校准](hrtf/HRTF_CALIBRATION.md)和回归参考。ARI、CIPIC 和 [HUTUBS](HRTF.md#hutubs-独立复测) 测量数据不随内置库交付。

0.5.1 支持全局 RTPC 控制总线音量、滤波和发送，六种曲线、优先级覆盖、加法、乘法、平滑和[整批绑定](mixing/MIX_AUTOMATION.md)。0.6.3 支持[事件与声部选档](SPATIAL_AUDIO.md#事件与声部的空间档位)。C 的 `KokoroEventDesc` 已加入 `spatial_profile`。新接口见 [API](API.md)。

增加[双耳优先级和自适应降级](hrtf/HRTF_RUNTIME.md)，覆盖 128 路运动声源、四视角和高采样率参数模型。设备回调测试与离线计时分开记录。快速转头对照样本支持匹配全段 RMS，仍需耳机盲听。

本机工作区 454 项、混音与空间渲染及接口 Release 413 项、离线工具 39 项通过。另有快速转头样本的增益检查。严格 Clippy、rustdoc、格式检查和 C 头文件程序通过。头文件与 macOS 动态库的 129 个函数名一致。远程三平台 CI 未运行。

## 历史快照

> **快照时间**：2026-12-29
>
> **最新发布版本**：[v0.4.0](https://github.com/xmimu/kokoro/releases/tag/v0.4.0)（Voice 管理、虚拟化与流式预算）。10 个核心库版本统一为 `0.4.0`，27 个内部依赖约束均为 `^0.4.0`。C ABI 和 Rust 迁移要点见[变更记录](../CHANGELOG.md)。
>
> 已处理[五卷复查](history/MIDDLEWARE_REVIEW_0_4.md)中的并发收紧、循环校验、等待超时、流带宽、集中起播、空间组隔离、增益过渡和混叠。Godot 适配由独立仓库维护。
>
> **工作树**：0.5 / 0.6 Rust、C 和 Godot 本地集成，未发布。核心仓库 86 个 Rust 源文件（含测试与示例）。
>
> **Windows x64 自动化验证**：工作树默认、全特性和 Release 各 `387 passed / 0 failed`。fmt、严格 Clippy、严格 rustdoc、Rust 1.94.1 检查和 C 头文件程序通过。相对 0.4.0，`KokoroVoiceEvent` 布局不变；Rust 穷举匹配需处理六个新增通知和 `AttenuationModel::Curve`。具体范围见[测试记录](TESTING.md)。

**2026-12-29 · 0.5 / 0.6 Rust 核心集成**：

- [0.5 动态混音](mixing/MIX_AUTOMATION.md)：全局 RTPC 控制指定 Bus 滤波器和 Send，绑定按优先级回落。补齐旁路淡化和整批路由图切换。水下、战斗、对白全部 36 种进出顺序通过。
- 补偿默认关闭，按指定 Bus 对齐直达、子 Bus、Send 和旁路。三档变速可运行时切换；优化后 32 路 1.25 倍速 Balanced 块均值中位数降低约 37%。[变速与双耳抽测](BENCHMARKS.md)另列出超时与测试条件。
- [0.6 空间音频](SPATIAL_AUDIO.md)：最多四个视角合成一份输出，可配置距离曲线、Doppler、宿主遮挡和低通、八个球形区域。双耳模式默认关闭，可选内置参数模型或外部 HRIR。补偿与双耳组合回归确认独立 UI 不延后，耳间时差保持。
- C 头文件与 DLL 120 个导出函数一致。独立 Godot 适配器已通过本地 4.8 Dummy 和 WASAPI 联调。未打包第三方 HRIR，未进行耳机定位听评、新功能跨平台 CI 或设备长测。

**2026-12-29 · 0.4.x 开发里程碑（不单独发布）**：

- A：`diagnose_bank_update` 收集字段错误和并发收紧警告；`audio_check --batch` 读取轻量 JSON，离线解码、检查条件样例和预计并发流负载。坏清单输出 14 条错误、1 条警告，退出 1。失败保留运行注册表、ID、预算与顺序选片进度。
- B：`VoiceTrace::write_json_line` 在宿主导出记录，Rust/C 可开启流和路由通知。`footstep_trace` 同帧脚步通过条件、并发、虚拟化、流等待和路由静音五种验收。停止轮询后，音频持续推进，终态和回收可独立完成。
- [核心 `cefaeec`](https://github.com/xmimu/kokoro/actions/runs/52460990130) 与 [Godot `c1fdd23`](https://github.com/xmimu/kokoro-godot/actions/runs/52461131618) 均通过三平台 CI。Windows Godot 4.8 按构建脚本预写扩展清单，Dummy / WASAPI 通过。以上结果只覆盖 0.4.x。

**0.4.0 发布验收**：核心 `7e55d82` 已通过[三平台 CI 与 MSRV](https://github.com/xmimu/kokoro/actions/runs/52282323391)。[kokoro-godot `13c607f`](https://github.com/xmimu/kokoro-godot/commit/13c607fb9838f8eb58c2c37d7e7d13a8b151d227) 锁定该核心提交，Windows Godot 4.8 的工作区 Demo 和干净工程均通过 Dummy / WASAPI。CPAL 实际声卡运行 600 秒，欠载与后端错误均为 0。三个实时模拟负载各运行 600 秒，合计 337,500 块、零欠载、3 次渲染超时；另完成 60 分钟音频的离线 DSP 测试。[验收范围](TESTING.md)与[耗时、内存](BENCHMARKS.md)已记录。

**复查后进展**：

- 按组隔离半径计算，`max_radius_checks` 按每组每内部块计费，工作量超限可报告 `RadiusBudget`。对象重要性保持命令优先，已覆盖移动和计划在同块到达的组合。
- 采用按 ID 排序的发声点表、同帧评分复用和计划句柄索引。压测单独统计预热前首块及同帧预约；8 个真实流在 384,000 帧/秒预算下完成 120 秒模拟回调，欠载、超时和回调分配均为 0。详见[基准](BENCHMARKS.md)。
- 提前交付 `validate_bank_update`、单文件 `audio_check` 和 Rust/C 播放追踪。混音层已独立过渡；滤波器 RTPC、Send 自动化、完整工程校验器和编辑器仍按[路线图](ROADMAP.md)分期交付。

**2026-12-25 0.3.0 发布快照**：

- 低频策略：`EngineControl::tick_logic` 在回调外重建并发布带版本计划（实例 ID、代次、VoiceHandle、优先级、生效帧）；Renderer 每块从预分配三缓冲无锁读取最新完整计划，校验对象/路由版本、条目预算和实例存活，过期计划不复活已停止实例，版本不匹配或不完整时下一块重试。
- 实例可观测性：控制侧有界实例注册表保留非终态记录，按 FIFO 淘汰终态；Rust `instance_state` / `instance_reject_reason`、C `kokoro_engine_instance_status` 与状态常量、Godot `instance_status` 均可不依赖通知队列查询，拒绝原因在终态可见前写入。
- 驱动与统计：`EngineStats::pending_commands` 暴露控制侧命令队列深度（不改变 C `KokoroStats` 布局）；`kokoro-backend` 新增 `render_offline_with_logic`，`offline-render` 示例每块显式调用 `tick_logic`；`stress-test --mode logic` 记录密集对象更新与集中预约的分位数和命令积压。
- 测试与验收：新增 RTPC 分层清除回落、通知溢出下实例状态一致、暂停实例跨 `tick_logic` 保持状态并恢复、离线 `tick_logic` 驱动、命令积压统计与 `--mode logic` 参数解析等回归（Rust 测试由 178 增至 191）；Release 基准两组配置（256/64/64 与 512/128/128）超时 0、`dropped_commands=0`、峰值待处理命令分别为 192 与 384，渲染 p99 分别为 233.4 µs 与 588.1 µs（见 [BENCHMARKS.md](BENCHMARKS.md)）。C 头文件程序、Godot 4.8 冒烟、严格 Clippy 与 rustfmt 通过。

**2026-12-25 0.2.0 / 0.2.1 发布快照**：

- 发布 `0.2.0`（Streaming、RTPC/State/Switch、Send/Return、Snapshot、Sample-Accurate 调度、每 Voice 效果、异步加载轮询、C ABI 同步）与 `0.2.1`（对象/实例、共享流线程、生命周期与背压修复、静音与路由修正、原子重载、可观测性）。
- 稳定性修订：命令/垃圾/通知分离 SPSC 环；每引擎最多 2 个共享流线程，流启动失败可重试，恢复时唤醒预读；流式循环区域按 Clip 边界回绕并支持 Seek；C ABI 并发渲染返回 `BUSY`、新增错误码与按线程状态。
- 测试与验收：Rust 178 项全部通过；严格 Clippy、rustfmt、rustdoc、`kokoro` 无默认特性、C 头文件程序通过；Godot 4.8 Windows 首次导入退出码 0，Dummy/WASAPI 冒烟 PASS；CPAL 默认设备（44.1 kHz / 2ch）冒烟与 10 分钟实时 Streaming 验收通过（600.1 s 音频，`underruns=0`、`dropped_commands=0`、后端错误 0，见 [TESTING.md](TESTING.md) 4.0/4.2）。
- 仍需人工完成：真实设备人工听感确认、macOS/Linux 本轮复测、CPAL 设备热插拔/多采样率实机验证（详见 [TESTING.md](TESTING.md) 4.0）。异步加载仍为 `AssetLoadHandle` 轮询，不提供 Future/回调风格 API。

**2026-12-24 未发布改动**：已接入对象与实例、局部参数、延迟接纳、流管理器、独立用户音量与混音层、原子批量重载。Windows 测试从 138 增至 158 项；C 头文件程序、Godot 4.8 Dummy/WASAPI、Release 矩阵 36/36、60 秒高频启停与 10 分钟离线音频通过。见 [中间件设计](MIDDLEWARE.md)、[测试](TESTING.md) 和 [基准](BENCHMARKS.md)。下文第 1–6 节为 2026-12-23 的历史快照，线程、路由和调度以新设计为准。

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

工具：`examples/stress-test`；完整数据与分析见 [docs/BENCHMARKS.md](BENCHMARKS.md)。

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
4. **后续**：0.7 音乐与多层容器，0.8 Bank 编译，0.9 Godot Editor 与 Profiler。验收条件见[路线图](ROADMAP.md)。

## 8. 维护约定

- 每次版本发布更新 `CHANGELOG.md` 与 `docs/PROGRESS.md` 快照。
- 新增音频线程代码必须检查 `docs/TESTING.md` 的实时安全清单。
- 新增 crate 必须更新 `README.md` 与 `docs/ARCHITECTURE.md` 的 crate 表。
- 修改公共 API 同步更新 `docs/API.md`；Godot 适配层文档在独立仓库 `kokoro-godot`。
