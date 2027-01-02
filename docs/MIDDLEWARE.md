# Kokoro 中间件设计：从游戏对象到采样帧

本文记录运行时契约，以及下一步如何扩展。具体入口见 [API](API.md)，线程与数据结构见 [架构](ARCHITECTURE.md)，虚拟化单独见 [0.4 设计](VOICE_MANAGEMENT.md)。[五卷复查](history/MIDDLEWARE_REVIEW_0_4.md)记录修改前的实测。

0.7.0 已[统一游戏输入与混音命名](NAMING_PLAN.md)。第 4 节说明通知消费方式和[日志与诊断](DIAGNOSTICS_PLAN.md)。

## 1. 从三个游戏场景确定边界

1. **两名角色同时经过不同地面。** 两人触发同一 `Footstep` 事件。角色 A 的材质是金属，B 的是木头，B 的一次重踏可以覆盖自己的速度。两人的脚步共享素材和事件并发规则，互不修改对方的参数。移除左脚发声点后，当前脚步留在最后位置；销毁角色则停止它拥有的全部实例。
2. **音乐安排在下一小节切换。** 当前循环占满并发名额，替代段落尚未到点。玩家退出战斗时取消预约，旧循环继续。到点时才检查源、冷却、并发、优先级；预读失败、错过截止时间或新段落被拒绝，都不能切掉旧段落。
3. **玩家降低音乐音量后进入水下并听到对话。** 水下和对话各持有一个混音层。任意顺序退出都能移除自己的贡献；场景快照恢复不会把玩家音量调回 100%。暂停、静音和虚拟化各有独立的时钟语义。

## 2. 身份、作用域与所有权（已实现）

| 身份 | 边界 | 结束或更新 |
| --- | --- | --- |
| `EventId` | 一份注册规则，所有同名播放共享并发和已有冷却记录 | `replace_event` 保留 ID，重置选片序列；存量实例持有旧定义。超过新上限时拒绝新播放，回到上限时才允许单次替换 |
| `AudioObjectId` | 一名角色、载具或环境实体，拥有局部参数与重要性 | `destroy_audio_object` 成功入队后拒绝新提交，在渲染端停止该对象的实例。对象和发声点各有 `max_emitters` 个名额 |
| `EmitterId` | 可复用的空间锚点，可跨对象使用 | 移除时解除跟随并冻结最后位置；从未定位时使用当时的 Listener 位置 |
| `EventInstanceId` | `post_event` / `schedule_instance` 的一次触发 | 票据 `EventInstance` 持有可跨线程查询的状态。释放票据不会停止声音 |
| `VoiceHandle` | 单音源播放，贯穿等待、渲染和排尾 | 旧 `play_event*` 直接返回它。每个子实例对应一条 Voice，[音乐父实例](MUSIC.md)可以统一停止预约与在播轨道 |
| `AssetId` + `revision` | 缓存中的素材身份与内容版本 | 热重载保留 ID、推进版本；旧定义继续引用原始内容 |

单轨提交顺序：读取注册定义 → 校验对象、发声点和选项 → 用私有 RNG / 选片序列预选 → 需要时锁外创建流 → 回锁复查定义及选择 → 编译实例参数 → 发布单条 Play → 提交序列。锁外期间选片改变最多重开三次。入队失败不推进选择；入队后由渲染端拒绝或宿主取消，已消耗的选片位置保留。Sequential/Shuffle 的历史仍按事件共享。

| 参数 | 读取时刻 | 查找规则 |
| --- | --- | --- |
| Selector · Inherited | 提交时选 Clip | 本次 `EventParameters` → 对象 → 全局；只影响后续选片 |
| Selector · GlobalOnly | 提交时选 Clip | 只读全局，忽略同名局部值。一个 Clip 的所有条件须同时满足 |
| Parameter | 首帧初始化，后续分段求目标并平滑 | 实例 → 对象 → 事件 → 全局 → 不参与合成。清除覆盖回落到**最新**上一级值，0 是有效覆盖 |
| Priority | 作出抢占决定时 | `clamp(PlayOptions.priority 或 Event.priority + 对象偏移, 0, 255)`，先选基础值再相加。偏移改变会更新已播放和等待中的实例。默认模式由最低优先级 Voice 让位；管理模式按优先级、估计可听性稳定选择，分数相同优先保留当前真实 Voice |

实例只为当前定义绑定的 Parameter 存储值；写入未绑定名称会拒绝整批参数。对象和实例更新按 ID 匹配，过期的实例命令不会命中新 Voice。命令返回成功表示已入队。需要判定最终结果时在 Rust 保留票据。

## 3. Audio Logic 的执行位置

| 工作 | 当前实现 | 下一阶段约束 |
| --- | --- | --- |
| 游戏意图与内容 | [control](../crates/kokoro-engine/src/control.rs) 处理注册、条件、选片、对象生命周期；[mix](../crates/kokoro-engine/src/control/mix.rs) 编译单层目标；[bank](../crates/kokoro-engine/src/control/bank.rs) 暂存和预检版本 | 复杂容器先编译为可执行数据，游戏线程不遍历 DSP 图 |
| 采样时刻决策 | [logic](../crates/kokoro-engine/src/logic.rs) 在 Renderer 上下文收集到期项、检查冷却/并发、返回候选槽位；[renderer](../crates/kokoro-engine/src/renderer.rs) 独占最终提交 | 保留精确的 Stop、起播、EOF、淡化与槽位归属。当前每次接纳仍可能扫描真实槽，密集起播需要专门测量 |
| I/O 与解码 | [stream](../crates/kokoro-engine/src/stream.rs) 负责流会话；异步整段加载有独立 worker 池 | 预读、取消、定位、关闭不得等待设备回调 |
| 低频策略 | [control](../crates/kokoro-engine/src/control.rs) 的 `tick_logic` 由宿主或离线渲染同步驱动，重建并发布完整计划（[plan](../crates/kokoro-engine/src/plan.rs)）；Renderer 每块无锁读取最新完整计划并更新活跃实例优先级 | 按脏组或固定帧周期，在回调外计算可听性、分组、半径和候选排序。暂无独立逻辑线程，按性能决定是否建线程 |

**策略交接协议**：`tick_logic` 为非终态实例生成计划，携带采样时间、对象/路由版本、实例 ID 与代次、VoiceHandle、优先级和生效帧。优先级为 `clamp(基础优先级 + 对象重要性偏移, 0, 255)`。计划最多 `2L` 条，默认 `L = max_voices`，管理模式 `L = max_logical_voices`。超限时标记为不完整。

Renderer 每块处理命令后尝试一次原子交换；与发布冲突时保留原缓冲，下一块再试。计划完整且版本匹配时，在预分配数组中按句柄为存活实例建立临时索引，每个条目二分查找后再复核实例、代次和生效帧。对象重要性命令在移动重评前已生效。过期计划不能复活实例。`render_offline_with_logic` 按内部块推进策略和回收。

## 4. 命令、调度和结果（已实现）

- **顺序**：保留一个 FIFO。Stop、StopAll、StopInstance、Pause/Resume、销毁对象与发声点可用额外的 `min(max_commands / 4, max_voices + 1)` 个槽。普通命令不能用掉这部分空间。小于 4 条时无额外槽，生命周期命令也可能失败；宿主按返回值重试。
- **合并**：相同 Listener/Emitter 姿态去重，`set_emitter_positions` 在一批中取每个 ID 最后一项并整批验证。Play、Seek、Stop、快照是时序边界，禁止跨调用重排。队列满时不更新控制侧镜像。
- **等待**：有 `L` 个待启动槽，可持有已选 Clip、参数、效果和预读会话。在管理模式下，预约和播放共享逻辑上限 `L`。每块按 `(目标帧, handle)` 原地排列到期项。`[start,end)` 内按起点切段；前段 PCM 和尾音完成后再交接。`at == end` 留给下一块。
- **提交**：即时播放沿用收到命令时接纳的语义；预约或尚在预读的实例先发 `Scheduled`（带命令处理时的采样位置）。到点才检查并提交替换，成功发 `Started`（带实际起播采样位置）。`Started` 表示进入播放状态，不能证明设备已输出非零采样。低于阈值且 `below_threshold=Kill` 的新请求直接发 `Rejected(BelowThreshold)`，不触发冷却或抢占。等待期间停止发 `Cancelled`；其他拒播发 `Rejected(reason)`；接纳后结束或永久抢占分别发 `Finished` / `Stolen`。
- **冷却和峰值**：发出 `Started` 时记录冷却起点，即使同一块内又被抢占也保留记录。每段渲染开始时的活跃数参与 `peak_voices` 统计，因此在段内结束的短音效也能计入峰值。

| `LatePolicy` | 错过目标帧时 | 适用示例 |
| --- | --- | --- |
| `PlayImmediately` | 首个可用时刻从头播放，普通预约默认 | UI 反馈 |
| `Skip` | 到点未就绪或已迟到，报 `MissedStart` | 已过时的节奏音效 |
| `CatchUp` | 按当前速率 × 迟到帧数估算源位置，推进淡入；超出非循环 EOF 则拒绝 | 内存 PCM；不重建历史 Parameter 或 DSP，不支持流式 |
| `NextGrid(q)` | 移到严格晚于当前帧的下一个 `q` 倍数，`q > 0` | `schedule_event_quantized`，固定网格，尚无变速曲谱 |

**诊断**：`stats()` 双缓冲发布最后一个完整内部块，`dropped_commands` 来自控制端实时计数。`total_plays = completed_voices + stolen_voices + active_voices - scheduled_voices`。拒播和取消不计入起播。Bus 电平按子段长度合并 RMS，峰值取最大；每条 Bus 独立原子发布。通知队列可丢，`dropped_notifications` 可查；实例状态和资源回收均不依赖轮询。宿主每帧调用 `maintain()`，单读 `stats()` 不回收。CPAL 设备错误另查 `CpalStream::error_count()`。

Rust 的 `poll_voice_trace()` 与两种简化轮询方法共用游戏游标。录制和分析器在播放前分别调用 `subscribe_trace`，按帧调用 `dispatch_traces`。通过 `session_id` 和 `sequence` 对照多方收到的同一条记录。每条记录携带原预约帧、通知发生帧、对象、实例、事件、Bus、素材 ID 及 revision，不依赖仍能查到同名定义。选片失败时素材为空；直接播放没有对象、实例。C 侧使用 `kokoro_engine_schedule_instance` 预约并保留实例 ID，使用 `kokoro_engine_poll_voice_event` 取出相同信息。

启用 `set_playback_diagnostics(true)` 后，Renderer 在到期、交接和渲染时报告流等待、欠载、恢复和零增益路由的变化。同一状态持续多个块只报一次。宿主在锁外写 JSONL，刷新成功后才移除对应订阅中的数据。结构化日志默认接收错误与警告，独立于追踪开关。详见[接口](API.md#结构化日志)和 [footstep_trace](../crates/kokoro/examples/footstep_trace.rs)。

## 5. 资源和流式预算（已实现）

流管理器每引擎至多两个工作线程，每次最多产出 1024 帧。先处理取消，再补充可用 PCM 最少的流，水位相同时按上次调度顺序轮转。为避免长跳帧一直抢走实时流的带宽，顺序跳帧时将调度水位下限设为半个预填充量。独立 SPSC 环容量 `clamp(sample_rate / 4, 2048, 65536)` 帧，每帧两个 f32。预填充 2048 帧或到 EOF；同步开流超时 5 秒，实例接口异步预读。默认会话上限 `max_voices + 1`，首次开流前可用 `configure_streams(n)` 或 `configure_streams_with_bandwidth(n, frames_per_second)` 调整。默认帧率预算为采样率乘会话数。`stream_usage()` 给出许可和 PCM 环负载字节，独立于素材预算。

默认引擎 Seek 同步预读，旧、新会话同时占用许可，额度不足时旧声继续。管理模式 Seek 异步先关后开，单许可即可；虚拟期间只更新目标。宿主定期调用 `maintain()` 推进交接。循环目标按已知循环长度取余。可准确定位的单轨 WAV、FLAC、OGG/Vorbis 由 worker 定位到所需包，保留滤波历史与分数相位；不支持精确定位时重开并顺序跳帧，跳过的输出帧仍计入预算。暂停保留许可，停止后由维护和后台清理共同释放。

`load_*` 复用同键缓存。`reload_asset_bytes` 仅替换缓存版本；已有 Event 内的引用保持原样。同步更新素材和播放规则时，使用 `begin_bank_update` → `load_bytes` → `add_event` → 可选 `validate_bank_update(&update)` → `commit_bank_update(update)`。同一批同键同模式只构建一次，首份内容为准。预检与提交共用所属引擎、版本、引用、配置和预算检查；提交在持锁期间重新核对，全部通过才发布，失败保留旧事件、选片状态与 ID。新旧素材重叠负载计入预算；暂存工作区、并行副本与流环独立计费或另行监测。

循环区间使用引擎采样率下的半开帧范围。已知长度时要求 `0 ≤ start < end ≤ frames`，流式与 PCM 一致；实际 EOF 早于显式终点、或跳过前奏后无数据可读时报告失败。同名同作用域的矛盾选择器条件在注册阶段拒绝。批量定位用 `diagnose_bank_update` 和 [audio_check](../crates/kokoro/examples/audio_check.rs) 的 `--batch`。

Godot 的 `reload_events()` 重读导出的 `events` / `banks`，整批发布，未列出的旧注册不会被删除。`max_event_states` 按整批提交后的注册集合校验，与定义添加次序无关。按需创建 Bus 是独立操作，批次失败时新建的空 Bus 可能保留。后续编译管线需将 `.tres`、版本化的 `CompiledBank`、运行期注册状态分离（规划见 [AUTHORING.md](AUTHORING.md)）；当前 `RegisteredEvent` 已将共享冷却历史移出公开定义。

## 6. 混音与空间（已实现）

```text
Bus 输入 → 基础推子 × 动态混音增益 → 效果链 → 用户音量 → Mute/Solo 门控
         → Peak/RMS → 父 Bus、各 post-fader Send 或 Master 输出
```

`Snapshot` 恢复已记录的推子、Mute/Solo、Send 和效果参数。`push_snapshot` 只叠加快照里的绝对推子。`push_mix_layer` 叠加稀疏 dB 偏移，两者都返回可独立撤销的 `MixLayerId`。控制端按层计算 `10^(weight × dB / 20)`；Mixer 按 Bus 和层分别线性过渡，逐帧相乘后限制到 −144..24 dB。修改权重只重设该层的时长；移除时回到单位增益，最后一条 Bus 完成后才归还槽位。每引擎预留 64 个层号，含排队和退出中的层，满时返回 `CapacityExceeded`。玩家设置位于效果后，滑杆零值完全静音。静音期间效果和 Send 平滑继续推进。Delay 移动分数读头会产生变调；Biquad 在两套固定系数间交叉淡化，连续改参合并到下次过渡。

父子和 Send 合成一张无环图。控制侧检查目标能否回到源，Mixer 维护处理顺序。创建顺序不限制 Send。当前没有反馈边或自由删除 Bus。指定汇合 Bus 可按效果声明的固定处理延迟对齐输入和旁路，默认关闭。第三人称场景中，Listener 决定左右和前后，`set_attenuation_position` 指定玩家的距离参考，清空后跟随 Listener。

Rust API 支持[全局 Parameter 自动化与旁路](mixing/MIX_AUTOMATION.md)。控制端将已生效的滤波器参数和 Send 增益随 Parameter 命令一次提交。快照记录基础值，恢复时重新解析覆盖；`replace_bus_sends` 和快照都在控制侧验证最终路由图。效果旁路只改变干湿比例，持续运算。

[分屏、Doppler 和遮挡](SPATIAL_AUDIO.md) 在 Voice 侧合成为一个空间目标。区域混响从 Voice 效果链后分出，普通 Send 从 Bus 推子后分出。两者可以串联；要让玩家音量控制所有路径，把干声和各返回 Bus 放到同一父级。真实槽估算和路由诊断会考虑这两条路径。

## 7. 设计依据与可复现实验

参考 *Game Audio Programming: Principles and Practices* 五卷，页码为印刷页。表中取舍、容量和验收条件属于 Kokoro。可运行 [中间件回归](../crates/kokoro-engine/tests/middleware.rs) 与 [实时分配检测](../crates/kokoro-engine/tests/realtime.rs)。

| 卷和章节 | 对应决策 | 验证或后续门槛 |
| --- | --- | --- |
| I：Ch.3 pp.34–37、Ch.5 pp.84–91、Ch.6 pp.113–127、Ch.7、11、14 | 预读、作用域、实例、DSP 时钟、宿主适配、衰减原点、内容校验 | 两对象同事件、第三人称镜头、坏素材回滚 |
| II：Ch.3–4、9、13–15、19、21 | 数据归属、虚拟化、参数和混音、用户音量、音乐时基 | 快照与叠层独立、分块等价；变速音乐仍待实现 |
| III：Ch.3、8、9 pp.135–142、12 | 滤波调制、监听、真实/虚拟池和重要性 | 优先级偏移、双池交接、有限音超时和迟到恢复 |
| IV：Ch.1–2、11–13、16 | 对象更新、动态混音、延迟线、命令分类与诊断 | 合并位置、队列背压、静音推进、跨块电平 |
| V：Ch.10–12、13–15 | 异步逻辑、自动化、半径限制、音乐调度 | 取消后不复活、到点抢占；低频预算与邻域算法见 [虚拟通道](VOICE_MANAGEMENT.md) |
