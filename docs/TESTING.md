# Kokoro 测试与验证

Kokoro 的核心原则：**音频引擎不能只靠“听起来正常”判断质量**。因此从 0.1 起就建立了无设备依赖的离线渲染测试体系，并把实时安全约束当作可验证的不变量。

---

## 1. 运行测试

```bash
# 全量测试（推荐）
cargo test --workspace

# 仅核心运行时
cargo test -p kokoro-engine

# 仅解码（测试素材通过开发依赖提供）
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

### 0.7 音乐与容器

macOS arm64、Rust 1.98.0 本地开发版。工作区默认、全部特性和 Release 各通过 **571、572、571** 项，门面无默认特性示例通过 3 项。格式、全目标全特性严格 Clippy、严格 rustdoc 和 C 程序均通过。头文件与本机动态库的 160 个函数名一致。

- [音乐测试](../crates/kokoro-engine/tests/music.rs)在普通和管理模式分别按 1、31、64、257、512 帧分块，逐样本核对第 100 帧双轨、第 394 帧 Stinger 和第 400 帧起的 16 帧交叉淡化。44.1、48、96 kHz 下用独立公式核对 123→137→109 BPM、变拍和大时钟原点，最远检查第 1,234,567 拍。覆盖预约、逻辑、真实槽、分组和流许可不足，队满回滚、子轨撤销、父实例停止、对象销毁、关停和参数回落。
- [渲染单测](../crates/kokoro-engine/src/renderer/music.rs)用受控空环替代一个流的输入，验证整组延期后同帧启动、耗尽重试、解码错误保留旧段和过期预约取消。[实时测试](../crates/kokoro-engine/tests/realtime.rs)循环 32 轮预约、延期、交叉淡化、拒播、停止与停读，回调内分配和释放均为零。
- [C 程序](../crates/kokoro-ffi/tests/header.c)以 `-Wall -Wextra -Werror` 编译，检查空指针、无效描述、父子 ID、目标和实际帧及取消原因。[Rust 示例](../crates/kokoro/examples/music_trace.rs)按 257 帧离线输出 JSONL。宿主复测记录见独立适配器仓库 `docs/RELEASING.md`。本轮不包含真实设备听评、长测或跨平台 CI。

### 0.7 前置 B 本地联调

macOS arm64，Rust 1.98.0。工作区默认、全部特性和 Release 分别通过 **557、558、557** 项，另有 3 项无默认特性的门面示例测试。格式、全目标严格 Clippy 和严格 rustdoc 通过。[诊断计划](DIAGNOSTICS_PLAN.md)记录级别、容量与后续范围。

- [诊断回归](../crates/kokoro-engine/tests/diagnostics.rs)覆盖级别、分类、限频窗口、键数与队列容量、设备错误增量、Bank 位置、三方读取、停读、源环满和失败重试。写入器在回调中读取统计并再次分发，刷新失败后原有记录和新到记录均可读取。异步解码失败在获取结果时只报告一次。
- [实时回归](../crates/kokoro-engine/tests/realtime.rs)对照关闭、默认、详细、订阅者停读四档。回调内零分配与释放，PCM、预约帧、终态和完成数一致。回调耗时、超时和追踪载荷见[三轮复测](BENCHMARKS.md#07-诊断回调复测)。
- [C 程序](../crates/kokoro-ffi/tests/header.c)以 `-Wall -Wextra -Werror` 编译、链接并运行。验证回调只在主动处理时触发，注销、递归处理、空指针、双角色同帧、三个游标和容量不足。头文件与 macOS 动态库的 158 个函数名一致。
- `audio_check` 合法和错误清单分别退出 0 和 1，机器输出依旧为 JSONL。五组 `footstep_trace` 场景均验证了游戏、录制与模拟分析器读取。CI 增加 `cargo test --locked -p kokoro --no-default-features --examples`。
- 独立 Godot 适配器在 Godot 4.7.2、Dummy 44.1 kHz 的 Demo 通过冒烟与八场景切换。坏条件首次记录 4001，再次失败合并为 2 次。导出遇到已存在的文件时保留原记录，重启后旧订阅失效。未执行跨平台 CI 或真实设备长测。

### 0.7 前置 A 本地联调

在 macOS arm64 上验证了[命名调整](NAMING_PLAN.md)。工作区默认配置通过 546 项测试，启用全部特性通过 547 项。另有 3 项无默认特性的门面示例测试通过。格式检查、全目标全特性严格 Clippy 和严格 rustdoc 通过。

- [中间件测试](../crates/kokoro-engine/tests/middleware.rs)覆盖同名选择器的两种读取范围、单次覆盖、预约后改值、容量上限和失败回滚。[实时测试](../crates/kokoro-engine/tests/realtime.rs)检查含选择器与参数的预约实例在回调中无分配和释放。
- [C 测试程序](../crates/kokoro-ffi/tests/header.c)使用新头文件编译、链接并运行，验证复合条件、非法输入、拒播和清除参数后的 PCM。头文件与 macOS 动态库的 148 个函数名一致。
- 离线检查的合法清单退出 0，错误清单退出 1。双角色脚步追踪的五个场景均通过。
- Godot 4.7.2 使用 Dummy 44.1 kHz，Demo 通过冒烟和八场景切换，macOS 导出应用通过冒烟。验证了条件错误索引、局部输入隔离和参数清除后的电平恢复。本轮未做真机声卡听评或跨平台 CI。

### 0.5 / 0.6 本地集成

2026-12-29，Windows x64 / Rust 1.96.0。以 `cefaeec` 为起点，合并动态混音、空间音频、补偿与重采样 `21035a4`、双耳与滤波遮挡 `21c64b4`，补门面和宿主联动回归。工作区默认、全特性、Release 各 **387 项通过**。全目标全特性严格 Clippy、严格 rustdoc、rustfmt、Rust 1.94.1 全目标、无默认特性的 `kokoro` 检查和 MSVC `/W4 /WX` C 头文件程序通过。未进行本次新功能的跨平台 CI、第三方实测 HRIR 听评或设备长测。

- [延迟补偿](../crates/kokoro-engine/tests/latency.rs)：两条音乐路径处理延迟相差 17 帧，同帧 37 触发 UI 和两条音乐路径。UI 仍在帧 37 输出，音乐两路左耳在帧 54 叠加，右耳保留合成 HRIR 的两帧时差，在帧 56 叠加。对照分块 1/7/64/257，另覆盖旁路、创作回声和超预算回滚。
- [C 头文件程序](../crates/kokoro-ffi/tests/header.c) 验证控制接口、预算失败和返回 Bus 电平。头文件与 DLL 的 120 个函数名一致。`ffi.rs` 在提交后覆盖原始 HRIR 数组，验证 PCM 仍使用已复制的脉冲，非法替换保留旧版本。
- 独立 Godot 集成分支在 Windows Godot 4.8 的 Dummy / WASAPI（44100 Hz）上通过。分屏区域发送与 RTPC 联动，切换内置模型到外部合成脉冲，清除 RTPC 后返回电平归零。停止后双耳池计费归零，丢命令、丢通知、流欠载均为 0。

- [真峰值限幅](mixing/TRUE_PEAK.md)覆盖 16 倍检测、独立 64 倍复核、补偿与旁路、尾音和实时分配检测。[变速实测](mixing/RESAMPLING_VALIDATION.md)保留原速附近的误差和三轮 CPU 对照。
- [混音测试](mixing/MIX_AUTOMATION.md#自动验证)：按优先级绑定、解除、快照回落、36 种进出顺序、扫频、脉冲、效果旁路、路由图替换及队列失败原子性。
- [空间测试](SPATIAL_AUDIO.md#平滑实时约束与验证)：分屏、第三人称、瞬移、乱序遮挡、区域边界、Doppler 在虚拟时间和流式读取中的一致性。
- [跨模块回归](../crates/kokoro/tests/spatial_mix.rs)：干声和区域返回的共同父级静音，仅区域返回的自动化 Send 通向输出。第 300 帧撤销 Send 后虚拟化，第 337 帧恢复快照后重新出声，遮挡一侧视角使功率减半，清除 Parameter 后第 818 帧再次静音。1、64、257 和 512 帧分块的 PCM 逐样本一致。用 `cargo test --locked -p kokoro --no-default-features --test spatial_mix` 复测。
- 回调分配检测覆盖多目标更新、路由切换、四视角与八区域，另有 [Release 变速与托管声部抽检](BENCHMARKS.md)。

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

2026-12-26 macOS arm64 / Apple M5 Pro / Rust 1.98 历史验证：**268 个 Rust 测试通过，0 失败**（含文档测试）。严格 Clippy、rustfmt、rustdoc、`kokoro` 无默认特性检查和 C 头文件链接测试通过。覆盖契约见 [STABILITY.md](STABILITY.md)。

---

## 2. 测试矩阵

| 测试目标 | 位置 | 数量 | 重点验证 |
| --- | --- | ---: | --- |
| 基础类型 | `crates/kokoro-types/src/lib.rs` | 4 | Planar 布局、缩放混音、时间换算、配置校验 |
| DSP | `crates/kokoro-dsp/src/*.rs` | 30 | 短淡化边界、前瞻峰值窗口、低频高 Q 精度、尾音/reset |
| DSP 自动化 | `crates/kokoro-dsp/tests/automation.rs` | 8 | 参数平滑、取消滤波目标保留尾音、限幅上限、准备前设参、驻留大小及延迟饱和 |
| 解码 | `crates/kokoro-decoder/src` + `tests/testdata.rs` | 12 | WAV/OGG/FLAC、非有限样本清理、重采样、定位和分块一致性 |
| 资源 | `crates/kokoro-assets/src/lib.rs` | 10 | PCM 清理、路径与字节键隔离、缓存模式、重复热重载、卸载保活与预算 |
| 空间 | `crates/kokoro-spatial` | 11 | 声像、衰减、Doppler、多视角、区域边界、HRIR 校验与内置模型 |
| Mixer | `crates/kokoro-mixer/src` | 10 | Bus 路由、Mute/Solo、快照权重与淡化预测、Send/Return 与整批规划 |
| 后端 | `crates/kokoro-backend/src/lib.rs` | 5 | 离线流式、调度、暂停/Seek、WAV 往返、跨内部块驱动与多声道错误 |
| 引擎内部 | `crates/kokoro-engine/src` | 41 | 控制锁隔离、流生命周期、最低水位优先、循环定位、命令上限、计划版本与重试、变速等价性 |
| 接纳 | `crates/kokoro-engine/tests/admission.rs` | 9 | 并发、抢占、保留槽、淡出与虚拟化接纳 |
| 异步加载 | `crates/kokoro-engine/tests/async_load.rs` | 11 | 取消、缓存隔离、非有限样本与重载、预算、重采样一致性 |
| 引擎 | `crates/kokoro-engine/tests/engine.rs` | 28 | Parameter、Selector、选择、调度、效果与空间音频 |
| 中间件 | `crates/kokoro-engine/tests/middleware.rs` | 49 | 选择器作用域与容量、对象/实例、快照、Bank 多条诊断与并发收紧、跨引擎与过期素材校验、独立层包络与容量、路由追踪及状态查询 |
| 管线 | `crates/kokoro-engine/tests/pipeline.rs` | 2 | WAV fixture 加载播放、播放期间注销事件 |
| 诊断 | `crates/kokoro-engine/tests/diagnostics.rs` | 8 | 日志限频、结构化位置、独立订阅、溢出与失败重试 |
| 分配检测 | `crates/kokoro-engine/tests/realtime.rs` | 29 | 通知溢出、虚拟化、变速、发声点、计划索引、混音层、Bus 自动化、多视角、区域、双耳与补偿切换 |
| 双耳 | `crates/kokoro-engine/tests/binaural.rs` | 30 | 方向平滑、遮挡、尾音、暂停、Seek、槽位复用和预算 |
| 补偿 | `crates/kokoro-engine/tests/latency.rs` | 9 | 分组对齐、旁路、耳间时差、重排与预算 |
| 变速 | `crates/kokoro-engine/tests/resampling.rs` | 7 | PCM 和流式频谱、切档、短循环、背压 |
| 动态混音 | `crates/kokoro-engine/tests/mix_automation.rs` | 20 | 滤波、Send、优先级、旁路与尾音、路由计划及背压 |
| 空间渲染 | `crates/kokoro-engine/tests/spatial_audio.rs` | 21 | 多视角、Doppler、遮挡、虚拟化与逐 Voice 区域发送 |
| 门面集成 | `crates/kokoro/tests/spatial_mix.rs` | 1 | 区域、Parameter Send、快照及诊断分块一致性 |
| 生命周期与 PCM | `crates/kokoro-engine/tests/regressions.rs` | 23 | 抢占、调度、快照、尾音和逐帧一致性 |
| Streaming | `crates/kokoro-engine/tests/streaming.rs` | 36 | 单许可交接、等待与恢复追踪、等待时限、恢复对齐、循环回滚、频谱、Seek、欠载与 EOF |
| 虚拟化 | `crates/kokoro-engine/tests/virtualization.rs` | 24 | 逻辑容量、半径竞争、同块重要性、暂停持槽、溢出隔离、每组整块预算与替换顺序 |
| Voice envelope | `crates/kokoro-engine/tests/voice_envelope.rs` | 5 | 虚拟化/停止淡化与欠载时钟 |
| Voice policy | `crates/kokoro-engine/tests/voice_policy.rs` | 18 | 静音快照抢占、有限音超时、尾音、关闭计费、效果器析构与引用环 |
| Voice timeline | `crates/kokoro-engine/tests/voice_timeline.rs` | 15 | 交接取消、候补提前结束、变速循环滤波、Parameter 平滑越阈与四种路由的跨块一致性 |
| FFI | `crates/kokoro-ffi/src/lib.rs` + `tests/ffi.rs` | 19 | C ABI、并发渲染、字符串与数组校验、HRIR 复制、有限音超时、Voice 管理与诊断 |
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
12. 其余测试覆盖：运行时效果器参数、Parameter Gain/Pitch/Pan、Selector、Send/Return、Snapshot、Sequential/Shuffle、Event Cooldown、Clip Loop Region、Sample-Accurate 调度、`schedule_event_after`/`schedule_event_quantized`、每 Voice 效果与重用清理、Voice 效果尾音、Snapshot 效果参数恢复。

### 确定性说明

- Renderer 的 RNG 使用固定种子，命令与随机化顺序确定。
- 已就绪 PCM 在相同配置、相同命令和分块下可复现；`render_planar` / `render_interleaved` 内部切块策略一致。托管流异步重开取决于后台调度，不能用离线帧数推算其完成时刻。
- 离线渲染适合做回归基准（可保存 WAV 哈希或样本对比）。

---

### 0.4 复查新增验收

对应[修订前实验](history/MIDDLEWARE_REVIEW_0_4.md)，性能数据见[基准](BENCHMARKS.md)。默认、全特性和 Release 比修订前各多 21 个测试。以下场景必须同时核对状态和实际输出：

- 同 ID 的上限降至 1，两个旧声存活时即时和预约播放均拒绝；停止一条后 `StealOldest` 恢复一换一。已知长度的 WAV 缩短后，失效循环区间在完整解码和流式下均拒绝发布。
- 10 ms 的有限音等待唯一流许可，在采样帧 480 结束；`PlayFromElapsedTime` 的 2,400 帧短音按时到达 EOF，许可归还后都不能补播。预读仍有效时验证第一段 PCM 对齐当前游标。
- 同一组内用 5、6、9、10 次检查验证局部替换，交换低优先级声音提交顺序得到相同结果。一个组溢出时另一个组可独立降级、恢复。无计划、先发计划、后发计划三种情况下，同块对象重要性命令都在半径重评前生效。
- 0 dB 层进入时已有层继续渐变。5 ms RTPC 降至零后在 1/64/257 帧分块下同帧交接。96→48 kHz 和 2 倍速分别检查折叠频率与通带；加速循环回绕后滤波窗口不能再读取前奏。
- `audio_check` 在 `testdata/tone_440_1s.wav` 的 `[36000,48000)` 输出预约帧 37 和实际起播帧 37。改为 `[36000,49000)` 或 2 倍速仅给 48,000 帧/秒，分别以范围和带宽错误退出。C 头文件程序通过同一轮询函数验证即时播放、预约帧、实例和素材来源、虚拟化原因、空指针及队列排空行为。

### 0.4 虚拟通道与流预算验收（以下保留修订前数据）

2026-12-28 Windows x64 Release 复测：36 组矩阵全部通过。以下三项使用 48 kHz、256 帧回调，均通过回调超时率和 RSS 检查，停止后活跃实例与流会话均归零。`managed` 与 `virtual` 的回调分配计数均为 0。新增 `managed --features` 的四组混合负载各测 938 块，超时和回调分配均为 0，见[性能基准](BENCHMARKS.md)。下文 600 秒长测为历史记录。

| 模式 | 配置 | 回调超时 | 流式欠载 |
| --- | --- | ---: | ---: |
| `managed` | 1024 逻辑 / 128 真实，5 秒音频 | 0 / 938 | 不适用 |
| `stream` | 32 个流，实时 6 秒 | 0 / 1125 | 0 |
| `virtual` | 1024 逻辑 / 128 真实，实时 12 秒，6 秒一周期 | 0 / 2250 | 0 |

基础用例使用内存 PCM、两个逻辑槽、一个真实槽和零过渡时长，无需配置流管理器。低优先级循环 A（0.25）让位给 64 帧短音 B（0.75），随后恢复 A，原 handle 有效且没有 `Stolen`。若等待期间停止 A，B 结束后应静音。分块对照、流式乱序回复、分组与宿主回归见[设计第 8 节](VOICE_MANAGEMENT.md)。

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

**按系统时钟模拟回调。** 32 路 WAV、32 逻辑 / 8 真实的默认带宽和紧带宽虚拟化各运行 600 秒。共 337,500 块，3 次渲染超时、零欠载，停止后资源归零。完整计时、带宽、恢复延迟和一小时离线 DSP 负载见[性能基准](BENCHMARKS.md)。

**离线与专项回归。** 以下两个额外测试程序独立于工作区 Rust 测试计数：

- 两个引擎分别以整段解码和流式方式渲染，每组 600 秒，循环素材最后四分之一。WAV 48 kHz 原速和 2 倍速、立体声 WAV 48 kHz、FLAC 24 kHz、OGG 44.1 kHz 原速和 48 kHz 1.5 倍速，共比较 312,120,000 个声道样本。绝对误差超过 `1e-5` 的样本、非有限值、静音块和欠载均为 0。允许离线等待解码。
- C 程序使用当前头文件和 Release DLL，在 600 秒音频时间内完成 30,000 轮预约、起播、虚拟、恢复和停止，逐条验证 150,000 条 `KokoroVoiceEvent` 的来源、ID、采样帧和转换原因，并检查缓冲区两侧哨兵、静音段与终态。命令和通知均未丢失。

`offline-render` 生成的 5 秒立体声 WAV 峰值为 0.949982，无削波。唯一超过 20 ms 的连续双声道静音位于 4.30–4.40 秒，与 4 秒时停止、300 ms 淡出和 4.4 秒再次触发的编排一致。另以 Release 单线程复跑 `realtime`、`streaming`、`virtualization`、`voice_envelope`、`voice_policy`、`voice_timeline`，103 项全部通过。

### 4.0 历史验收状态（2026-12-25，最新核心测试见第 1 节）

| 项目 | 状态 | 说明 |
| --- | --- | --- |
| Rust 自动化 | 通过 | 268 项测试、Clippy、fmt、rustdoc、无默认特性、C 头文件程序 |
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
- `--soak-seconds` 每 10 秒打印进度。测试音应只起播一次，停止前始终活跃，无意外终态、解码失败、丢通知、欠载、丢命令和后端错误。约每 100 ms 抽样检查主总线峰值，连续超过 1 秒未检测到测试音则失败。设备时钟至少推进请求时长的 95%；停止后 2 秒内活动数、许可与环负载应归零。以下历史成绩使用此前的检查条件。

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

# 移动与批量恢复，另测 4 组有限音 Parameter 对照（3 ≤ R < L）
cargo run --release -p stress-test -- --mode managed --voices 1024 --real-voices 128 --seconds 5 --features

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

说明：压测工具使用 `--release` 构建；结果依赖机器性能，跨机器对比时请以相同环境复测。同帧突发起播与紧带宽结果见[最新性能基准](BENCHMARKS.md)。设备中断与端到端延迟需单独实机测试。

### 4.5 Godot 导出验证

Godot 导出验证流程与结果已迁移至 `kokoro-godot` 仓库 `docs/GODOT.md`。

## 5. FFI 边界测试

`crates/kokoro-ffi/tests/ffi.rs` 验证：

- `kokoro_engine_create(&default)` 返回非空
- 生成 WAV 字节 → `kokoro_engine_load_asset_bytes` → `register_event` → `play_event` → `render_interleaved`
- 输出峰值 > 0.4，结束后剩余帧静音
- `stats` 的 `total_plays`、`completed_voices`、`sample_position`
- `create_emitter`、`set_listener`、`create_bus`、`set_bus_volume`、`destroy`
- 必填路径和名称区分空指针与非法 UTF-8；合法 WAV 可省略扩展名。并发控制、独占渲染、队列背压和策略拒绝也由 FFI 用例验证。

---

## 6. CI 与本地打包

仓库的 [CI](../.github/workflows/ci.yml) 在 Windows/Linux/macOS 上运行工作区测试、严格 Clippy 和 rustdoc、格式检查、无默认特性检查、FFI 编译及 C 头文件链接运行。Linux 另做 Rust 1.94 核心检查和分发包验证。运行以下命令会将 11 个库和测试素材包一起打包、解压到临时工作区，再通过本地 Cargo 补丁解析同批依赖，运行所有目标和特性的测试。

```bash
bash tools/test-packages.sh
```

验证未提交的改动时加 `--allow-dirty`。开发依赖 `kokoro-testdata` 提供合成音频、双耳脉冲和示例清单。发布到注册表时先发布此包，让单独下载其他 crate 的开发者也能编译测试。正常构建核心库和 Godot 插件时不会链接这些素材。

注意：

- 本仓库的 CI 不验证 Godot 适配层。三平台构建和 Linux 无头冒烟测试的配置见独立仓库 [kokoro-godot](https://github.com/xmimu/kokoro-godot) 的 README。
- CPAL 测试在无音频设备的 CI 上只做编译检查；声卡播放放在手动/专用 runner。

---

## 7. 测试数据

测试素材位于 [kokoro-testdata](../testdata/)。其中三份合成 `.khrtf` 用于插值与 C 接口测试，[转换测试](../tools/hrtf/test_compile_sofa.py) 逐字节核对生成结果。

| 文件 | 格式 | 参数 | 用途 |
| --- | --- | --- | --- |
| `tone_440_1s.wav` | WAV PCM 16-bit | 44.1 kHz mono 1.0 s | 解码/重采样/引擎管线 |
| `stereo_tone.wav` | WAV PCM 16-bit | 48 kHz stereo 0.5 s | 立体声解码、独立声道验证 |
| `tone_440_1s.ogg` | OGG Vorbis | 48 kHz stereo 1.0 s（ffmpeg 内置编码器生成） | OGG 解码 |
| `tone_440_1s.flac` | FLAC | 44.1 kHz mono 1.0 s | FLAC 解码 |

生成方式：WAV 由 Python 标准库合成；FLAC 由 `ffmpeg -c:a flac` 转码；OGG 由 `ffmpeg -ar 48000 -ac 2 -c:a vorbis -strict -2` 转码（当前 ffmpeg 未带 libvorbis）。如需替换为 libvorbis 音质更好的 fixture，只需保持测试断言范围合理。
