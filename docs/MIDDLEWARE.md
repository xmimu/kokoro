# Kokoro 中间件设计：从游戏对象到采样帧

本文记录当前工作树的运行时契约，以及下一步如何扩展。具体入口见 [API](API.md)，线程与数据结构见 [架构](ARCHITECTURE.md)，虚拟化单独见 [0.4 设计](VOICE_MANAGEMENT.md)。版本号表示交付目标，当前 Cargo 包为 0.3.0。

## 1. 从三个游戏场景确定边界

1. **两名角色同时经过不同地面。** 两人触发同一 `Footstep` 事件。角色 A 的材质是金属，B 的是木头，B 的一次重踏可以覆盖自己的速度。两人的脚步共享素材和事件并发规则，互不修改对方的参数。移除左脚发声点后，当前脚步留在最后位置；销毁角色则停止它拥有的全部实例。
2. **音乐安排在下一小节切换。** 当前循环占满并发名额，替代段落尚未到点。玩家退出战斗时取消预约，旧循环继续。到点时才检查源、冷却、并发、优先级；预读失败、错过截止时间或新段落被拒绝，都不能切掉旧段落。
3. **玩家降低音乐音量后进入水下并听到对话。** 水下和对话各持有一个混音层。任意顺序退出都能移除自己的贡献；场景快照恢复不会把玩家音量调回 100%。暂停游戏、静音总线和未来的虚拟化各有独立的时钟语义。

## 2. 身份、作用域与所有权（已实现）

| 身份 | 边界 | 结束或更新 |
| --- | --- | --- |
| `EventId` | 一份注册规则，所有同名播放共享并发和已有冷却记录 | `replace_event` 保留 ID，重置选片序列；存量实例持有旧定义 |
| `AudioObjectId` | 一名角色、载具或环境实体，拥有局部参数与重要性 | `destroy_audio_object` 成功入队后拒绝新提交，在渲染端停止该对象的实例。对象和发声点各有 `max_emitters` 个名额 |
| `EmitterId` | 可复用的空间锚点，可跨对象使用 | 移除时解除跟随并冻结最后位置；从未定位时使用当时的 Listener 位置 |
| `EventInstanceId` | `post_event` / `schedule_instance` 的一次触发 | 票据 `EventInstance` 持有可跨线程查询的状态。释放票据不会停止声音 |
| `VoiceHandle` | 单音源播放，贯穿等待、渲染和排尾 | 旧 `play_event*` 直接返回它。新实例目前对应一条 Voice；多层容器将由实例统一停止所有子 Voice |
| `AssetId` + `revision` | 缓存中的素材身份与内容版本 | 热重载保留 ID、推进版本；旧定义继续引用原始内容 |

一次提交的顺序：读取注册定义 → 校验对象、发声点和选项 → 用私有 RNG / 选片序列预选 → 需要时锁外创建流 → 回锁复查定义及选择 → 编译实例参数 → 发布单条 Play → 提交序列。锁外期间选片改变最多重开三次。入队失败不推进选择；入队后由渲染端拒绝或宿主取消，已消耗的选片位置保留。Sequential/Shuffle 的历史仍按事件共享。

| 参数 | 读取时刻 | 查找规则 |
| --- | --- | --- |
| Switch | 提交时选 Clip | 本次 `EventParameters` → 对象 → 全局；只影响后续选片 |
| State | 提交时选 Clip | 全局，所有要求同时满足 |
| RTPC | 首帧初始化，后续分段求目标并平滑 | 实例 → 对象 → 全局 → 0。清除覆盖回落到**最新**上一级值，0 是有效覆盖 |
| Priority | 作出抢占决定时 | `clamp(PlayOptions.priority 或 Event.priority + 对象偏移, 0, 255)`，先选基础值再相加。偏移改变会更新已播放和等待中的实例。默认模式由最低优先级 Voice 让位；管理模式按优先级、估计可听性稳定选择，分数相同优先保留当前真实 Voice |

实例只为当前定义绑定的 RTPC 存储值；设置未绑定名称不会添加新绑定。对象和实例更新按 ID 匹配，过期的实例命令不会命中新 Voice。命令返回成功表示已入队。需要判定最终结果时在 Rust 保留票据。

## 3. Audio Logic 的执行位置

| 工作 | 当前实现 | 下一阶段约束 |
| --- | --- | --- |
| 游戏意图与内容 | [control](../crates/kokoro-engine/src/control.rs) 处理注册、条件、选片、对象生命周期；[mix](../crates/kokoro-engine/src/control/mix.rs) 合成目标；[bank](../crates/kokoro-engine/src/control/bank.rs) 暂存版本 | 复杂容器先编译为可执行数据，游戏线程不遍历 DSP 图 |
| 采样时刻决策 | [logic](../crates/kokoro-engine/src/logic.rs) 在 Renderer 上下文收集到期项、检查冷却/并发、返回候选槽位；[renderer](../crates/kokoro-engine/src/renderer.rs) 独占最终提交 | 保留精确的 Stop、起播、EOF、淡化与槽位归属。当前每次接纳仍可能扫描真实槽，密集起播需要专门测量 |
| I/O 与解码 | [stream](../crates/kokoro-engine/src/stream.rs) 负责流会话；异步整段加载有独立 worker 池 | 预读、取消、定位、关闭不得等待设备回调 |
| 低频策略 | [control](../crates/kokoro-engine/src/control.rs) 的 `tick_logic` 由宿主或离线渲染同步驱动，重建并发布完整计划（[plan](../crates/kokoro-engine/src/plan.rs)）；Renderer 每块无锁读取最新完整计划并更新活跃实例优先级 | 按脏组或固定帧周期，在回调外计算可听性、分组、半径和候选排序。暂无独立逻辑线程，按性能决定是否建线程 |

**策略交接协议**：每份计划携带采样时间、对象/路由版本、逻辑句柄（实例 ID 与代次）、VoiceHandle、优先级和生效帧。`tick_logic` 只收录非终态实例，优先级为 `clamp(基础优先级 + 对象重要性偏移, 0, 255)`，并返回递增的计划版本；超出 `2 × max_voices` 条目的快照标记为不完整，不会被采用。Renderer 在每块处理命令后从预分配三缓冲无锁读取最新完整计划：校验条目数不超过 `2 × max_voices`、对象/路由版本与已处理命令一致，并逐个复核实例仍存活且非终态后才更新 Voice 优先级。版本不匹配或不完整时不推进已采用版本，下一块重试；尚未到生效帧的条目保留到后续块。过期计划不能复活已停止实例。快照延迟时沿用旧选择，Stop 和自然结束仍及时生效。离线渲染按同一采样时钟同步驱动策略，以便回放对比。队列满时合并未消费估值留给后续虚拟化阶段；Stop 等生命周期命令使用独立保留槽，但槽位耗尽时仍可能返回失败，由宿主重试。

## 4. 命令、调度和结果（已实现）

- **顺序**：保留一个 FIFO。Stop、StopAll、StopInstance、Pause/Resume、销毁对象与发声点可用额外的 `min(max_commands / 4, max_voices + 1)` 个槽。普通命令不能用掉这部分空间。小于 4 条时无额外槽，生命周期命令也可能失败；宿主按返回值重试。
- **合并**：相同 Listener/Emitter 姿态去重，`set_emitter_positions` 在一批中取每个 ID 最后一项并整批验证。Play、Seek、Stop、快照是时序边界，禁止跨调用重排。队列满时不更新控制侧镜像。
- **等待**：另有 `max_voices` 个待启动槽，可持有已选 Clip、参数、效果和预读会话。每块扫描一次，按 `(目标帧, handle)` 排列到期项，用预留空间原地排序。`[start,end)` 内按起点切段；前段 PCM 和尾音完成后再交接。`at == end` 留给下一块。更多起点会增加混音调用次数。
- **提交**：即时播放沿用收到命令时接纳的语义；预约或尚在预读的实例先发 `Scheduled`（带命令处理时的采样位置）。到点才检查并提交替换，成功发 `Started`（带实际起播采样位置）。`Started` 表示进入播放状态，不能证明设备已输出非零采样。低于阈值且 `below_threshold=Kill` 的新请求直接发 `Rejected(BelowThreshold)`，不触发冷却或抢占。等待期间停止发 `Cancelled`；其他拒播发 `Rejected(reason)`；接纳后结束或永久抢占分别发 `Finished` / `Stolen`。
- **冷却和峰值**：发出 `Started` 时记录冷却起点，即使同一块内又被抢占也保留记录。每段渲染开始时的活跃数参与 `peak_voices` 统计，因此在段内结束的短音效也能计入峰值。

| `LatePolicy` | 错过目标帧时 | 适用示例 |
| --- | --- | --- |
| `PlayImmediately` | 首个可用时刻从头播放，普通预约默认 | UI 反馈 |
| `Skip` | 到点未就绪或已迟到，报 `MissedStart` | 已过时的节奏音效 |
| `CatchUp` | 按当前速率 × 迟到帧数估算源位置，推进淡入；超出非循环 EOF 则拒绝 | 内存 PCM；不重建历史 RTPC 或 DSP，不支持流式 |
| `NextGrid(q)` | 移到严格晚于当前帧的下一个 `q` 倍数，`q > 0` | `schedule_event_quantized`，固定网格，尚无变速曲谱 |

**诊断**：`stats()` 双缓冲发布最后一个完整内部块，`dropped_commands` 来自控制端实时计数。`total_plays = completed_voices + stolen_voices + active_voices - scheduled_voices`。拒播和取消不计入起播。Bus 电平按子段长度合并 RMS，峰值取最大；每条 Bus 独立原子发布。通知队列可丢，`dropped_notifications` 可查；实例状态和资源回收均不依赖轮询。宿主每帧调用 `maintain()`，单读 `stats()` 不回收。CPAL 设备错误另查 `CpalStream::error_count()`。

## 5. 资源和流式预算（已实现）

流管理器每引擎至多两个工作线程，每次最多解码 1024 帧。优先清理取消任务，再按缓冲水位分档，同档轮转。每路独立 SPSC 环容量 `clamp(sample_rate / 4, 2048, 65536)` 帧，每帧两个 f32。预填充 2048 帧或到 EOF；旧播放接口与 Seek 同步等待预填充，超时 5 秒；实例接口把预填充交给后台，等待时不抢占现有声音。暂停保留许可，停止后由维护和后台清理共同释放。默认上限 `max_voices + 1`，首次开流前可 `configure_streams(n)`，或用 `configure_streams_with_bandwidth(n, frames_per_second)` 设置会话数与聚合解码帧率。默认帧率预算为采样率乘会话数。`stream_usage()` 给出许可和 PCM 环负载字节，独立于素材预算。Seek 从头解码跳帧，需要同时保留旧、新会话；额度不足返回容量错误，旧声继续。低于活跃流总消费速率的带宽设置会造成欠载，应结合 `stream_underruns` 统计调参。`stress-test --mode stream` 覆盖实时多流、欠载统计和停止后的会话/PCM 预算回收。

`load_*` 继续复用同键缓存。`reload_asset_bytes` 仅替换缓存版本；已有 Event 内的引用保持原样。要同时更新素材和播放规则，使用 `begin_bank_update` → `load_bytes` → `add_event` → `commit_bank_update`。同一批同键同模式只构建一次，首份内容为准。提交校验所属引擎、素材注册表、同名事件版本、引用身份、配置和预算；出错回滚事件、选片状态与 ID。旧、新版本并存的负载也计入提交预算。暂存期间的解码工作区、并行构建副本和流环不受素材上限统一约束。

Godot 的 `reload_events()` 重读导出的 `events` / `banks`，整批发布，未列出的旧注册不会被删除。`max_event_states` 按整批提交后的注册集合校验，与定义添加次序无关。按需创建 Bus 是独立操作，批次失败时新建的空 Bus 可能保留。后续编译管线需将 `.tres`、版本化的 `CompiledBank`、运行期注册状态分离（规划见 [AUTHORING.md](AUTHORING.md)）；当前 `RegisteredEvent` 已将共享冷却历史移出公开定义。

## 6. 混音与空间（已实现）

```text
Bus 输入 → 基础推子 × 动态混音增益 → 效果链 → 用户音量 → Mute/Solo 门控
         → Peak/RMS → 父 Bus、各 post-fader Send 或 Master 输出
```

`Snapshot` 作为完整场景预设恢复已记录的推子、Mute/Solo、Send 和效果参数。`MixState` 存稀疏 dB 偏移，控制端对受影响 Bus 计算 `10^(clamp(Σ weight × dB, -144, 24) / 20)`，渲染端从当前线性增益过渡到目标。多个层触及同一 Bus 时，最后提交的淡化时间控制合成目标。玩家设置位于效果后，滑杆零值完全静音。静音期间效果和 Send 平滑继续消耗时间。Delay 移动分数读头会产生变调；Biquad 在两套固定系数间交叉淡化，连续改参合并到下次过渡。

父子和 Send 合成一张无环图。控制侧检查目标能否回到源，Mixer 增量维护处理顺序。创建顺序不限制 Send。当前没有反馈边、自由删除 Bus 或插件延迟补偿。第三人称场景中，Listener 决定左右和前后，`set_attenuation_position` 指定玩家的距离参考，清空后跟随 Listener。

## 7. 设计依据与可复现实验

参考 *Game Audio Programming: Principles and Practices* 五卷，页码为印刷页。表中取舍、容量和验收条件属于 Kokoro。可运行 [中间件回归](../crates/kokoro-engine/tests/middleware.rs) 与 [实时分配检测](../crates/kokoro-engine/tests/realtime.rs)。

| 卷和章节 | 对应决策 | 验证或后续门槛 |
| --- | --- | --- |
| I：Ch.3 pp.34–37、Ch.5 pp.84–91、Ch.6 pp.113–127、Ch.7、11、14 | 预读、作用域、实例、DSP 时钟、宿主适配、衰减原点、内容校验 | 两对象同事件、第三人称镜头、坏素材回滚 |
| II：Ch.3–4、9、13–15、19、21 | 数据归属、虚拟化、参数和混音、用户音量、音乐时基 | 快照与叠层独立、分块等价；变速音乐仍待实现 |
| III：Ch.3、8、9 pp.135–142、12 | 滤波调制、监听、真实/虚拟池和重要性 | 优先级偏移；未来用双池案例验证恢复 |
| IV：Ch.1–2、11–13、16 | 对象更新、动态混音、延迟线、命令分类与诊断 | 合并位置、队列背压、静音推进、跨块电平 |
| V：Ch.10–12、13–15 | 异步逻辑、自动化、半径限制、音乐调度 | 取消后不复活、到点抢占；低频预算与邻域算法见 [虚拟通道](VOICE_MANAGEMENT.md) |
