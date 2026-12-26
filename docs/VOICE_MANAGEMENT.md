# Voice 管理与虚拟通道设计

**状态：0.4 分阶段实现中。** 当前可通过 `create_engine_with_voice_management` 显式启用 PCM 循环虚拟化、抢占后恢复、虚拟停止、增益阈值迟滞、优先级与增益排序及组真实槽上限；恢复时带 5 ms 淡入。默认 `create_engine` 保持原行为。流式 Voice 目前不参与虚拟化，流会话释放与按同一逻辑句柄重开尚未实现；流 worker 已有预读与聚合解码帧率预算。本文中未标为已实现的双池协议仍是设计目标，既有 API 见 [中间件设计](MIDDLEWARE.md)、[架构](ARCHITECTURE.md) 和 [API](API.md)。术语定义见 [游戏音频术语表](GLOSSARY.md)。

## 1. 要解决的场景

玩家走近瀑布，听到循环水声。战斗开始，重要音效占满渲染预算；战斗结束后，水声应自动恢复。整个过程中游戏只调用一次 `play_event`，始终用同一个 `VoiceHandle` 调音量、移动声源或停止播放。玩家在战斗期间关掉水闸，之后就不能再听到这条水声。

当前 `max_voices` 限制同时渲染的槽数，另有等量待启动槽。池满时按优先级拒播或永久抢占；距离衰减到零仍会读音源、执行效果并送入 Bus。预约不会提前抢占，但 Streaming 在接纳前就会申请会话。目标是让已经起播的声音也能让出资源并按策略恢复。

首个可合并目标：用内存 PCM、一个低优先级循环音、一个高优先级短音和一个真实槽，完成上述场景和逐样本验证。先保留一个 Event 实例对应一个逻辑 Voice；多层容器、HRTF、游戏世界空间索引和通用 DSP 状态序列化另行设计。

## 2. 接口与兼容性

默认关闭虚拟化，现有 `create_engine(config)`、`with_max_voices(n)`、C 创建函数和 Godot 场景保持原有语义，现有抢占、调度与通知测试继续通过。新模式由引擎创建时显式启用；不在运行中调整池容量。以下是接口草案：

```rust
// 示意，非当前可编译 API。R 只取自 EngineConfig.max_voices。
let config = EngineConfig::new(audio).with_max_voices(128);
let (control, renderer) = create_engine_with_voice_management(config, VoiceManagementConfig {
    max_logical_voices: 1024,
    max_streaming_voices: 16,
    virtualize_db: -60.0,
    realize_db: -54.0,
    virtualize_fade_ms: 30.0,
    realize_fade_ms: 30.0,
    evaluation_interval_ms: 20.0,
    ..Default::default()
})?;
```

这些数值供首轮压测使用。配置校验：`1 ≤ R ≤ L`，`0 ≤ S ≤ R`；所有浮点值有限，进入阈值低于恢复阈值，淡化时长非负，评估周期转换后至少一帧。容量乘加和毫秒转帧在控制侧检查溢出。`S=0` 禁用流式播放，注册含流式 Clip 的事件时明确报错。

| 预算 | 计入内容 | 满时处理 |
| --- | --- | --- |
| `L` 逻辑实例 | 所有已接纳且未终止的播放，包括预约、暂停、虚拟、等待恢复和尾音 | 优先执行事件级显式替换；否则拒绝新请求并报告 `LogicalCapacity`，不能靠虚拟化腾出逻辑槽 |
| `R` 真实槽 | 持有渲染槽的所有实例，含淡出、淡入、尾音以及暂停但保留槽的播放 | 按第 5 节排序；等待交接、转虚拟、终止或拒绝。任意一帧都不得超限 |
| `S` 流式会话 | 开流中、预读、在用、暂停保留、Seek 替换中和等待关闭的会话 | 等待额度，旧会话完成关闭后才返还额度。每个会话独立计费，禁止临时突破上限 |

`Event.concurrency.max_instances` 仍限制同一 `EventId` 的**逻辑实例**，包含 Virtual。`Reject` 和 `StealOldest` 保留原含义。需要“十条河流都存活、最多听两条”时，事件上限允许十条，并将 Voice 组真实上限设为二。Bus 只负责信号路由。

**接纳顺序**：预约只占 L 中的等待名额，不消耗事件并发或冷却。L 满时拒绝预约，禁止提前替换旧实例。到点按 `LatePolicy`、素材、冷却、并发、组和预算检查，确定真实或直接虚拟起播是否可行，再一次性提交。`StealOldest` 只在此处终止旧实例。未通过检查发 `Rejected`，提前取消发 `Cancelled`；两者都不计入 `total_plays`。初次接纳后只允许恢复、结束或永久抢占。

## 3. 数据归属与实施位置

低频的候选选择由 Audio Logic 执行，Renderer 独占采样游标、槽位交接和硬预算复核。逻辑计划只描述哪些句柄应当发声，不持有第二份可写游标。先在 `kokoro-engine` 内实现。所有回调侧池、索引、计数和过渡缓冲在建引擎时分配。

```text
EngineControl → 对象、实例、选片 → FIFO 命令 ──────────────┐
Audio Logic ← 只读状态快照 → 候选计划（版本、生效帧、代次） ─┤
                                                         ▼
EngineRenderer → 逻辑池 L → 校验、交接及精确时钟 → 真实池 R → Mixer
                   │                            ▲
                   └─ 流请求 → StreamManager ────┘ 就绪 / 失败 / 关闭确认
```

| 修改位置（现有文件） | 实施职责 |
| --- | --- |
| [config.rs](../crates/kokoro-engine/src/config.rs)、[event.rs](../crates/kokoro-engine/src/event.rs) | 引擎预算、分组定义、事件策略及校验；控制侧把组名解析为固定索引 |
| [control.rs](../crates/kokoro-engine/src/control.rs)、[command.rs](../crates/kokoro-engine/src/command.rs) | 保留提交时选片、失败不推进序列/RNG、稳定 EventId；新模式的 Play 携带选定音源描述，开流延迟至预算决策之后 |
| [logic.rs](../crates/kokoro-engine/src/logic.rs) 与 [renderer.rs](../crates/kokoro-engine/src/renderer.rs) | 已分开接纳判断、到期项收集和破坏性提交。后续把估值、组和空间排序移到回调外；实时端只做有界校验与提交 |
| [voice.rs](../crates/kokoro-engine/src/voice.rs)、[source.rs](../crates/kokoro-engine/src/source.rs) | 分离逻辑时间线和音源采样；真实和虚拟路径共享速率、循环、EOF 规则，虚拟路径不取 PCM |
| [kokoro-mixer](../crates/kokoro-mixer/src/lib.rs)、[kokoro-spatial](../crates/kokoro-spatial/src/lib.rs) | 先于 Voice 渲染提供只读路由增益与距离估计；复用现有 Solo、Mute 和 Send 语义 |
| [stream.rs](../crates/kokoro-engine/src/stream.rs)、[共享统计](../crates/kokoro-engine/src/shared.rs) | 资源请求、代次、取消、回收确认、可观测性。文件操作和线程管理留在音频回调外 |

**逻辑槽**持有 handle、事件与选定 Clip 引用、一次性随机结果、优先级、路由、位置绑定、时间线、RTPC 平滑、策略、状态、流请求代次及可选真实槽索引。**真实槽**持有 owner handle、插值缓存、流消费者和渲染过渡包络。两者一一绑定，释放真实槽时清空 owner 和采样历史，不复用逻辑 handle。游标只有一份权威值，避免恢复时重复推进。

**效果器驻留**：`Box<dyn AudioEffect>` 无通用重建能力。首版保留已准备的链，虚拟期间停止处理；`Draining` 保留真实槽。按常驻字节和实例数分别限额，Virtual 或 Scheduled 追加效果也要计费。只有声明支持有界重置的效果才能在交接时 `reset()`；大型延迟线用有效历史长度失效，昂贵重建在后台准备。未知成本或必须连续运行的链使用 `ContinueToPlay` 并预留额度。恢复不保证重建历史混响。

## 4. 声音策略与状态转换

### 4.1 事件策略

分开配置 `below_threshold`（可听性不足）、`over_limit`（真实预算或组额度不足）和 `on_realize`（恢复位置）。`PlayOptions` 第一版只沿用现有优先级、位置等覆盖项。事件未指定策略时，建议短音效终止、循环音虚拟化；有序长音效由设计师显式配置。

| 决策 | 语义 |
| --- | --- |
| `ContinueToPlay` | 仅用于低于阈值，仍参与预算竞争。需要严格同步的音乐用保留名额，不能绕过硬上限 |
| `Kill` | 新请求无资格时拒绝，已接纳实例永久终止；短促脚步、枪声不在稍后补播 |
| `Virtualize` | 允许直接虚拟起播或降级，保留 handle；必须指定恢复策略 |
| `KillIfFiniteElseVirtual` | `LoopMode::Once` 走 Kill，`LoopMode::Loop` 走 Virtualize；两类决策的建议默认值 |

| `on_realize` | 虚拟期间的源时间 | 10 秒处虚拟，20 秒后恢复（原速、未暂停） | 适用 |
| --- | --- | --- | --- |
| `Restart` | 不推进，重新绑定时回到素材起点，保留选片与随机值 | 0 秒 | 无明显序列的雨声、风声 |
| `Resume` | 保存解绑时的分数游标 | 10 秒 | 允许暂停的机械循环 |
| `PlayFromElapsedTime` | 随引擎采样时钟推进，处理 Pitch、Loop Region、自然结束 | 30 秒，若已过 EOF 则永不恢复 | 有时间序列的内存音频、长音效 |

循环音默认 `Restart`；显式允许虚拟化的有限音默认 `PlayFromElapsedTime`。有限音使用 `Restart/Resume` 必须提供有限且正的 `max_virtual_ms`，超时终止，避免永久排队。循环音由宿主负责停止；`unregister_event` 不停止存量实例。恢复不重新选片、不重掷随机值、不触发冷却、不增加 `total_plays`。

### 4.2 状态机

`paused` 为独立标记。表中“持槽”指占用真实预算。只有 `Playing`、`Virtualizing`、`Stopping` 和 `Draining` 持槽。`Realizing` 表示正在等待资源；资源齐备后绑定槽并进入 `Playing`，淡入在 `Playing` 内执行。

| 状态 | 进入与退出条件 |
| --- | --- |
| `Scheduled` | 等待目标采样帧或预读，只占逻辑名额和可选流许可。到点进入 `Pending`，提前停止发 `Cancelled` |
| `Pending` | 本次决策的瞬时状态。不可用音源先拒绝；根据规则进入 `Playing`、`Virtual`、`Realizing` 或终止 |
| `Playing` | 正常渲染。失去资格且允许虚拟化 → `Virtualizing`；Stop → `Stopping`；源 EOF → `Draining` 或结束 |
| `Virtualizing` | 以独立包络淡出，完成后解绑 → `Virtual`。淡出中重新获选则从当前增益反向淡入，保留读取器；Stop 优先，EOF 不可复活 |
| `Virtual` | 保留必要时间与业务状态，不读 PCM、不跑 Voice DSP、不向 Mixer 写入。重新获选 → `Realizing`；Stop、EOF 或超时 → 结束 |
| `Realizing` | 保持虚拟时间规则，等待真实槽及可选流就绪。就绪时再次验证资格；失去资格 → `Virtual` 并取消旧请求；过期结果只回收 |
| `Stopping` | 按输出帧推进停止淡出，欠载继续计时；完成后排尾或结束，不再参与恢复 |
| `Draining` | 只给效果链输入零，消耗精确尾长。允许按已有契约追加效果延长尾音；不再读取源或参与恢复 |
| `Finished` | 瞬时终态：撤销待处理请求，解绑，回收引用和效果，发出唯一终止结果，释放逻辑槽 |

- **Stop**：`stop_immediately` 和零时长 Stop 对任何状态立即生效。未输出首帧（含恰好位于 Block 边界）、已暂停或未持槽的实例直接结束。`stop_all` 遍历逻辑池；Stop 后任何迟到的 Ready、Resume 均不能复活实例。
- **Pause**：冻结游标、虚拟超时、淡化和尾音；暂停前持槽则保留槽并停放流生产者，未持槽则暂停申请。预约时间按绝对时钟判断，恢复后遵守原 `LatePolicy`。长期暂停可另设资源释放策略，首版不自动降级。
- **热重载与移动**：同名替换共享原事件 ID 与冷却历史，存量实例继续使用旧定义。Emitter 销毁后绑定转为最后位置，未定位过则取移除时的 Listener 位置；虚拟实例也要更新。

## 5. 选择真实 Voice 的算法

### 5.1 每个 Block 的顺序

1. 沿用有界命令消费和回收余量检查。按 FIFO 处理命令；先验证事件、Clip、空素材、冷却与逻辑容量，再提交任何不可逆抢占。先应用 Stop/Seek 等已消费命令的结果，再核对后台回复，避免迟到消息复活播放。
2. 以音频帧为单位，把 `[block_start, block_end)` 按预约起点、评估时刻、源或尾音结束点与过渡结束点切成非空子段。同帧先处理结束/取消，再处理起播和恢复。`at_sample == block_end` 留给下一块。时间点数量受 `L`、帧数和预分配工作区约束，禁止为每个时间点分配集合。
3. Audio Logic 在回调外按固定音频帧周期或脏组重评，发布有版本的排序列表和候补。当前块无新计划时沿用上一份有效选择；只在候补中进行有界复核。每块配置最大恢复和降级次数，超额推迟并计数。全量逐帧排序只作为离线参考。
4. 先扣除暂停保留、停止、排尾的真实槽。交接中的旧实例仍可重新获选，实际槽要等它解绑才能复用。沿用现有分段混音、写回对应区间与整块电平合并。每个逻辑实例在该子段只推进一次。

首版用逐帧调度作为参考，只有确认区间内无状态变化时才批量推进。当前 `render_voice` 只返回是否结束，拆分时须暴露准确的结束偏移。例如 B 在一个 257 帧 Block 的前 64 帧结束，零过渡且 A 仍可听时，A 应从偏移 64 开始恢复，不能等到下一个 Block。

### 5.2 可听性、排序与预算

用 `base_gain × 用户音量 × RTPC Gain × 空间距离增益 × 路由增益` 估算线性增益，`20 log10(gain)` 转 dB，零按负无穷处理。使用当前与目标的较大值覆盖尚未完成的平滑。**不把虚拟化淡出或恢复淡入包络乘回评分**，否则降到零后永远无法恢复。起播淡入也按目标值估计。距离判断独立于音量判断；超出有效 `max_distance` 视为不可听。

按混音处理顺序的逆序，从 Master 向上游计算路径增益。每条 Bus 的自身系数为基础推子 × 混音层 × 玩家设置，乘以 `父路径 + Σ(send 增益 × 目标路径)`；Master 只取自身系数。静音或被 Solo 排除的节点路径为零。有效的 post-fader Send 可以绕过静音父 Bus。上式的用户音量指 Voice 倍率，Bus 玩家设置只乘一次。读取平滑值不调用 `next()`。自定义增益、旁链、计量和严格同步源可跳过阈值规则。

- 初次评估与已有真实播放：`≤ -60 dB` 可降级。已虚拟：`≥ -54 dB` 且距离回到范围内才允许恢复。中间区域保持原状态。阈值为示例，可配置；预算交接过程中用独立淡化包络。
- 先处理明确保留名额，再按 **优先级降序 → 预计可听性降序 → 已持槽优先 → handle 升序** 确定稳定顺序。使用预分配索引和原地排序，固定比较规则，浮点输入须校验。兼容模式继续采用原有的同优先级抢占最老规则。
- 按顺序检查组、局部、全局和流式额度；候选必须满足全部硬限制。保留额度从 R 内划分，总和不得超过 R。组保留不足时可借给可虚拟化的实例；要求采样同步的专用名额不可外借。落选者按 `over_limit` 处理，**真实预算降级不能触发 `StealOldest` 这样的逻辑终止规则**。
- 交接期间旧 Voice 仍计入 R。普通候选等待淡出完成再绑定；不可延迟的短音效按策略拒绝或使用预留槽，禁止迟到补播。需要精确起播的流必须在截止时间前预读并取得保留额度，否则报告 `MissedStart`。首版零淡化允许同一采样点直接交接。

### 5.3 分组与 Max Within Radius

先做单组 `max_real` 和可选 `reserved_real`，再扩展多组。局部规则按同组声源的世界坐标及半径计算，半径边界计入。按上述稳定排序贪心接纳；加入候选后，它和受影响的每个已选邻居，在自身半径内的同组数量（含自身）均不得超过 `max_count`。例如 A–B、B–C 相邻，A–C 不相邻，限制 2 时不能让 B 同时听到三条同组源。无位置的声音只走组上限。

原型用小规模全对比较作为正确性参考。生产路径使用预分配的空间分桶和有界邻居检查；密集桶预算耗尽时保持旧决策、推迟未检查的候选并累计诊断，不能越过硬上限。大世界静态对象在宿主侧先做空间筛选，避免无界创建逻辑实例。

## 6. 时间、Streaming 与实时安全

### 6.1 时间线只有一个推进者

内存音源统一使用引擎采样率下的 `f64` 分数游标。对每个有效输出帧，按现有顺序取当前 Pitch、推进源位置、再推进平滑；`rate = clamp(base_pitch × pitch_factor × rtpc_pitch, 0.01, 16)`。虚拟 `PlayFromElapsedTime` 也要积分这一速率。平滑结束后的恒速区间可批量推进 `frames × rate`，变化区间先用逐帧参考实现。`Restart/Resume` 只冻结源位置，仍接受参数和位置更新。

首次从素材起点播放，越过半开循环区间 `[start, end)` 时按 `start + (cursor - start) mod (end - start)` 回绕，保留小数部分；非循环源到达总帧数立即结束。虚拟期间不生成新的 DSP 尾音。逻辑起播（含直接进入 Virtual）只记录一次冷却；恢复时按当前参数重建空间增益，独立淡入，禁止重复执行事件起播逻辑。

### 6.2 流式资源交接

当前 [实例提交](../crates/kokoro-engine/src/control/objects.rs) 支持异步预填充；兼容入口和 Seek 同步等待。[共享流管理器](../crates/kokoro-engine/src/stream.rs) 已有许可、缓冲水位调度和取消，定位仍从头跳帧。以下为虚拟恢复新增的内部协议，不能复用可能丢消息的宿主通知队列。

1. Renderer 为每次准备生成 `(VoiceHandle, generation, target_frame)`，提交请求时占用 S 中一个许可。请求携带选定源引用与循环信息。队列满则保留待发意图，下一周期重试，不在音频线程释放最后一个引用。
2. 后台负责打开、定位、预读和关闭，返回带原标识的 `Ready / Failed / Closed`。就绪只表示可以绑定；等待期间不占 R。后台回复队列满时保留结果并支持关停，禁止丢失资源所有权或等待读取端退出。
3. 绑定前复核 handle、代次、状态、目标位置和预算。Stop、Seek、再次降级使旧请求失效；过期 Ready 进入回收队列，不能覆盖新会话。关闭确认后归还 S，按许可 ID 去重。`S=1` 的 Seek 必须先关旧流再开新流。虚拟状态的 Seek 只记录新的目标位置，使旧回复失效；下一次恢复优先采用显式定位。
4. 先支持整段循环的 `Restart/Resume`。`PlayFromElapsedTime` 仅在具备可靠目标帧定位和长度信息后开放：按预计绑定帧预读、就绪时校正游标，超出预读窗口则重新准备。未支持的组合在注册时明确返回错误。严格同步音乐先使用 `ContinueToPlay` 和保留额度。
5. 初始失败或不可恢复的解码错误报告 `StreamFailed` 并终止一次；资源暂缺只等待或按截止策略结束。虚拟化结束时停止流 I/O 并归还会话。宿主不轮询通知时也能推进内部协议；销毁时先停止回调，再在非音频线程取消、排空和 join。

### 6.3 容量推导和失败路径

当前 `garbage_capacity()` 覆盖等待池和真实池。改为 L 个逻辑槽时，以 `E=max_effects_per_voice` 计，全部终止至少考虑 `L × (2 + E)` 个定义、实例上下文与效果对象，另计 S 个流消费者、在途请求、计划和快照。按每种命令或回复的最大移交量，为一次批量停止和后续自然结束分别预留空间。不能只按 R 估算。

每次接纳或消费携带所有权的命令/回复前检查剩余回收额度。额度不足时延迟接纳，继续已有音频和必要的终止处理。状态转换、预读请求、关闭确认都要有每 Block 上限。禁止在回调里分配、释放最后引用、开流、锁等待、打印日志或调用 Godot。容量公式必须有溢出校验、极小容量测试和停止维护时的分配检测，参见 [实时安全清单](TESTING.md)。

## 7. 统计与宿主迁移

- `active_voices` 继续统计逻辑存活数。新增互斥分类 `real_voices`（持槽）、`virtual_voices`（Virtual 与 Realizing）、`scheduled_voices`（尚未到点）；`Pending` 和 `Finished` 在发布统计前结算。`paused`、`draining`、`preparing_streams` 为交叉诊断，不能重复相加。按同一 Block 结束时的状态验证：

  ```text
  active = real + virtual + scheduled ≤ L
  real ≤ R；打开中 + 在用 + 正在关闭的流会话 ≤ S
  total_plays = completed_voices + stolen_voices + active_voices - scheduled_voices
  ```

- `Started` 表示通过接纳，等待时只发 `Scheduled`，撤销发 `Cancelled`，检查失败发 `Rejected`。直接虚拟起播还会发 `Virtualized`。真实槽交接只发 `Virtualized / Realized`，附原因和采样位置；撤销尚未完成的淡出不发转换对。永久抢占发 `Stolen`，其他正常终止发 `Finished`。溢出时通过计数与实例状态恢复观察，不能依赖通知完成内部回收。
- Rust 先实现独立配置入口与诊断快照；C 采用独立、带版本和长度的新配置/统计结构及查询函数，不改变现有 `KokoroEngineConfig`、`KokoroStats`、`KokoroVoiceEvent` 的布局和枚举值；Godot 在 Manager 暴露创建参数，在 `AudioEvent` 暴露策略，扩展 `stats()` 与调试界面。CPAL 和离线输出仍调用相同 Renderer。

## 8. 实施与验收清单

下列为拟新增测试。以 `cargo test -p kokoro-engine --locked` 为每个阶段的入口，先验证公开控制接口、PCM 与通知，再检查内部预算。新增文件建议为 `tests/virtualization.rs` 和 `tests/virtual_streaming.rs`，分配检测扩展现有 `tests/realtime.rs`。

| 阶段 | 实施范围 | 必须通过的验收 |
| --- | --- | --- |
| 1. 拆分与兼容 | Rust opt-in PCM 基础池与逻辑容量；默认关闭，恢复暂定 Restart | `cargo test --workspace --locked` 全通过。`L=2,R=1`，零过渡，低优先级循环 → 高优先级短音 → 原循环恢复；不同块长逐样本一致，handle 不变，`total_plays=2`、`stolen=0`。虚拟中 Stop 后永不恢复。实现与现有渲染器的分池索引耦合，尚未提取独立管理模块 |
| 2. 可听性与时钟 | PCM 虚拟推进、迟滞、淡化、精确调度、路由预估 | 48 kHz、禁用过渡，A 在 4800 帧处让槽 2400 帧，恢复首帧分别取 `0 / 4800 / 7200`；令牌不足不越限。再测 0.5×、2×、RTPC ramp、循环跨界、虚拟 EOF、暂停、边界取消、淡出反转、静音父 Bus 仍有 Send。比较 1/64/257 帧分块 |
| 3. 预算与组 | 优先级、保留额度、组上限、逻辑并发 | 同优先级结果可重复；预定未来声音不提前抢占；`max_instances=1` 的虚拟循环在同名热重载后仍拒绝重复播放。`R=1` 有淡出时，任意帧都至多一个 owner |
| 4. Streaming | 模拟后台先测乱序回复，再接真实文件和内存源 | 初始虚拟时没有 Decoder；`S=1` 下反复 Seek、Stop、降级、旧 Ready 迟到，最终许可全部返还。填满请求/回复/回收队列及停止轮询通知，音频仍推进、分配计数为零。另跑 10 分钟实时流式往返，记录欠载和恢复延迟 |
| 5. 半径限制 | 同组邻域计算、空间分桶、工作量上限 | 验证 A–B–C、重叠簇、半径边界、移动重评、密集桶溢出；预算充足时与全对参考算法一致 |
| 6. 宿主与性能 | Rust/C/Godot 配置、诊断、Demo、文档、CI | 旧 C 程序与新接口测试均通过；Godot 4.8 Dummy/WASAPI 演示离开范围、返回、热重载及虚拟中停止。复跑原 36 组矩阵，新增 `L=1024,R=128` 动态移动与批量恢复，记录 p99、超时率、实际读帧数、DSP 调用量、RSS 与流会话峰值 |

每阶段保留关闭新模式的回退路径。最终门槛：无资源超额、重复终止、过期回复绑定或回调分配；沿用 [基准](BENCHMARKS.md) 的超时率门槛（≤ 1%）。比较性能时用相同素材和处理链，区分连续 PCM 快速路径、空间化、Streaming 和每 Voice DSP。

## 9. 参考资料

页码为书内印刷页码，可在本地 `D:\docs\game-audio` 的 *Game Audio Programming: Principles and Practices* 系列中查阅。本文中的配置值、线程分工和回收策略是 Kokoro 的提案。

| 卷、章节 | 对本设计的影响 |
| --- | --- |
| 1，Guy Somberg，Ch.2 *Sound Engine State Machine*，§2.5、§2.7，pp.18–22、29 | 虚拟化、可撤销淡出、恢复时保留随机参数 |
| 2，Nic Taylor，Ch.9 *Understanding Wwise Virtual Voices*，pp.147–156 | 低于阈值与超额分开配置；恢复位置、有限音滞留和流式 I/O |
| 3，Robert Gay，Ch.9 *Voice Management and Virtualization*，pp.133–142 | 区分逻辑存活与渲染预算、分组、选择与资源预读 |
| 4，Ch.1 *Audio Object Management Techniques*，p.11，§1.6 | 宿主对大规模静态声源做空间筛选 |
| 5，Ch.12 §12.6.3–4，pp.244–248；Guy Somberg，Ch.14 *An Algorithmic Approach to “Max Within Radius” Virtualization*，pp.265–283 | 多线程状态变更、取消恢复、邻域上限与分组重评 |
