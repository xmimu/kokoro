# Voice 管理与虚拟通道设计

**状态：0.4 核心运行时已实现。** `create_engine_with_voice_management` 支持 PCM/流式循环及显式有限音虚拟化、虚拟停止、增益迟滞与交接淡化、优先级/可听性/持槽稳定排序、组真实槽上限与 `reserved_real` 预留额度、同组 Max Within Radius 空间邻域限制。默认 `create_engine` 保持原行为；流式交接需宿主定期调用 `maintain()`。本仓库提供 Rust 和 C 接口；Godot 适配、Demo 和宿主验收由 [kokoro-godot](https://github.com/xmimu/kokoro-godot) 独立维护。估值排序仍在 Renderer 内按块有界评估，独立逻辑线程与昂贵效果后台重建留作后续优化。参见 [API](API.md) 和 [游戏音频术语表](GLOSSARY.md)。

## 1. 要解决的场景

玩家走近瀑布，听到循环水声。战斗开始，重要音效占满渲染预算；战斗结束后，水声应自动恢复。整个过程中游戏只调用一次 `play_event`，始终用同一个 `VoiceHandle` 调音量、移动声源或停止播放。玩家在战斗期间关掉水闸，之后就不能再听到这条水声。

默认引擎的 `max_voices` 限制同时渲染的槽数，另有等量待启动槽。池满时按优先级拒播或永久抢占。启用管理模式后，真实声、虚拟声与预约共享逻辑容量，已起播的声音能让出渲染槽并按策略恢复。

首个可合并目标：用内存 PCM、一个低优先级循环音、一个高优先级短音和一个真实槽，完成上述场景和逐样本验证。先保留一个 Event 实例对应一个逻辑 Voice；多层容器、HRTF、游戏世界空间索引和通用 DSP 状态序列化另行设计。

## 2. 接口与兼容性

默认关闭虚拟化，现有 `create_engine(config)`、`with_max_voices(n)` 和默认 C 创建函数保持原有语义。新模式由引擎创建时显式启用；运行中不调整池容量。示例：

```rust
// 假定已导入 kokoro::prelude::* 并准备好 audio。R 取自 EngineConfig.max_voices。
let config = EngineConfig::new(audio).with_max_voices(128);
let (control, renderer) = create_engine_with_voice_management(config, VoiceManagementConfig {
    max_logical_voices: 1024,
    groups: vec![
        VoiceGroupBudget::new(7, 128).with_max_within_radius(12.0, 2),
    ],
    radius_buckets: 2048,
    radius_bucket_capacity: 16,
    max_radius_checks: 32768,
    virtualize_fade_ms: 5.0,
    realize_fade_ms: 5.0,
    evaluation_interval_ms: 20.0,
    ..VoiceManagementConfig::new(1024)
})?;
```
`EngineConfig::max_effect_memory_bytes`（默认 16 MiB）限制所有 per-Voice 效果器报告并预分配的常驻字节；`AudioEffect::resident_bytes` 与 `supports_handoff_reset` 为效果器提供驻留计费及交接重置声明。

配置要求 `1 ≤ R ≤ L`。流式会话上限 `S` 默认 `R+1`，首次开流前可配置 `1 ≤ S ≤ 2R + max_commands`；传 0 返回 `InvalidValue`。纯 PCM 项目无需创建流管理器。阈值、淡化时长和评估周期须有限，进入阈值低于恢复阈值，淡化时长非负，评估周期为正且转换后至少一帧。

| 预算 | 计入内容 | 满时处理 |
| --- | --- | --- |
| `L` 逻辑实例 | 所有已接纳且未终止的播放，包括预约、暂停、虚拟、等待恢复和尾音 | 优先执行事件级显式替换；否则拒绝新请求并报告 `LogicalCapacity`，不能靠虚拟化腾出逻辑槽 |
| `R` 真实槽 | 持有渲染槽的所有实例，含淡出、淡入、尾音以及暂停但保留槽的播放 | 按第 5 节排序；等待交接、转虚拟、终止或拒绝。任意一帧都不得超限 |
| `S` 流式会话 | 开流中、预读、在用、暂停保留、Seek 替换中和等待关闭的会话 | 等待额度，旧会话完成关闭后才返还额度。每个会话独立计费，禁止临时突破上限 |

Renderer 逻辑池按 `[0, R)` 真实槽、`[R, R+L)` 虚拟槽、`[R+L, R+2L)` 预约暂存分区预分配。虚拟槽容量为完整的 `L`，因此即使 `L` 个逻辑实例全部存活也能把任意真实槽降级，不会因虚拟槽已满而无法让出槽位。

`Event.concurrency.max_instances` 仍限制同一 `EventId` 的**逻辑实例**，包含 Virtual。`Reject` 和 `StealOldest` 保留原含义。需要“十条河流都存活、最多听两条”时，事件上限允许十条，并将 Voice 组真实上限设为二。Bus 只负责信号路由。

**热重载收紧上限**：存量实例保留旧定义。新请求按其定义的非零上限复核同 ID 总数；超过时两种策略都拒绝并报告 `Concurrency`，恰好达到上限时 `StealOldest` 才一换一。旧循环需宿主主动停止才能腾出超额名额。预约在起播点复核。

**接纳顺序**：预约只占 L 中的等待名额，不消耗事件并发或冷却。L 满时拒绝预约，禁止提前替换旧实例。到点按 `LatePolicy`、素材、冷却、并发、组和预算检查，确定真实或直接虚拟起播是否可行，再一次性提交。`StealOldest` 只在此处终止旧实例。未通过检查发 `Rejected`，提前取消发 `Cancelled`；两者都不计入 `total_plays`。初次接纳后只允许恢复、结束或永久抢占。

## 3. 数据归属与实施位置

控制侧 Audio Logic 计算实例优先级。Renderer 负责候选选择、采样游标、槽位交接和硬预算复核。逻辑计划不持有可写游标。回调侧池、索引、计数和过渡缓冲在创建引擎时分配。

```text
EngineControl → 对象、实例、选片 → FIFO 命令 ──────────────┐
Audio Logic ← 非终态实例 → 优先级计划（版本、生效帧、代次）─┤
                                                         ▼
EngineRenderer → 逻辑池 L → 校验、交接及精确时钟 → 真实池 R → Mixer
                   │                            ▲
                   └─ 流请求 → StreamManager ────┘ 就绪 / 失败 / 关闭确认
```

| 修改位置（现有文件） | 实施职责 |
| --- | --- |
| [config.rs](../crates/kokoro-engine/src/config.rs)、[event.rs](../crates/kokoro-engine/src/event.rs)、[lib.rs](../crates/kokoro-engine/src/lib.rs) | 引擎预算、分组定义、事件策略及校验；按组 ID 查找预算 |
| [control.rs](../crates/kokoro-engine/src/control.rs)、[command.rs](../crates/kokoro-engine/src/command.rs) | 提交时选片、失败不推进序列/RNG、稳定 EventId；首次开流与延迟预读条件见第 6.2 节 |
| [logic.rs](../crates/kokoro-engine/src/logic.rs) 与 [renderer.rs](../crates/kokoro-engine/src/renderer.rs) | 已分开接纳判断、到期项收集和破坏性提交。后续把估值、组和空间排序移到回调外；实时端只做有界校验与提交 |
| [voice.rs](../crates/kokoro-engine/src/voice.rs)、[source.rs](../crates/kokoro-engine/src/source.rs) | 分离逻辑时间线和音源采样；真实和虚拟路径共享速率、循环、EOF 规则，虚拟路径不取 PCM |
| [kokoro-mixer](../crates/kokoro-mixer/src/lib.rs)、[kokoro-spatial](../crates/kokoro-spatial/src/lib.rs) | 先于 Voice 渲染提供只读路由增益与距离估计；复用现有 Solo、Mute 和 Send 语义 |
| [stream.rs](../crates/kokoro-engine/src/stream.rs)、[共享统计](../crates/kokoro-engine/src/shared.rs) | 资源请求、代次、取消、回收确认、可观测性。文件操作和线程管理留在音频回调外 |

**槽位交接**：同一个 `Voice` 保存 handle、事件、选定 Clip、随机结果、路由、位置、Parameter 平滑、游标、插值缓存和流请求代次。Renderer 在真实、虚拟和预约分区之间交换 `Voice`，保持 handle 不变。虚拟化时归还流消费者。每个实例只有一个游标。

**效果器驻留**：虚拟期间保留已准备的效果链、停止处理；`Draining` 保留真实槽。按常驻字节和实例数分别限额，Virtual 或 Scheduled 追加效果也要计费。只有声明支持有界重置的效果才能在交接时 `reset()`。需要连续运行的链可使用 `ContinueToPlay` 并预留额度。恢复不保证重建历史混响，昂贵效果的后台重建仍待实现。

## 4. 声音策略与状态转换

### 4.1 事件策略（已实现）

`EventDefinition` 暴露 `below_threshold`、`over_limit`（`VoicePolicy`）、`on_realize`（`RealizePolicy`）与 `max_virtual_ms`。默认 `KillIfFiniteElseVirtual`：有限音低于阈值时拒绝/结束、循环音可虚拟化；循环音默认 `Restart`，流式循环默认 `Resume`，有限音默认 `PlayFromElapsedTime`。`RealizePolicy::Auto` 表示按素材类型选择此默认值；使用 `with_on_realize` / `set_on_realize` 或直接赋值指定策略时，注册不会覆盖显式选择。有限音显式选择 `Restart/Resume` 必须提供有限正的 `max_virtual_ms`，否则注册报错；`ContinueToPlay` 只允许用于 `below_threshold`。

分开配置 `below_threshold`（可听性不足）、`over_limit`（真实预算或组额度不足）和 `on_realize`（恢复位置）。`PlayOptions` 第一版只沿用现有优先级、位置等覆盖项。事件未指定策略时，建议短音效终止、循环音虚拟化；有序长音效由设计师显式配置。

| 决策 | 语义 |
| --- | --- |
| `ContinueToPlay` | 仅用于低于阈值，仍参与预算竞争。需要严格同步的音乐用保留名额，不能绕过硬上限 |
| `Kill` | 新请求低于阈值时以 `BelowThreshold` 拒绝，不触发冷却或抢占；已接纳实例永久终止。预算不足的新请求拒绝；短促脚步、枪声不在稍后补播 |
| `Virtualize` | 允许直接虚拟起播或降级，保留 handle；必须指定恢复策略 |
| `KillIfFiniteElseVirtual` | `LoopMode::Once` 走 Kill，`LoopMode::Loop` 走 Virtualize；两类决策的建议默认值 |

| `on_realize` | 虚拟期间的源时间 | 10 秒处虚拟，20 秒后恢复（原速、未暂停） | 适用 |
| --- | --- | --- | --- |
| `Restart` | 不推进，重新绑定时回到素材起点，保留选片与随机值 | 0 秒 | 无明显序列的雨声、风声 |
| `Resume` | 保存解绑时的分数游标 | 10 秒 | 允许暂停的机械循环 |
| `PlayFromElapsedTime` | 随引擎采样时钟推进，处理 Pitch、Loop Region、自然结束 | 30 秒，若已过 EOF 则永不恢复 | 有时间序列的内存音频、长音效 |

混合素材的循环事件保留 `Auto`，根据实际选中 Clip 决定 PCM `Restart` 或流式 `Resume`。有限音默认 `PlayFromElapsedTime`。管理模式下，即使仅由宿主调用 `virtualize_voice`，有限音使用 `Restart/Resume` 也必须设置有限正的 `max_virtual_ms`。循环音由宿主负责停止；`unregister_event` 不停止存量实例。恢复不重新选片、不重掷随机值、不触发冷却、不增加 `total_plays`。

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
3. `tick_logic` 在回调外发布有版本的优先级计划。Renderer 每块至多一次尝试交换计划，冲突时保留原计划。可听性、分组与邻域仍在 Renderer 复核。周期评估、命令批次或槽位变化触发候选重评；仅因预测 EOF 提前切段且无状态变化时复用当前选择。
4. 先扣除暂停保留、停止、排尾的真实槽。交接中的旧实例仍可重新获选，实际槽要等它解绑才能复用。沿用现有分段混音、写回对应区间与整块电平合并。每个逻辑实例在该子段只推进一次。

渲染跨度按当前和目标 Pitch 的较大者估算，流式源还要扣除待跳过帧并计入插值样本。恒定增益和声像绑定不触发逐帧全池评估。`rendered_frames` 记录本次实际处理长度，`source_frames_read` 仅计成功取得源样本的输出帧。若 B 在 257 帧 Block 的前 64 帧结束，零过渡且 A 仍可听时，A 从偏移 64 开始恢复。

### 5.2 可听性、排序与预算

用 `base_gain × 用户音量 × Parameter Gain × 空间距离增益 × 路由增益` 估算线性增益，`20 log10(gain)` 转 dB，零按负无穷处理。已发声 Voice 的用户音量和 Parameter Gain 分别取当前与目标的较大值；在平滑器副本上预测下降过程，按真正越阈的采样帧切段。新声和虚拟声按当前场景的目标值判定。`realize_voice` 解除强制虚拟并立即复核，仍遵守事件的低于阈值策略。虚拟化淡出和恢复淡入包络不参与评分。超出有效 `max_distance` 视为不可听。

按混音处理顺序的逆序，从 Master 向上游计算路径增益。每条 Bus 的自身系数为基础推子 × 混音层 × 玩家设置，乘以 `父路径 + Σ(send 增益 × 目标路径)`；Master 只取自身系数。静音或被 Solo 排除的节点路径为零。有效的 post-fader Send 可以绕过静音父 Bus。上式的用户音量指 Voice 倍率，Bus 玩家设置只乘一次。读取平滑值不调用 `next()`。自定义增益、旁链、计量和严格同步源可跳过阈值规则。

- 初次评估与已有真实播放：`≤ -60 dB` 可降级。已虚拟：`≥ -54 dB` 且距离回到范围内才允许恢复。中间区域保持原状态。阈值为示例，可配置；预算交接过程中用独立淡化包络。
- 先处理明确保留名额，再按 **优先级降序 → 预计可听性降序 → 已持槽优先 → handle 升序** 确定稳定顺序。同分时优先保留已经持有真实槽的 Voice；争用受害者按最低优先级、最低可听性选出。使用预分配索引和原地排序，固定比较规则，浮点输入须校验。兼容模式继续采用原有的最低优先级、同优先级最老抢占规则。
- 按顺序检查组、局部、全局和流式额度；候选必须满足全部硬限制。保留额度从 R 内划分，总和不得超过 R。组保留不足时可借给可虚拟化的实例；要求采样同步的专用名额不可外借。落选者按 `over_limit` 处理，**真实预算降级不能触发 `StealOldest` 这样的逻辑终止规则**。
- 交接期间旧 Voice 仍计入 R。普通候选等待淡出完成再绑定；不可延迟的短音效按策略拒绝或使用预留槽，禁止迟到补播。需要精确起播的流必须在截止时间前预读并取得保留额度，否则报告 `MissedStart`。首版零淡化允许同一采样点直接交接。

**已实现：** `Mixer::estimated_route_gain` 按拓扑顺序汇总父链和 post-fader Send，使用当前与目标增益中的较大值。`estimated_route_gain_after` 在平滑器副本上预测未来增益，配合 Voice 音量定位阈值穿越帧。路由缓存随参数或平滑变化失效。`VoiceGroupBudget::reserved_real_voices` 保证组的保留真实槽（总和不超过 R）：保护候选可替换未保留且可虚拟化的真实槽，虚拟化候选可临时借用未使用保留额，`Kill` 候选不能借用。竞争者取消、提前结束或移出半径后，尚未交接的原声重新获选时会反转淡出，保留读取器。

### 5.3 分组与 Max Within Radius

**已实现：** `VoiceGroupBudget` 仍以 `max_real_voices` 限制组真实槽；可选 `max_within_radius`（`MaxWithinRadius { radius, max_count }`）按同组声源的世界坐标与半径计算局部上限，距离等于半径计入边界。无位置的声音只走组上限；不同组互不影响。

- **贪心接纳与移动重评**：按优先级降序 → 预计可听性降序 → 已持槽优先 → handle 升序排序。加入候选时同时检查候选和已选邻居的邻域数量（含自身），均不得超过 `max_count`。当空槽或全局最低优先级槽无法解除冲突时，在同一检查预算内尝试替换能解除冲突的最低排名邻居。移动重评先计入暂停保留、停止及排尾的持槽声，再按排名处理其他候选。移动分开后按同一半径规则恢复。
- **空间分桶与工作量上限**：Renderer 构造时预分配 `radius_buckets` 个哈希桶。每组在每个内部块有 `max_radius_checks` 次检查额度，接纳、移动、交接、恢复及所有子段共用。索引重建只清理碰过的桶，保留本组剩余额度。桶边长取配置中最大半径，查询只扫 3×3×3 邻域并对重复桶去重。参数为正、半径有限且 `max_count > 0`。
- **溢出策略**：各组独立重评和提交。固定持槽声必须计入邻域；桶密集时仍可使用预分配的真实槽容量，检查次数受限。候选插入或距离检查超预算时记录 `radius_bucket_overflows` 和 `radius_deferred`，仅本组保留旧决定。接纳时优先验证排名最低的可替换邻居，找到满足全部约束的替换立即采用。现有硬上限和暂停持槽规则保持有效。
- **诊断**：固定项超出 `radius_bucket_capacity` 但完成重评时只累计溢出。无法安全确定新请求是否合规时，允许虚拟的声音以 `RadiusBudget` 原因虚拟化；其他请求报告 `Rejected(RadiusBudget)`。C `KokoroVoiceEvent` 的拒绝码 `reason` 为 12，转换原因码 `transition` 为 6。已有 Rust 穷举匹配需要处理新枚举值。

大世界静态对象在宿主侧先做空间筛选，避免无界创建逻辑实例。

## 6. 时间、Streaming 与实时安全

### 6.1 时间线只有一个推进者（已实现）

`advance_virtual_time` 对虚拟中的 `PlayFromElapsedTime` 声源按当前 Pitch 与 Parameter Pitch 平滑推进（恒速批量、平滑期间逐帧），处理循环区间回绕、非循环 EOF 终止和 `max_virtual_ms` 超时；暂停冻结虚拟时间与超时。内存音源统一使用引擎采样率下的 `f64` 分数游标。对每个有效输出帧，按现有顺序取当前 Pitch、推进源位置、再推进平滑；`rate = clamp(base_pitch × pitch_factor × parameter_pitch, 0.01, 16)`。虚拟 `PlayFromElapsedTime` 也要积分这一速率。平滑结束后的恒速区间可批量推进 `frames × rate`，变化区间先用逐帧参考实现。`Restart/Resume` 只冻结源位置，仍接受参数和位置更新。

首次从素材起点播放，越过半开循环区间 `[start, end)` 时按 `start + (cursor - start) mod (end - start)` 回绕，保留小数部分；流式 Seek 超过已知终点时也按此规则统一解码目标和逻辑游标。非循环源到达总帧数立即结束。虚拟期间不生成新的 DSP 尾音。逻辑起播只记录一次冷却；恢复时重建空间增益，独立淡入，`PlayFromElapsedTime` 保留进行中的 Pitch 平滑。

### 6.2 流式资源交接

启用 Voice 管理后，流式循环可按事件配置 `Restart / Resume / PlayFromElapsedTime`（默认 `Resume`）。等待许可、预读和交接期间，`max_virtual_ms` 继续按输出帧计时；只有 Pause 冻结时限。`Restart` 重开定位 0，`Resume` 冻结分数游标，`PlayFromElapsedTime` 按实际 Pitch 和循环边界推进到当前逻辑位置。预读目标属于单次请求，不能覆盖之后推进的游标。超时或已到有限音末尾时一次性结束，迟到回复只回收。

`configure_streams(1)` 可将会话上限设为 1。普通首次播放仍预填充，实例提交异步预填充；即时循环在初始音量为零或额度用尽时可延迟开流。预约仍在提交时申请许可。降级时 Renderer 将消费者送回回收队列，保留选片、循环区域及逻辑句柄。`maintain()` 关闭旧会话并提交非等待式开流任务；控制端与 worker 都释放许可后，额度才可重用。worker 优先使用准确定位，失败时重开并顺序跳帧。恢复前用当前整数游标校正环形缓冲，保留分数相位；超过预读窗口时释放旧读端并重新准备。离线驱动也需分块调用 `maintain()`。

当会话上限小于真实槽数时，高优先级流可让低优先级、允许虚拟化的流释放许可。等待预读的流不占真实槽，已经就绪的 PCM 仍可发声。离线渲染推进的帧数不能用来推断后台预读进度；可按句柄检查 `Realized`，并通过 `preparing_streams` 观察等待数量。

恢复请求和取消走有界回收队列。控制端在 `maintain()` 中重试额度不足的请求，预读完成后通过命令队列返回结果；队列满时保留结果。Renderer 核对句柄、请求代次、目标位置和等待状态，同批命令处理完后再复核恢复资格。虚拟恢复等待期间计入 `virtual_voices`；真实 Voice 主动 Seek 时保留原槽并静音。过期结果只回收；当前恢复失败发 `StreamFailed` 并结束。宿主无需轮询通知来推进此协议。

以下为完整设计目标：

1. Renderer 为每次准备生成 `(VoiceHandle, generation, target_frame)`，提交请求时占用 S 中一个许可。请求携带选定源引用与循环信息。队列满则保留待发意图，下一周期重试，不在音频线程释放最后一个引用。
2. 后台负责打开、定位、预读和关闭，返回带原标识的 `Ready / Failed / Closed`。就绪只表示可以绑定；等待期间不占 R。后台回复队列满时保留结果并支持关停，禁止丢失资源所有权或等待读取端退出。
3. 绑定前复核 handle、代次、状态、目标位置和预算。Stop、Seek、再次降级使旧请求失效；过期 Ready 进入回收队列，不能覆盖新会话。关闭确认后归还 S，按许可 ID 去重。`S=1` 的 Seek 必须先关旧流再开新流。虚拟状态的 Seek 只记录新的目标位置，使旧回复失效；下一次恢复优先采用显式定位。
4. 先支持整段循环的 `Restart/Resume`。`PlayFromElapsedTime` 仅在具备可靠目标帧定位和长度信息后开放：按预计绑定帧预读、就绪时校正游标，超出预读窗口则重新准备。未支持的组合在注册时明确返回错误。严格同步音乐先使用 `ContinueToPlay` 和保留额度。
5. 初始失败或不可恢复的解码错误报告 `StreamFailed` 并终止一次；资源暂缺只等待或按截止策略结束。虚拟化结束时停止流 I/O 并归还会话。宿主不轮询通知时也能推进内部协议；销毁时先停止回调，再在非音频线程取消、排空和 join。

### 6.3 容量推导和失败路径

**已实现：** 管理模式预分配 `[0,R)` 真实槽、`[R,R+L)` 虚拟槽和 `[R+L,R+2L)` 预约暂存区，共 `R + 2L` 个 Voice。令 `E=max_effects_per_voice`、`Q=max_commands`，单份退休余量 `T=2L(E+3)`，垃圾环容量为 `2T+Q+min(⌊Q/4⌋, L+1)+32`。剩余空间不足 `2T+1` 时暂停消费命令，已有播放继续。命令入队失败返回 `CommandQueueFull`。

每次接纳或消费携带所有权的命令/回复前检查剩余回收额度。额度不足时延迟接纳，继续已有音频和必要的终止处理。状态转换、预读请求、关闭确认都要有每 Block 上限。禁止在回调里分配、释放最后引用、开流、锁等待、打印日志或调用 Godot。容量公式必须有溢出校验、极小容量测试和停止维护时的分配检测，参见 [实时安全清单](TESTING.md)。

## 7. 统计与宿主迁移

- `active_voices` 继续统计逻辑存活数。新增互斥分类 `real_voices`（持槽）、`virtual_voices`（Virtual 与 Realizing）、`scheduled_voices`（尚未到点）；`Pending` 和 `Finished` 在发布统计前结算。`paused`、`draining`、`preparing_streams` 为交叉诊断，不能重复相加。按同一 Block 结束时的状态验证：

  ```text
  active = real + virtual + scheduled ≤ L
  real ≤ R；打开中 + 在用 + 正在关闭的流会话 ≤ S
  total_plays = completed_voices + stolen_voices + active_voices - scheduled_voices
  ```

- `Scheduled` 在命令被处理时发出，`Started` 在目标采样帧发出。新请求低于阈值且策略为 `Kill` 时直接发 `Rejected(BelowThreshold)`，不触发冷却、不计入 `total_plays`，也不抢占已有 Voice。直接虚拟起播还会发 `Virtualized`。真实槽交接只发 `Virtualized / Realized`，附原因和精确采样位置；撤销尚未完成的淡出不发转换对。永久抢占发 `Stolen`，其他正常终止发 `Finished`。溢出时通过计数与实例状态恢复观察，不能依赖通知完成内部回收。
- **已实现（Rust）**：`EngineControl::voice_management_config()`、`voice_management_diagnostics()` 返回互斥占用、峰值及 `virtualizations / realizations / radius_checks / radius_deferred / radius_bucket_overflows / source_frames_read / rendered_voice_blocks / dsp_calls / resident_effect_bytes / paused_voices / draining_voices / preparing_streams`。`set_voice_virtual(handle, bool)`、`virtualize_voice(handle)`、`realize_voice(handle)` 提供显式控制；Renderer 仍强制真实槽、组、半径和效果内存预算。`VoiceEvent` 增加 `sample_position` 与 `transition`（`Virtualized/Realized` 原因：阈值、预算、半径、宿主或恢复）。
- **已实现（C）**：新增 `KokoroVoiceGroupBudget`（含 `reserved_real_voices`）、`KokoroVoiceManagementConfig`（含 `version`/`size`、淡化/评估周期、效果内存预算）、`KokoroVoiceManagementStats`（含效果驻留与交叉诊断），以及 `kokoro_voice_management_config_default`、`kokoro_engine_create_with_voice_management`、`kokoro_engine_voice_management_stats`、`kokoro_engine_voice_management_enabled`、`kokoro_engine_set_voice_virtual` / `virtualize_voice` / `realize_voice`、`kokoro_engine_register_event_with_voice_group`、`kokoro_engine_register/replace_event_with_voice_group_and_policy` 与版本化 `KokoroEventVoicePolicy`。`KokoroEngineConfig`、`KokoroStats`、`KokoroEventDesc` 布局不变。`kokoro_engine_poll_voice_event` 统一返回扩展后的 `KokoroVoiceEvent`，调用方须重新编译。
- **Godot（独立仓库）**：`KokoroAudioManager`、`AudioEvent`、Demo 和冒烟测试见 [kokoro-godot](https://github.com/xmimu/kokoro-godot) 的 `docs/GODOT.md`。本仓库 CI 验证核心运行时与 C ABI；Godot 测试应记录适配器和核心各自的提交版本。

## 8. 实施与验收清单

执行 `cargo test -p kokoro-engine --locked` 验证控制接口、PCM、通知和预算。重点用例在 `tests/virtualization.rs`、`tests/streaming.rs`、`tests/voice_*.rs` 和 `tests/realtime.rs`。实测数据见[测试记录](TESTING.md)。

| 阶段 | 实施范围 | 必须通过的验收 |
| --- | --- | --- |
| 1. 拆分与兼容 | Rust opt-in PCM 基础池与逻辑容量；默认关闭，恢复暂定 Restart | `cargo test --workspace --locked` 全通过。`L=2,R=1`，零过渡，低优先级循环 → 高优先级短音 → 原循环恢复；不同块长逐样本一致，handle 不变，`total_plays=2`、`stolen=0`。虚拟中 Stop 后永不恢复。实现与现有渲染器的分池索引耦合，尚未提取独立管理模块 |
| 2. 可听性与时钟 | PCM 虚拟推进、迟滞、淡化、精确调度、路由预估 | 48 kHz、禁用过渡，A 在 4800 帧处让槽 2400 帧，恢复首帧分别取 `0 / 4800 / 7200`；令牌不足不越限。再测 0.5×、2×、Parameter ramp、循环跨界、虚拟 EOF、暂停、边界取消、淡出反转、静音父 Bus 仍有 Send。比较 1/64/257 帧分块 |
| 3. 预算与组 | 优先级、保留额度、组上限、逻辑并发 | 同优先级结果可重复；预定未来声音不提前抢占；`max_instances=1` 的虚拟循环在同名热重载后仍拒绝重复播放。`R=1` 有淡出时，任意帧都至多一个 owner |
| 4. Streaming | 模拟后台先测乱序回复，再接真实文件和内存源 | 初始虚拟时没有 Decoder；`S=1` 下反复 Seek、Stop、降级、旧 Ready 迟到，最终许可全部返还。填满请求/回复/回收队列及停止轮询通知，音频仍推进、分配计数为零。另跑 10 分钟实时流式往返，记录欠载和恢复延迟 |
| 5. 半径限制 | 同组邻域计算、空间分桶、工作量上限 | **已完成**：A–B–C、重叠簇、半径边界、组隔离、移动重评、密集桶溢出、预算上限以及与全对参考算法一致性见 `tests/virtualization.rs::radius` |
| 6. 宿主与性能 | Rust/C 配置、诊断、文档、CI | 长测、36 组矩阵与 `L=1024,R=128` 动态移动/批量恢复结果见 `TESTING.md` 与 `BENCHMARKS.md`。Godot 另行验收 |

2026-12-29，核心 `7e55d82` 与适配器 `13c607f` 已通过 Windows Godot 4.8 Dummy 和 WASAPI 集成验收，见 [TESTING.md](TESTING.md)。Godot 4.7.2 Dummy/CoreAudio 属于历史宿主测试记录，本轮未重跑。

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
