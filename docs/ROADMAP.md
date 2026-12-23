# Kokoro 路线图（Roadmap）

本文档给出从 0.1 到 1.0 的版本规划、范围边界、验收标准与风险。状态图例：

- 已完成：代码 + 自动化测试或已验证
- 部分完成：代码已实现但缺少实机验收
- 未开始：尚未实现
- 延后：明确延后（非当前阶段目标）

---

## 版本总览

| 版本 | 代号 | 主题 | 状态 |
| --- | --- | --- | --- |
| 0.1.0 | Core Runtime | Voice / Event / Mixer / DSP / Spatial / Godot Adapter | 已完成（剩余人工听感） |
| 0.2.0 | Advanced Runtime | Streaming / RTPC / State / Switch / Send / Snapshot / Scheduler | 核心范围完成（本地提交；长时 Streaming 压测/带限重采样/Layered Container 留作后续） |
| 0.3.0 | Spatial & Music | 高级空间音频 / 交互式音乐 | 未开始 |
| 0.4.0 | Authoring Data | AudioEvent / AudioBank / 编译管线 | 未开始 |
| 0.5.0 | Godot Editor Plugin | 编辑器面板 / Profiler / Preview | 未开始 |
| 1.0.0 | Production Ready | 稳定性 / 跨平台 / 文档 / 发布 | 未开始 |

> **0.1.0 状态**：全部核心功能与自动化测试已完成；已在 Godot 4.7.2（headless + CoreAudio）与 CPAL/CoreAudio 实机完成冒烟验证；压力测试与性能基线已完成（见 `docs/BENCHMARKS.md`）；macOS 导出包验证已完成（PCK 包含原始音频、导出 .app 冒烟 PASS）；剩余人工听感确认（见 `docs/PROGRESS.md`）。

---

## 0.1.0 — Core Runtime

**定位**：对标 FMOD Core 的核心子集，能够承载中小型 Godot 游戏基础音频；独立 Runtime 可离线运行。

### 交付物清单

| 能力 | 状态 | 说明 / 证据 |
| --- | --- | --- |
| Cargo Workspace 与 11 个 crate | 已完成 | `Cargo.toml` + `crates/*` |
| `EngineControl` / `EngineRenderer` 拆分 | 已完成 | `kokoro-engine/src/control.rs`、`renderer.rs`；`types_are_send_and_control_is_sync` |
| 无锁有界命令队列 | 已完成 | `crossbeam_queue::ArrayQueue`；`EngineError::CommandQueueFull` |
| Garbage 回收到控制线程 | 已完成 | `pending_garbage: VecDeque` + `ArrayQueue<Garbage>`；`unregisters_event_while_playing_safely` |
| 多 Voice 播放与 `VoiceHandle` | 已完成 | `playing_generated_tone_and_finishes` 等 11 个引擎测试 |
| Play / Stop / Pause / Resume / Fade | 已完成 | `pause_resume_and_fade_out` |
| 音量 / 音高 / 循环 / 线性插值 | 已完成 | Voice 渲染逻辑；`plays_generated_tone_and_finishes` 零点检测 |
| Event：单 Clip / 随机 / 加权随机 | 已完成 | `weighted_and_random_clip_selection` |
| Event：随机音量/音高 | 已完成 | `with_randomization`；`renderer_splits_large_callbacks_deterministically` |
| Event：并发限制 Reject / StealOldest | 已完成 | `concurrency_reject_and_steal_oldest` |
| 全局 Voice 优先级抢占 | 已完成 | `global_voice_stealing_prefers_lowest_priority` |
| Bus 树、音量平滑、Mute、Solo | 已完成 | `kokoro-mixer` 3 个测试 + `bus_volume_and_event_gain_stack` |
| Effect Chain | 已完成 | `bus_effect_chain_processes_audio`；`EffectChain` 预分配容量 |
| DSP：Gain / Pan / Biquad LP/HP / Delay / Limiter | 已完成 | `kokoro-dsp` 7 个测试 |
| 参数平滑 `SmoothedValue` | 已完成 | 2 个测试；Gain/Pan/Bus/Spatial 使用 |
| WAV / OGG / FLAC 解码 | 已完成 | `kokoro-decoder` 7 个测试（含 4 个 fixture 测试） |
| 线性重采样 | 已完成 | `resample_changes_length_and_preserves_pitch`；Asset 加载时重采样 |
| AssetManager / 缓存 / 卸载 | 已完成 | `kokoro-assets` 2 个测试；`loads_wav_fixture_through_asset_manager_and_plays` |
| Spatial：Listener / Emitter / 衰减 / 声像 | 已完成 | `kokoro-spatial` 5 个测试；`spatial_panning_attenuation_and_moving_emitter` |
| Doppler 数学函数 | 已完成（未接线） | `doppler_approaching_source_raises_pitch`；0.2 接入 Voice |
| CPAL 实时后端 | 已完成 | CoreAudio 192000 Hz / 2ch 实机运行通过；`examples/standalone-player` |
| 离线渲染 + WAV 导出 | 已完成 | `kokoro-backend` 测试通过；`examples/offline-render` 实测输出 WAV |
| C ABI + 头文件 | 已完成 | `crates/kokoro-ffi/include/kokoro.h`；`ffi_end_to_end_offline` |
| Godot 4.5+ GDExtension | 已完成 | `cargo build` 产出 6.4 MB cdylib；Godot 4.7.2 `--import` + 两种音频驱动 smoke test PASS |
| Godot Demo 工程与 GDScript API | 已完成 | `examples/godot-demo/` 在 Godot 4.7.2 实机冒烟 PASS；内置 `--smoke-test` |
| 压力测试与性能基线 | 已完成 | `examples/stress-test` + `docs/BENCHMARKS.md`；48 组矩阵、60s churn、10min long 全部 PASS |
| Godot 导出包验证 | 已完成 | `examples/godot-demo/export_presets.cfg` + `importer="keep"`；macOS `.app` 导出与导出应用 smoke PASS |
| 文档体系 | 已完成 | README + docs/7 篇 + CHANGELOG |

### 0.1.0 验收标准（Release Criteria）

- [x] `cargo test --workspace` 全部通过（48 tests）
- [x] `cargo check --workspace --all-targets` 无 warning / error
- [x] `cargo run -p offline-render` 生成有效 WAV（峰值受 Limiter 限制 ≤ 0.95，时钟推进正确）
- [x] `cargo build -p kokoro-godot` 成功生成动态库
- [x] Godot 4.7.2 中扩展加载与 headless / CoreAudio 冒烟测试通过（手动交互验收仍建议执行）
- [x] 在真实 CoreAudio 设备上运行 `standalone-player`（192000 Hz / 2ch，1.2s 播放完成；音质听感建议人工确认）
- [x] 基础压力测试与性能基线：48 组矩阵、60s 高频 churn、10min 长时运行全部 PASS（见 `docs/BENCHMARKS.md`）
- [x] Godot macOS 导出：PCK 包含原始音频，导出 `.app` 的 headless / CoreAudio 冒烟测试 PASS

### 0.1.0 明确延后项

- 文件 Streaming / 后台解码 / 内存预算
- RTPC / State / Switch / Snapshot / Send / Return
- 交互式音乐、Beat/Bar、Sample-Accurate Scheduling
- 每 Voice 效果链、效果器参数自动化命令
- Compressor / Reverb / Chorus / Convolution Reverb
- HRTF / Occlusion / Reverb Zones / 多 Listener
- 动态 DSP Graph
- Godot Editor 插件、自定义 Inspector、Preview
- Bank Compiler / 二进制资源格式
- 自定义 DSP 插件 ABI
- 网络音频同步
- 资源热重载

---

## 0.2.0 — Advanced Runtime

**目标**：达到可上线游戏所需的动态音频能力与流式资源。

### 当前进度（2026-12-23）

已完成（本地提交）：

- 运行时 Bus 效果器参数命令：`AudioCommand::SetBusEffectParam`、`EngineControl::set_bus_effect_param` / `set_master_effect_param`（固定 32 字节内联名称，音频线程不分配/释放堆字符串）。
- 新 DSP 效果器：`Compressor`（软拐点立体声联动压缩）、`Reverb`（Freeverb 风格 8 Comb + 4 Allpass 每声道）、`Chorus`（立体声调制延迟），全部支持运行时参数。
- Godot 便捷方法：`add_compressor_effect` / `add_reverb_effect` / `add_chorus_effect` / `set_bus_effect_param`，Demo 已使用并冒烟通过。
- 测试：workspace 由 48 增至 61 tests，全部通过。
- RTPC / Switch / State：`set_rtpc` / `set_switch` / `set_state` 命令与预分配参数槽位表；`RtpcBinding` 驱动 Voice 的 Gain/Pitch/Pan（平滑）；`ClipDefinition` 的 Switch/State 条件用于 Play 时 Clip 选择；Godot 对应 API 与 `AudioEvent` 属性；Demo 演示 RTPC。
- Send / Return 与 Snapshot：post-fader Send（预分配槽位、5ms 平滑、目标须先于源创建、Solo 传播）；Control 侧快照保存/恢复 Bus 音量/Mute/Solo 与 Send 增益（5ms 平滑）；Godot `set_bus_send` / `save_snapshot` / `apply_snapshot` / `remove_snapshot`；Demo Reverb Return Bus + Send。
- Streaming（MVP + Seek/异步加载/内存预算）：增量 `StreamDecoder`（重采样）+ `AssetSource::Streaming`；每个活跃 Streaming Voice 使用后台解码线程 + `rtrb` 环形缓冲 + 预取（2048 帧）/自动循环；控制侧预选 Streaming Clip，`StreamHandle` 经 garbage 队列停止/join 线程；Voice 支持插值/速率/RTPC/淡入淡出/欠载静音；`seek_voice` 重建从目标帧预填充的 StreamSession；`LoadMode`、异步加载 `AssetLoadHandle` + `poll_asset_load`、内存预算（`set_memory_budget`/`MemoryBudgetExceeded`）；Godot `AudioEvent.streaming`、`seek_voice` 与 Demo Music Streaming。
- Event 增强：Sequential / Shuffle 选择、Clip Loop Region、Event Cooldown、Switch/State/RTPC 驱动；Godot/AudioEvent/C ABI 同步。
- Sample-Accurate Scheduler：`schedule_event*`（绝对采样位置、Block 内精确帧启动）、`schedule_event_after*`、`schedule_event_quantized`（Grid/Beat 边界）。
- 每 Voice 效果链 + 尾音：`add_voice_effect`、`max_effects_per_voice`、`EffectChain::pop` 归还 garbage、`tail_frames` 驱动 Voice 尾音保持；Godot/C ABI 便捷方法。
- Snapshot 增强：跟踪并恢复通过 `set_bus_effect_param` 设置的效果器参数（`EffectParamState`）。
- C ABI 同步：效果器/参数/RTPC/State/Switch/Send/Snapshot/Streaming/Seek/异步加载/内存预算/调度/每 Voice 效果与头文件更新。
- 压力测试扩展：`stress-test --features` 覆盖 0.2 新功能，256/512 Voice 抽检 PASS，RSS +0.0 MB。
- 测试：workspace 增至 92 tests（Decoder 10、Assets 4、Engine 40、FFI 2 等），全部通过。

尚未覆盖（后续硬化）：10 分钟 Streaming 实时压测、Streaming 循环区域、异步 Future/回调风格 API、Layered/Multi-track/Blend Container、Steal 淡出细化、Bus Meter、带限重采样、RTPC 滤波器映射、动态 DSP Graph、交互式音乐（0.3）。

### 计划范围

1. **Streaming / 异步 Asset**
   - `LoadMode { DecompressOnLoad, Streaming }`
   - 后台解码线程 + 环形缓冲（Audio → Background → Audio）
   - 预读、Seek、循环点（loop start/end）、内存预算
   - Asset 状态查询、异步加载回调/Future

2. **音频参数与状态系统**
   - `RTPC`（全局/事件级参数，连续值驱动增益/音高/声像；滤波器映射待补）
   - `State` / `StateGroup`
   - `Switch` / `SwitchGroup`
   - 参数变化通过 Command 下发；音频线程按参数计算目标值并用 `SmoothedValue` 平滑

3. **Snapshot / Mixer 增强**
   - Snapshot：一组 Bus 音量/效果器/发送的预设，支持平滑过渡
   - Send / Return Bus（独立于父子关系）
   - Bus 删除 / 动态重建（离线或安全时刻）
   - Meter（每 Bus RMS/Peak，回传原子统计）
   - 每 Bus 音量/效果器参数的运行时命令（`SetEffectParam`）

4. **Event 增强**
   - Event Instance 与 Voice 解耦：Layered / Multi-track / Blend Container
   - Sequential / Shuffle 选择
   - 循环区域（loop region）
   - 随机化曲线、Cooldown、Steal 淡出
   - Trigger / Parameter 驱动切换 Clip

5. **调度**
   - Sample-Accurate Scheduler：`schedule_event(handle/event, sample_position)`
   - `AudioClock` 查询（粗粒度已有）
   - 节拍/量化基础

6. **DSP 扩展**
   - Compressor、Reverb（Freeverb/算法混响）、Chorus
   - 更好的重采样（带限/多相或 `rubato` 集成）
   - 每 Voice 效果链
   - Effect 尾音处理与重启

7. **稳定性与压力**
   - 将 `examples/stress-test` 扩展到 0.2 新功能（Streaming / RTPC / Snapshot / 动态效果器）
   - 真实设备 CPAL 冒烟与设备切换错误处理
   - 保持 Godot 导出验证通过（覆盖新增 Streaming / 资源打包场景）

### 0.2.0 验收标准

- [ ] Streaming 播放 10 分钟无明显断音，内存占用受预算控制（已完成预算/Seek/循环测试与短时压力抽检；10 分钟实时验收留作长时测试）
- [x] RTPC 实时驱动音量/音高/声像无 Click；Switch/State 切换正确选择 Clip
- [x] Streaming / RTPC / Snapshot 在压力测试下稳定（`--features`），512 Voice 基础混音基准不回退（3s 抽检 RTF 8.68× / Load 11.5%，RSS +0.0 MB）
- [x] Godot Demo 覆盖 Streaming、RTPC、Snapshot 演示
- [x] 所有公开 API 有 rustdoc（`cargo doc --workspace --no-deps` 通过），CHANGELOG 更新

---

## 0.3.0 — Spatial & Interactive Music

- 多 Listener（分屏/本地多人）
- Doppler 接入 Voice（速度估计）
- 距离曲线（Curve 资源）与自定义衰减曲线
- 2D 空间化与自定义 Pan 宽度
- Occlusion / Obstruction 接口（由游戏侧提供射线检测结果）
- Reverb Zones
- HRTF（可选 feature / 算法实现）
- 交互式音乐：段落、Beat/Bar、量化切换、Crossfade、Stinger
- 音乐时钟与游戏同步

**验收**：Godot Demo 展示移动声源 + 遮挡 + 音乐段落切换；无 Click；时间同步误差在可接受范围（目标 ≤ 1 Block）。

---

## 0.4.0 — Authoring Data

- 完善 Godot `AudioEvent` / `AudioBank` 资源字段与校验
- 定义 `CompiledBank` 二进制格式与版本号
- `AudioBank Compiler`：把编辑器资源编译为 Runtime 可直接加载的数据（离线工具 crate）
- Runtime 数据与 Authoring 数据分离（`EventDefinition` → `CompiledEvent`）
- 资源依赖图与增量构建

**验收**：Godot 中配置资源 → 导出/编译 → Runtime 无需解析编辑器对象即可加载；向后兼容策略明确。

---

## 0.5.0 — Godot Editor Plugin

- Audio Middleware 面板：Events / Buses / RTPC / States / Banks 浏览
- Event Inspector（选 Clip、权重、Bus、并发、空间、随机化可视化）
- Mixer / Bus 面板（音量、效果器链）
- Waveform Preview 与 Event Audition
- Runtime Profiler 面板：Active Voice、Peak、CPU、Memory、Underrun、Event History
- 资源校验与依赖查看

**验收**：开发者不离开 Godot 即可完成事件配置、试听与运行时诊断；Editor 插件通过冷启动/热重载测试。

---

## 1.0.0 — Production Ready

- API 稳定与 SemVer 承诺；C ABI 冻结与版本号
- 跨平台：Windows / macOS / Linux（x86_64 + arm64）CI 构建
- Godot 4.5+ 全平台导出验证（含 PCK 内音频）
- 性能基线：各平台 Voice 数、Block 大小、CPU 占用、内存
- 完整文档、示例、迁移指南、Release Notes
- 安全审计：FFI 边界、unsafe 块、实时安全不变量
- 发布流程（crates.io / GitHub Release / 预编译 Godot 库）

---

## 技术风险与缓解

| 风险 | 影响 | 缓解措施 |
| --- | --- | --- |
| Godot `_mix` 线程/生命周期与预期不一致 | 高 | 0.1 已用全局单 Playback + Renderer 归还槽位；实机验证回调生命周期、导出运行、场景切换 |
| 音频线程无意分配/释放 | 高 | 预分配所有缓冲；garbage 队列；代码审查 + 压测（可加分配计数器 feature） |
| 线性重采样音质 | 中 | 0.2 引入带限重采样；Asset 加载时统一采样率 |
| `Arc` 克隆与命令队列在高 Voice 数下的开销 | 中 | 0.2 基准测试；必要时做事件句柄化/对象池 |
| Lock-free 队列容量不足 | 中 | 可配置 `max_commands`；队列满返回明确错误并统计 `dropped_commands` |
| 跨平台动态库与 GDExtension API 差异 | 中 | `api-4-5` 固定；CI 各平台编译 + Godot 导出验证 |
| 范围膨胀（过早做 Wwise 全功能） | 中 | 严格遵守版本边界与「明确延后项」；MVP 优先可靠性 |

---

## 里程碑时间估算（单人参考）

原始计划为 8 周交付 0.1。当前开发已把 0.1 的核心功能、自动化测试、Godot/CPAL 实机冒烟、压力测试基线与 macOS 导出验证完成；剩余工作主要是人工听感确认与后续版本开发：

| 阶段 | 内容 | 参考时间 |
| --- | --- | --- |
| 0.1 收尾 | 人工听感确认、问题修复 | 1–2 天 |
| 0.2 | Streaming / RTPC / State / Switch / Snapshot / Scheduler | 6–10 周 |
| 0.3 | 高级空间 + 交互式音乐 | 4–8 周 |
| 0.4 | Bank 编译与 Authoring 数据 | 4–6 周 |
| 0.5 | Godot Editor 插件 | 4–8 周 |
| 1.0 | 稳定化、跨平台 CI、发布 | 4–6 周 |

> 以上为业余/兼职开发估算，实际取决于验收反馈与范围调整。

---

## 不做什么（Non-goals）

- 不做 DAW / 音乐制作工具。
- 不做全功能节点式 DSP 编辑器（至少 1.0 前）。
- 不追求逐样本级复刻 Wwise/FMOD 的工程格式与全部特性。
- 不将 Godot 作为 Runtime 的硬依赖。
- 不做音频网络同步与在线协作。
