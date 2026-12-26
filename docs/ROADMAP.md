# Kokoro 路线图

版本号用于安排交付顺序，发布记录见 [CHANGELOG](../CHANGELOG.md)。[中间件设计](MIDDLEWARE.md) 标出当前实现和后续协议，[进度记录](PROGRESS.md) 保留早期阶段的验证结果。当前工作树已经实现部分后续版本的基础能力，仍按下列验收条件决定何时发布。

| 目标 | 核心交付 | 当前进展 |
| --- | --- | --- |
| 0.1 | 独立核心、Godot、CPAL、C、离线渲染 | 已发布（2026-12-23）；人工听感待确认 |
| 0.2 | Streaming、RTPC、Switch/State、Send、Snapshot、Scheduler、Voice DSP | 已发布（2026-12-25，`0.2.0`）；10 分钟实时流式验收见 `TESTING.md` |
| 0.2.1 | 调度、静音、背压、重载和可观测性修复 | 已发布（2026-12-25） |
| 0.3 | Audio Object、Event Instance、参数作用域、Audio Logic | 已发布（2026-12-25，`0.3.0`）：对象、实例、参数作用域、带版本低频策略 `tick_logic`、跨宿主实例状态/拒绝原因查询、离线驱动与密集更新/集中预约基准（见 `BENCHMARKS.md`）；验收项覆盖见 `TESTING.md` |
| 0.4 | Voice 管理、虚拟化、流式预算 | 已实现阶段 1–6 及完整 0.4 协议：PCM/流式/有限音虚拟化、每事件策略与恢复时钟、路由预估、保留额度、Max Within Radius、效果驻留预算、Rust/C/Godot 接口；600 秒长测与性能验收见 `TESTING.md` / `BENCHMARKS.md` |
| 0.5 | 动态混音、路由与 DSP 自动化 | 用户音量、混音层、拓扑排序、电平与部分平滑已接入 |
| 0.6 | 高级空间音频 | 距离参考点已独立；多监听和遮挡待做 |
| 0.7 | 音乐与容器 | 固定网格可用；多轨、节拍映射待做 |
| 0.8 | Authoring、Bank 编译与热更新 | 运行时版本发布已有；离线编译待做 |
| 0.9 | Godot 编辑器（适配层在独立仓库）、Profiler | 基础指标可查询；编辑器待做 |
| 1.0 | 稳定 API、平台验证、发布 | 待做 |

## 0.1–0.2：保留的兼容基线

- Rust Runtime 独立于宿主。CPAL、Godot、离线和 C 共用同一 Renderer。保留 `create_engine`、`play_event*`、`VoiceHandle` 和既有 C 结构布局。
- WAV/OGG/FLAC、线性重采样、随机/顺序/Shuffle 选片、并发和冷却、内存与流式循环区域、流式 Seek、异步素材加载、效果链与尾音为回归范围。
- 历史性能见 [BENCHMARKS](BENCHMARKS.md)。离线十分钟只验证对应音频时长的计算；设备连续播放、数据供给和听感需单独测量。

## 0.2.1：先固定可观察行为

| 问题 | 交付条件 |
| --- | --- |
| 预约抢占、提前发 Started | 到点才做并发和抢占；取消不打断旧循环；不同块长输出一致；四种迟到策略均能验证 |
| Mute/Solo 冻结 Delay，Send 依赖 ID 顺序 | 门控放在效果之后，静音期间继续推进；先建源再建返回也能路由，环路被拒绝 |
| 连续更新挤满 Stop、宿主吞掉错误 | 同 FIFO 保留生命周期容量、合并姿态、宿主报告错误；满载后可重试 |
| 同路径内容变化未更新、坏 Clip 部分生效 | 显式新版本，批量发布素材和定义。失败保留原版本，存量声音不中断 |
| 统计读取触发回收、通知溢出 | 按完整块发布统计，显式维护；保留 Rust 票据能查终态，设备错误可计数 |

验收入口：[middleware.rs](../crates/kokoro-engine/tests/middleware.rs)、[realtime.rs](../crates/kokoro-engine/tests/realtime.rs)、[streaming.rs](../crates/kokoro-engine/tests/streaming.rs)、C 头文件程序与独立仓库 `kokoro-godot` 的 Demo。发布前按 [TESTING](TESTING.md) 重跑平台检查。

## 0.3：游戏对象、实例与 Audio Logic

1. 游戏通过对象表达所有权，发声点提供空间位置，实例代表一次触发，Voice 负责音源时间线。先保持一对一，保留直接播放的兼容路径。
2. 选片、局部参数编译、注册与混音目标计算留在控制侧。Renderer 执行有时间约束的决策并独占播放游标。共享流线程处理预读和 I/O。
3. 引入可由宿主或离线驱动的低频策略更新，传递带版本的计划，过期计划不能复活已停止的实例。若游戏线程实测超预算，再增加专用线程。补齐跨宿主的可靠状态查询和拒绝原因。

**验收**：同一事件的两个角色并发播放，Switch 不串扰，RTPC 清除后按层回落。覆盖对象销毁、同帧命令、通知丢失、策略暂停与恢复。记录密集对象更新和集中预约的 p99 及命令积压。

2026-12-25 验收记录：上述场景由 `kokoro-engine/tests/middleware.rs`、`realtime.rs` 与 `kokoro-backend` 离线驱动测试覆盖（含 RTPC 分层回落、通知溢出下实例状态一致、暂停实例跨 `tick_logic` 保持状态并可恢复、离线 `tick_logic` 驱动）；密集对象更新与集中预约基准见 [BENCHMARKS.md](BENCHMARKS.md)「0.3 Audio Logic 基准」。

## 0.4：Voice 管理与虚拟化

详见 [分阶段方案](VOICE_MANAGEMENT.md)。逻辑实例数、真实渲染槽、流会话和常驻效果内存分别计费。保持默认抢占行为，新模式显式启用。

1. `L=2,R=1` 的内存 PCM 短音替代、自动恢复与虚拟期间 Stop 已由 `virtualization.rs` 覆盖；Renderer 按 `R` 真实槽 + 完整 `L` 虚拟槽分区，满载时也能让出真实槽。
2. 已完成估算增益（含 Bus/用户音量/混音层/Mute/Solo/Send 路径）、迟滞与交接淡化、优先级/可听性/持槽稳定排序、每事件 `ContinueToPlay/Kill/Virtualize/KillIfFiniteElseVirtual`、`Restart/Resume/PlayFromElapsedTime` 虚拟时钟与 `max_virtual_ms`、组上限/`reserved_real` 和 Max Within Radius 空间分桶与工作预算；`tests/voice_policy.rs` 与 `tests/virtualization.rs` 覆盖。
3. 共享 worker 已增加聚合解码帧率预算和 2048 帧预读；`stress-test --mode stream` 会话预算验收通过，`--mode virtual` 在 2026-12-26 macOS arm64 / Apple M5 Pro 上完成 600 秒实时长测（100 周期降级/恢复/Seek/Stop，欠载 0、峰值会话 8、恢复平均 159.48 ms / 最大 213.96 ms、回调分配 0）；`L=1024,R=128` 抽检消除恢复候选排序分配并达到 128 会话峰值。
4. 宿主接口已补齐：Rust 配置/诊断/显式虚拟化控制、C 版本化结构/函数/事件策略、独立仓库 Godot Manager 导出属性/统计/演示键位与冒烟覆盖；`managed` 基准覆盖 L=1024,R=128 动态移动与批量恢复（p99 810.3 µs、超时率 0.533%、RSS +0.8 MB）。效果器支持 `resident_bytes` 预算与交接重置声明；事件策略/虚拟时间/路由预估在 `voice_policy.rs` 与 `streaming.rs` 回归。

**验收**：任意帧不超额，恢复沿用身份且不重复触发冷却，过期回复只回收。欠载、恢复延迟、峰值会话、PCM 环负载、实际读帧、DSP 调用量、RSS 及回调分配均已记录在 [TESTING.md](TESTING.md) 与 [BENCHMARKS.md](BENCHMARKS.md)。

## 0.5：动态混音与 DSP

已区分玩家设置、场景快照和稀疏混音层。后续增加 Send 与效果参数的分层规则、独立包络、优先级冲突处理、旁路与尾音策略；将路由图变更编译成可在块边界替换的计划，评估延迟补偿和带限重采样。

**验收**：水下、战斗、对话按任意顺序叠加撤销，玩家设置始终保留。用脉冲、扫频与分块对比验证自动化、静音、Solo、路由和尾音。高频更新不产生非有限采样。

## 0.6：高级空间音频

在摄像机声像与玩家距离分离的基础上，增加多 Listener 合成规则、速度与 Doppler、衰减曲线、遮挡、混响区域及可选 HRTF。射线检测由宿主提供；运行时只消费带时间戳的结果。

**验收**：第三人称转镜头、分屏、瞬移、遮挡变化和区域边界均有可重复的距离、声像与平滑测试。

## 0.7：音乐与容器

建立实例到多个子 Voice 的所有权关系，定义 Layer、Blend、段落、Stinger、Tempo Map、Beat/Bar 量化、跨轨同步与交叉淡化。为同步启动组预留预算，明确单轨未就绪时整组延后或取消的策略。

**验收**：离线不同块长下，已就绪轨道从相同采样帧开始；跨拍改速不累积取整误差；停止父实例后预约子轨不能起播。

## 0.8：制作数据与 Bank

详见 [Authoring 规划](AUTHORING.md)。宿主无关的源项目（Authoring Source）→ 校验及依赖图 → 版本化 `CompiledBank` → 不可变定义与素材 → 运行时注册状态。Godot `.tres` 仅用于导入和导出。离线检查重复名称、引用、并行数组、循环范围、模式冲突、预算和路由环；支持增量构建、明确删除规则和版本迁移。

**验收**：无 Godot 环境也能加载编译产物。损坏、过期或超预算的 Bank 回滚；旧实例可完成，新触发使用新定义；资源和路由共同提交。

## 0.9–1.0：工具与交付

- 0.9：事件与混音编辑、试听、依赖检查和 Profiler；能按对象追到实例、Voice、路由、拒播原因、欠载与预算。诊断消费者停顿不能阻塞音频。阶段划分与仓库归属见 [Authoring 规划](AUTHORING.md)。
- 1.0：冻结版本化 C ABI，提供 Rust/Godot 迁移指南、跨平台 CI、导出包验证及性能基线。检查设备断开、关停次序、FFI 安全和长时运行，发布前人工听感确认。

不规划 DAW、完整第三方工程格式兼容、在线协作或网络音频同步。版本推进以可重复的验收结果为依据。
