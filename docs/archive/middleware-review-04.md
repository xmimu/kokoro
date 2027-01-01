# Kokoro 0.4 中间件复查与修订建议

> 历史归档。本次评审在修订前进行，源码和行号固定到 [ab6d6c9](https://github.com/xmimu/kokoro/tree/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594)。现行规则见[运行时契约](../ARCHITECTURE.md#回收背压与可观测性)。当前范围见[项目状态](../STATUS.md)。旧路径、版本号与“本轮”等措辞按记录时理解。

> 这是修订前的历史基线。后续修改与实际验收见[进度](progress.md)、[测试](../TESTING.md)和[基准](benchmarks.md)。下文源码行号对应 `ab6d6c9`。

**范围**：2026-12-28，`main` 的 `ab6d6c9`，[工作区版本](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/Cargo.toml#L20) `0.4.0`，当时最新发布标签 `v0.3.0`。代码定位均以该提交为准。下文的优先级是评审建议，现有发布计划见 [ROADMAP](../STATUS.md#后续里程碑)。

**建议保留现有架构，收紧 0.4 的验收条件。** 控制端管理内容、渲染端决定实际起播帧、后台线程解码，这三个职责已有清晰边界。当前最容易影响游戏的场景是热重载时修改规则或缩短素材、短音效等待流许可、切场景时大量声音集中起播。下一版动态混音还需要解决同一条 Bus 上不同过渡互相打断的问题。

**模型与证据**：GPT-6.3 Astra 和 Claude Fable 5.2 独立核读五卷相关正文及同一版代码。Astra 在收到 Fable 的结论后另做交叉实验，结果单列。本次未取得 Gemini 的独立意见。

| 建议顺序 | 决策与验收 |
| --- | --- |
| 发布前先修 | 热重载收紧并发上限、流式越界循环、有限音超时与 EOF。以实例终态、采样位置和 PCM 同时判定，详见 Astra 第 1–3 节。 |
| 发布前确定支持范围 | 验证流带宽余量、集中起播最坏耗时、半径溢出跨组影响。若要支持这些负载，优先改流定位、Emitter 索引和按组重评；否则明确容量约束并向宿主报告超限原因。详见 Astra 第 4–5 节及 Fable 的半径实验。 |
| 0.5 优先级 | 让声音设计师能查到一条声音为何没响，提前接入内容检查；混音优先做独立过渡、Send、滤波自动化。多监听、音乐容器、完整 Bank 编译和编辑器按场景逐步推进。 |

## 五卷分开看

对照 *Game Audio Programming: Principles and Practices* 第 I–V 卷。按目录定位并核读中间件及相关章节，引用 **PDF 文件页码，封面为第 1 页**。各卷分别为 335、389、281、356、366 页。各章描述的产品或算法有不同目标，以下把书中经验、Kokoro 的公开约定和实测结果分开。

| 卷、章节、PDF 页 | 书里值得借鉴的做法 | 当前实现与取舍 |
| --- | --- | --- |
| I · Ch.3–7，57–62、75–78、89、106–110、138–143、149–150、154；Ch.14，268–271 | ADX2 分开组织工程、Cue 和流媒体；Wwise 区分对象与本次播放；FMOD 用采样时钟同步；CRYENGINE 隔离宿主；结合事件记录和内容检查定位无声。 | [对象和实例](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/control/objects.rs#L122)、[局部参数](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/instance.rs#L149)、[采样调度](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/logic.rs#L41)已有；[BankUpdate](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/control/bank.rs#L65)负责运行时发布。应先把可验证的内容错误挡在发布前，并保留能定位到实例的记录。 |
| II · Ch.3、5、8–9、14–15、19，62–67、119–123、153–154、159–169、175–182、267–268、274–277、337–338 | 关注回调最坏耗时；区分低音量、超额和恢复策略；警惕短音效长时间滞留；内容检查要指向出错对象和修复方法。 | [策略枚举](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/event.rs#L34)、[独立用户音量](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/control/mix.rs#L23)、[离线驱动](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-backend/src/offline.rs#L17)已具备。要补测跨版本并发、恢复超时、变速与降采样。 |
| III · Ch.8–9、12，149–152、158–165、209–212、223–225 | 区分素材、逻辑存活和真实渲染；按恢复方式准备下一块数据；重要性可用于选择、混音和调试。 | [真实/虚拟/预约三个分区](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L273)和[重要性偏移](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L743)已用上。优先级决定谁占槽；若要同时改变很远处敌人的音色，可另给设计师增益或 EQ 映射。 |
| IV · Ch.1–2、11–13、16，24–29、53–58、239–242、258–261、280、286–290、319–323 | 只更新必要对象；场景持有混音动作及其过渡；跨线程交换有明确所有权；工具能追踪到游戏对象。 | [位置去重与批量发布](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/control.rs#L1885)、[三缓冲计划](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/plan.rs#L119)、[分数延迟线](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-dsp/src/delay.rs#L124)已实现。每条 Bus 的混音层仍共用一个过渡时间，宿主诊断还缺声源、时刻、原因的关联。 |
| V · Ch.10–15，223、228–231、238、257、268、277–282、288–292、303、312–316 | 把变化合并为操作，区分事件管理与输出回调；对变化的声源或组重新计算；半径限制兼顾覆盖；用自动化检查真实场景；音乐需要拍号和时间线。 | [接纳和分段渲染](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L485)、[邻域复核](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L1290)、[时序回归](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/tests/voice_timeline.rs#L55)已覆盖一部分。建议优先测到期块，保留精确帧决策，减少重复扫描。 |

## GPT-6.3 Astra

第 1–6 节使用仓库外的 Rust 程序调用当前工作区的公开 API；第 7 节按 Rust 和 C 源码核对。`L` 表示逻辑播放上限，`R` 表示真实渲染槽数，`S` 表示流会话上限。测试环境为 Windows x64、i7-14700KF、Rust 1.96.0、Release，输出采样率 48 kHz。**第 1–3 项建议在 0.4 发布前修复，第 4–5 项要按目标内容和设备给出可支持的范围。**

### 1. 热重载调低事件并发上限后，新实例仍能超过上限

- **复现**：一个事件先放两个无限循环。保留 `EventId`，将规则改为 `max_instances=1, StealOldest`，然后分两次 `post_event`，每次都渲染。最终两个旧实例均为 `Stolen`，两个**新**实例均为 `Playing`。每路恒定 0.25，合成输出 0.50。默认/管理模式 × `replace_event`/`commit_bank_update` × 1/64/257 帧，12 组一致。
- **原因**：[注册时延续 ID](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/control.rs#L1238)，[replacement](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/logic.rs#L25) 在 `count >= limit` 时只找出一个最老实例。[默认](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L1395)和[管理模式](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L1591)均复用该逻辑。每次减一再加一，总数一直是 2。已有[重载回归](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/tests/regressions.rs#L401)和[跨组测试](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/tests/admission.rs#L157)没有调低上限。
- **建议**：保留旧播放自然结束的约定。新上限非零且 `count > limit` 时暂拒新请求并报告 `Concurrency`，等于上限时才执行单次替换。旧循环可能一直存在，若产品要求下一次触发立即换声，就要预选 `count + 1 - limit` 个待停止实例，整次接纳通过后统一提交。加入预约取消、虚拟旧声和新声被拒时旧声无损的回归。依据：II Ch.14，267–268；[本仓库并发约定](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/docs/STABILITY.md#L153)。

### 2. 流式 Bank 接受越界循环，重新播放了本应跳过的前奏

- **复现**：旧 WAV 4,800 帧，循环区 `[3000,4000)`。用同键 2,400 帧的 WAV 更新素材与事件，保留旧循环区。完整解码模式拒绝并保留 4,800 帧；Streaming 模式提交成功，新素材元数据也显示 2,400 帧。前后半段分别写入 0.25、0.50，离线导出第 2399、2400、4096、4800 帧依次为 0.50、0.25、0.50、0.25，证明整段重播。
- **原因**：[注册校验](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/control.rs#L1162)只对完整解码素材检查上界；[流任务](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/stream.rs#L194)在从非零位置跳帧直到 EOF 且没有产出时，清空循环区并回到 0。[流式元数据](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-assets/src/lib.rs#L508)还将未知长度表示为 0。
- **建议**：区分准确、估算和未知长度。对可确定的 WAV 在提交前检查 `start < end ≤ length`，失败时保留旧版本；对估算或未知长度保留实际解码校验，明确报告素材、事件、Clip 和失败原因。复用到后续离线校验器。依据：I Ch.14，271；II Ch.8，168–169；[现有回滚测试](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/tests/middleware.rs#L889)。

### 3. 等待流许可会冻结短音效的虚拟超时

- **复现**：`L=3, R=1, S=1`，有限流式音效设 `Virtualize + Resume + max_virtual_ms=10`，音量 0 直接虚拟。保持静音时第 480 帧结束。另一次在第 64 帧用计划于第 10 秒起播的预约占住唯一许可，再把短音效调至可听并请求恢复。每个 64 帧块都调用 `maintain()`；到第 4864 帧仍是 `virtual=1, preparing=1`。取消预约，短音效在第 4928 帧（约 102.7 ms）发出 `Realized`，输出重新出现 0.25。`Restart` 结果相同。改用长 2,400 帧的 `PlayFromElapsedTime` 且不设超时，原应在第 2400 帧结束，等待许可时也在第 4928 帧恢复出声。
- **原因**：[发出请求](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L1923)就置 `stream_restore_pending`。[控制端](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/control.rs#L409)在许可不足时继续重试；[渲染端](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L1959)跳过整个虚拟时间推进，连[超时计数](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/voice.rs#L270)也停了。[设计文档](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/docs/VOICE_MANAGEMENT.md#L163)有意冻结预读目标；[公开字段](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/event.rs#L329)承诺限制有限音的等待时长。这两个时钟需要分开。
- **建议**：只让明确的 Pause 冻结等待时限。把恢复目标帧、等待许可、实际预读分别跟踪，`PlayFromElapsedTime` 用独立逻辑游标判断 EOF；超时或播完后撤销请求并丢弃迟到结果。验收：上述两类用例分别在采样帧 480、2400 仅发一次 `Finished`，后续无 `Realized`，许可和队列均能回收。II Ch.9，178–179 对短音效滞后补播有相同场景；III Ch.9，164–165 讨论按恢复策略缓存。

### 4. 短循环带长前奏时，流预算会被反复跳帧耗尽

使用 1 秒、单声道、恒定 0.25 的内存 WAV，`R=1`，按系统时钟每 256 帧调用一次 `render_interleaved`，共 450 块、115,200 帧，逐块维护。统计无数据时输出的零样本。没有使用声卡。

| 循环区间 | 聚合解码预算（帧/秒） | 输出为零的帧数 | 最长连续静音 | 有缺口的块数 |
| --- | ---: | ---: | ---: | ---: |
| `[0,48000)` | 48,000，S=1 | 0 | 0 | 0/450 |
| `[36000,48000)` | 48,000，S=1 | 55,201 | 706.7 ms | 222/450 |
| `[36000,48000)` | 96,000，R=1 时默认 S=2 | 31,201 | 248.7 ms | 125/450 |
| `[36000,48000)` | 240,000，S=1 | 0 | 0 | 0/450 |

表中是最后一轮；受线程调度影响，第一种有缺口的配置多轮测得 218–222 个受影响块。两种欠载配置均从采样帧 47,999 开始出现缺口。[每次循环重开解码器](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/stream.rs#L148)，[被跳过的帧也计入带宽](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/stream.rs#L226)。以目标采样率、原速和有效区间 `[s,e)` 计算，每圈解码 `e` 帧，输出 `e-s` 帧。本例稳态需要约 `48000 × 48000 / 12000 = 192000` 帧/秒。[默认预算](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/control.rs#L606)按会话数估算。短循环的实际代价取决于循环起点。

**建议**：短循环缓存区间 PCM 并纳入预算；长流使用可定位的解码器或分块索引，保留必要的预解码和重采样相位。先在内容检查中提示预计开销，压测记录有效输出帧、解码后丢弃帧、最大连续静音帧和恢复延迟。保留真实计费。[现有测试](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/tests/streaming.rs#L162)覆盖回绕位置，应加低预算下多次回绕的连续性检查。依据：I Ch.3，57–62；III Ch.9，164–165。

**用仓库自带压测交叉验证带宽余量**：另一组负载使用仓库的整段 WAV 循环、批量恢复和 Seek，固定 `S=8`，只改解码预算。可以直接运行：

```powershell
cargo run --release --locked -p stress-test -- --mode virtual --voices 32 --real-voices 8 --block-size 256 --sample-rate 48000 --seconds 12 --cycle-seconds 6 --stream-bandwidth 384000
```

| 帧/秒 | 带宽来源 | `stream_underruns` | 两次批量恢复均值 | 工具断言 |
| ---: | --- | ---: | ---: | --- |
| 1,536,000 | 去掉 `--stream-bandwidth`，工具按 `L × 48000` 取值 | 0 | 157 ms | 通过 |
| 432,000 | `R=8` 时引擎自动配置的带宽值；这里只对齐带宽，仍固定 8 个许可 | 0 | 645 ms | 通过 |
| 384,000 | 等价于 `configure_streams(8)`，按 `S × 48000` 取值 | 两轮分别 14、40 | 两轮分别 696、771 ms | 两轮均失败 |

各轮回调均 0/2250 超时、分配计数为 0，停止后会话全部归还。欠载计数按受影响的 Voice 渲染段计算。恢复耗时测的是[槽位及会话数回满](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/examples/stress-test/src/main.rs#L1258)，每轮仅两个周期，不能推断长期分位数。工具[按逻辑数给带宽](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/examples/stress-test/src/main.rs#L1118)，引擎[显式配置按会话数](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/control.rs#L545)。建议把两档都纳入发布测试，区分回调算得完、后台供得上和按时恢复这三件事。

### 5. 同样的 256 个空间播放请求，仅改变 Emitter 所在槽位就能令起播块超时

**隔离 Emitter 查找开销**：先定位 1,024 个 Emitter，关闭组与半径规则。对同样的坐标、音源、声像、提交顺序和起播帧，分别绑定到表中最前或最后的槽位。开始计时前位置与预约均已消费；48 kHz、双声道、256 帧、128 个真实槽，单块预算 5.33 ms。每种场景 15 次，首个右声道样本均约 0.127707。

| 同帧请求 | 使用表首的槽位，耗时中位数 | 使用表尾的槽位，耗时中位数 | 超时次数（表首 / 表尾） |
| ---: | ---: | ---: | ---: |
| 128 | 0.76 ms | 2.89 ms | 0 / 0 |
| 256 | 1.82 ms | 7.25 ms | 0 / 15 |

**扩大请求规模**：参照 [managed 压测](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/examples/stress-test/src/main.rs#L1585)构造 `L=1024, R=128, max_commands=4096`，双声道、256 帧、同优先级、组 7、半径 12、上限 2。每个 Emitter 间隔 30，关闭距离衰减，512 帧 PCM 循环。每种场景重新建引擎测 15 次，计时只包围发生起播的 `render_interleaved`。预约提前 4 块提交，目标块前已确认所有请求进入等待池。每次都验证已接纳数量、拒绝数为 0、实际占用 128 个真实槽。1,024 指同帧逻辑请求数。

| 场景 | 起播块耗时中位数 | 超出预算 |
| --- | ---: | ---: |
| 512 路 Emitter 同帧预约 | 4.25 ms | 0/15 |
| 1,024 路 Emitter 首块直接播放 | 9.28 ms | 15/15 |
| 1,024 路 Emitter 预热后直接播放 | 9.03 ms | 15/15 |
| 1,024 路 Emitter 同帧预约 | 8.84 ms | 15/15 |
| 1,024 路 Emitter 同帧预约，关半径限制 | 8.48 ms | 15/15 |
| 1,024 路相同坐标改用固定位置，开半径限制 | 5.19 ms | 1/15 |
| 1,024 路无空间定位的同帧预约 | 1.43 ms | 0/15 |

1,024 路 Emitter 同帧预约后，隔 4 块再测的渲染中位数约 0.36 ms。本次另跑仓库 `managed --features`，移动和批量恢复场景 p99 为 699.7 µs，0/938 超时，回调分配计数为 0。[现有工具先播放、再预热 4 块才计时](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/examples/stress-test/src/main.rs#L1665)，因此稳态通过与起播超时可以同时成立。这里测到的是本机渲染耗时，设备是否出现可闻断音取决于后端和缓冲。

**首选优化**：[接纳](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L1591)逐次[刷新所有真实声评分](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L1978)，[空间估值](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L2161)和[实际渲染](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/voice.rs#L616)都线性查找 Emitter。建议预分配 `EmitterId → 槽位` 索引，缓存同一时刻未变化的评分和组计数；命令、换槽、路由改变或跨段平滑时失效。保持同帧 FIFO、冷却和抢占语义。分别记录首次、集中预约、恢复和稳定播放的耗时与超时率。依据：II Ch.3，62–67；IV Ch.1，26–28；V Ch.11–12，229、257。

**单独测 `tick_logic`**：上述起播实验使用普通 Voice。另一组用 64 个对象轮流 `post_event`，双声道、64 帧、`R=128`、无位置的常驻 PCM；每组有新计划和无新计划各 300 块。`L=1024` 时渲染中位数分别为 250.7 / 23.9 µs，`L=2048` 为 978.2 / 36.1 µs。控制端生成计划本身分别仅 9.2 / 18.8 µs。[计划每次全量生成](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/control.rs#L675)，[采用时每条目线性找 Voice](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L666)。先建预分配句柄索引，保留代次、版本和终态复核；再评估脏集合或增量计划。额外线程无法直接消除渲染端查找成本。

### 6. 混音与声音选择：需要明确设计取舍

| 行为 | 实测和定位 | 建议 |
| --- | --- | --- |
| 管理模式的 RTPC Gain 降到 0 | 第 256 帧把线性 Gain 从 1 改到 0。输入 0.25，普通模式之后第 1/120/240 个样本为 0.249/0.125/0；管理模式默认降级淡出 0 ms，三者全为 0，有限音在第 256 帧 `Finished`，循环音 `Virtualized`。1/64/257 帧分块一致。[评分读目标值](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L2165)并[先做阈值决策](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L2212)，[5 ms 平滑](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/voice.rs#L645)失去机会。 | 对已经发声的 Voice，约定何时允许截断包络。建议按平滑后的实际越阈帧处理，保留新声从静音直接拒绝的规则。在[四种路由淡化测试](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/tests/voice_timeline.rs#L55)中加入 RTPC。依据：I Ch.5，110；II Ch.9，178、182。 |
| 一条 0 dB 混音层也会结束另一层的渐变 | A 在 1 秒内过渡到 −20 dB，第 100 ms 加 B（0 dB、0 ms），实测总增益从 0.909878 跳到 0.100000，移除 B 仍为 0.1。[控制端合成一个目标](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/control/mix.rs#L110)，[Mixer 重设过渡](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-mixer/src/lib.rs#L307)。现有[测试](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/tests/middleware.rs#L223)明确要求最后一次时长生效。 | 作为 0.5 的兼容性决策：提供独立层包络，区分增益相加、Send 权重和效果参数优先级。验证水下、战斗、对白顺序不同仍能独立退出，玩家音量始终保留。依据：I Ch.6，142–143；IV Ch.2，54–58。 |
| 半径限制能保证数量，选中位置取决于提交顺序 | 同组同分、无衰减、半径 10、上限 2。按 `0, 0.5, 9` 提交会虚拟位置 9；按 `0, 9, 0.5` 提交会虚拟位置 0.5。[现有排序](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L1543)保护持槽者；[复核邻域](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L1290)已考虑邻居也可能超额。 | V Ch.14，288–292 强调声场覆盖。环境声组可选在同分时优先保留分散的声源，带迟滞避免来回切换；对白和关键提示继续优先保持稳定。另测 12 个重合点、上限 1、`max_radius_checks=1`，一块累计 22 次检查。该参数[按评估轮次生效](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/lib.rs#L84)，[每次选槽都会重置](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L1496)，整块预算需要另设。 |
| 线性重采样有可测的混叠 | 96 kHz 单声道 30 kHz 正弦降至 48 kHz，在 18 kHz 测到原振幅 0.25；48 kHz 下将 18 kHz 正弦以 2 倍速播放，12 kHz 分量也为 0.25。[整段转换](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-decoder/src/lib.rs#L265)、[流式转换](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-decoder/src/stream.rs#L186)和[播放变速](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/source.rs#L103)是三条路径。 | II Ch.5，119–123 将线性插值作为起点。先为导入和离线转换提供带限方案；实时变速按平台和内容设质量档，比较阻带衰减、延迟和 CPU。 |

### 7. 宿主能否解释一条声音为什么没响

Rust 的[通知](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/shared.rs#L255)带采样位置、虚拟化原因和可选实例 ID；[C 结构](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-ffi/include/kokoro.h#L58)及[转换实现](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-ffi/src/lib.rs#L1263)只传 `handle/kind/reason`。C 可[查询已提交实例的状态](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-ffi/src/middleware.rs#L209)，但[预约接口](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-ffi/src/middleware.rs#L238)返回 Voice ID。发生通知丢失时，旧接口难以重建一次预约的准确时间与完整原因。

建议保留原 ABI，新增带版本和大小的通知、带对象的预约接口。先做一条可由命令行导出的记录：事件及版本、对象、实例、Voice、目标帧、实际帧、转换原因、路由与预算。音频回调只写有界记录，名称解析和导出在回调外完成。验收用例：同一帧两个人各触发一次脚步，只有一个响，能区分选片不满足、并发拒绝、虚拟、预读等待和 Bus 静音。依据：I Ch.5、14，106、268–271；III Ch.12，223–225；IV Ch.13、16，287–290、323。

### 8. 路线调整：让后续版本共用同一套能力

1. **0.4 收尾：把内容校验和诊断记录提前。** [0.8–0.9 计划](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/docs/AUTHORING.md#L164)中的完整编译器、编辑器和 Profiler 可以分阶段交付。现在先让 `BankUpdate`、离线检查和将来的编辑器共用校验规则，输出事件、素材、字段、原因及修复提示。优先覆盖越界循环、无法满足的流预算、无有效选片、热更收紧并发。前两项已有可重复的失败案例。依据：I Ch.14，271；II Ch.8，167–170；IV Ch.13，286–290。
2. **0.5 动态混音：先完成一个能听出差别的场景。** 让水下状态控制低通和混响发送量，对话只压低音乐，战斗层单独淡入；任意退出其中一个状态，其他层的过渡和玩家音量保持不变。当前 [RTPC 目标](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/event.rs#L109)限于 Gain、Pitch、Pan；[同类效果可按索引控制](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/control.rs#L1626)。下一步可把参数曲线编译成可直接查找的目标，先接低通频率、Send 和各层独立时长。依据：I Ch.4–6，92–93、110–116、139、143；IV Ch.2，53–58。
3. **0.6 空间：先确定一条声音面向谁、送往哪里。** [镜头声像与角色距离已分开](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-spatial/src/lib.rs#L128)（I Ch.11，226–228）。两个人物共用 SFX Bus、分别在室内外时，[按 Bus 发送](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/control.rs#L1390)难以分别控制湿声；可让宿主提供带时间戳的遮挡和区域权重，按对象/实例平滑处理直达声、滤波和混响发送。多监听可先选最近听者、单次渲染并加切换迟滞，真正需要分屏融合时再做权重和掩码。依据：II Ch.8，153–154；III Ch.8，149–152；V Ch.4–5，103–106、117–122。
4. **0.7 音乐：先验证多轨起播、取消和失败的整体行为。** [一个实例当前指向一个 Voice](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/instance.rs#L61)，[量化按整数采样帧计算](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/control.rs#L2044)。先用双轨验证任一轨预读失败时保留旧音乐、停止父实例后子轨不再起播。再从段落起点及拍号、速度分段计算绝对目标帧。例如 48 kHz、123 BPM，若固定每拍取 23,415 帧，10 分钟会多出 450 帧（9.375 ms）。这是网格取整示例。依据：I Ch.6，149–150；II Ch.21，376–381；IV Ch.7，148–156；V Ch.15，312–318。

## Claude Fable 5.2

**独立判断**：现有的真实槽、虚拟播放、预约、恢复和控制消息分工可以保留。最值得补测的地方是空间索引耗尽时的退化行为、邻居替换的检查顺序，以及同一块内优先级何时生效。

| 卷与 PDF 页 | Fable 重点核对的内容 | 对应代码 |
| --- | --- | --- |
| I Ch.2–3，42–44、52、58–60 | 虚拟化和恢复应保持随机结果；非紧急评估可以错峰，预读要考虑请求延迟。 | [首次随机化](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L1123)、[恢复时保留 Voice](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/voice.rs#L204)、[周期评估](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L505)。 |
| II Ch.3、9、15，66–68、76–80、174–183、274–277 | 控制消息与回调解耦，区分虚拟策略、优先级与混音。 | [有界命令队列](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/control.rs#L305)、[策略迟滞](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/lib.rs#L88)、[淡出反转](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L1725)。 |
| III Ch.9、11，156–165、190–195 | 分组、恢复和真实预算要贯穿生命周期。影响图可以由宿主提供给参数系统，当前无需把世界数据搬进引擎。 | [保留名额](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L1353)、[对象 RTPC](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/control/objects.rs#L77)。 |
| IV Ch.1、12，24–31、40、257–261、280 | 空间索引的收益取决于对象密度和更新频率。跨线程传递完整决策时要控制等待和所有权。 | [发声点槽位](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L2511)、[空间桶](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L59)、[计划交接](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/plan.rs#L242)。 |
| V Ch.10、13–14，220–224、271–282、286–292、298–303 | 按实际加载职责简化状态；用测试覆盖候选及其已选邻居的上限。 | [等待和接纳](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L2301)、[链式邻域](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/tests/virtualization.rs#L304)、[稀疏布局的全对照算法](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/tests/virtualization.rs#L567)。 |

### 1. 固定声源占满空间桶后，连续多个块都可能跳过重评（Fable 实测）

先播放 4 条同组、无位置的循环音，暂停前 3 条，再把 4 条都移到原点。半径 2，同组上限 1，只有一个哈希桶，连续渲染 3 个 64 帧块。暂停的 3 条按约定继续占真实槽；观察第 4 条能否被虚拟化。

| 每桶容量 | 每块真实 / 虚拟 | 累计 `radius_deferred` | 累计 `radius_bucket_overflows` | 第 4 条 |
| --- | --- | --- | --- | --- |
| 2 | 均为 4 / 0 | 2 → 4 → 6 | 1 → 2 → 3 | 始终真实 |
| 3 | 均为 3 / 1 | 始终 0 | 始终 0 | 第一个重评块即虚拟化 |

[重评](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L1784)先把暂停、停止、排尾等不能让槽的声音加入索引。任一固定项[插入失败](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L127)后，就[跳过所有可移动候选](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L1806)。下一块[清空索引再重建](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L101)，布局不变就重复溢出。现有[单块溢出测试](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/tests/virtualization.rs#L516)验证了计数，尚需覆盖持续跳过、布局改变后恢复，以及无关组是否受影响。

Fable 将此归为有界工作量下的取舍。建议至少给出受影响的组、持续块数和配置建议，并将溢出的影响限制在本组。新请求[接纳时](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L1496)会单独构建同组索引，溢出可能直接导致虚拟化或拒播；要区分实际邻域已满和检查未完成。

### 2. 检查预算耗尽，可能放弃已经验证的替换方案（Fable 源码判断）

普通空槽不能解除局部冲突时，[`radius_replacement`](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L1560)会尝试替换邻居。先找到可行的 `best`，再检查排名更低的邻居时，若距离检查用尽，[`.ok()?`](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L1581) 会让整个函数返回 `None`。Fable 建议测试此边界，明确在预算不足时应该保持原状，还是采用已经完整校验的候选。已有[强邻替换测试](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/tests/virtualization.rs#L457)覆盖有空槽和无空槽的场景。

### 3. 计划采用晚于移动重评，当前影响有限（Fable 源码判断）

[块内顺序](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L439)为处理命令、重评半径、扫描流恢复、采用逻辑计划。当前[对象重要性命令](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L743)已经在重评前按[计划使用的公式](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/control.rs#L692)更新优先级。等计划携带独立的距离、分组或候选排名后，应明确各项生效帧，补同块移动和计划更新测试。保留[旧计划与未来条目检查](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L2840)。

### 两份分析的交叉验证（Astra 收到 Fable 结果后追加）

**第一项：跨组影响已复现。** 重跑 Fable 原实验得到相同计数。再测试 `R=L=19`、默认 64 个桶、每桶容量 16。先让 19 条声音无位置起播，再赋予坐标：组 7 的 17 条集中在 `x=0`，半径 2、允许 17 条；组 8 的 2 条在 `x=100`，半径 2、只允许 1 条。组 8 有更高优先级。两组间没有空间冲突。

- 暂停组 7 的 17 条后，组 8 连续三块都播放两条，每条振幅 0.25，合计 0.50。只把桶容量改为 17，组 8 在第 64 帧就只剩一条真实声，输出 0.25。
- 组 7 全部播放时也能复现。此时组 8 的降级决定已经算出，但后续任一组溢出时，[统一提交分支](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L1844)会放弃本轮所有降级。只扩大桶容量会移动触发边界。
- [设计文档](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/docs/VOICE_MANAGEMENT.md#L145)同时写明了分组隔离和溢出保持旧决策。建议让隔离也覆盖溢出：按组构建和提交、只推迟未完成的组、设置总工作量上限并轮换处理顺序。验收时让一组持续溢出，另一组仍应按时降级和恢复，`R` 始终不超额。

**第二项：小预算下的顺序依赖已复现。** `L=R=3`，同组同位置、半径 2、上限 2，两个可虚拟的循环音已在播放。再触发优先级 200、超额策略 `Kill` 的有限音。只改变前两个循环音的提交顺序和每轮检查预算：

| `max_radius_checks` | 先 100 后 50 | 先 50 后 100 |
| ---: | --- | --- |
| 5 | 拒播 `Priority` | 拒播 `Priority` |
| 6 或 9 | 拒播 `Priority` | 成功，50 转虚拟 |
| 10 或默认 4096 | 成功，50 转虚拟 | 成功，50 转虚拟 |

这组布局中最初的检查用 2 次，完整核验一个替代方案再用 4 次。先遇到 100 时，6 次已经能验证其可替换；再试 50 时预算用完，原方案也丢失。建议在预分配的候选表里按最弱者优先试换，首个完全满足约束的方案即可提交；若坚持整轮失败，给出“检查预算耗尽”的独立诊断。默认预算下这个小场景正常。

**第三项：现有公开 API 没有复现错误。** A 优先级 100、B 优先级 50，从相距 8 移到重合，半径 2、上限 1。基准组 B 在第 64 帧虚拟化；同块给 B 加 100 重要性时，无论不调用、在修改前或修改后调用 `tick_logic`，都是 A 在第 64 帧虚拟化。建议先加回归，保留当前执行顺序。

**对书中算法的判断**：V Ch.14（PDF 291–292、301–303）强调不能让新候选使已选邻居超限。Kokoro 的[邻域复核](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/crates/kokoro-engine/src/renderer.rs#L1313)符合这个目标。书中按密度及距离排序，项目强调优先级、可听性和持槽稳定性，因此可合法选出不同的声音。Astra 的位置顺序实验和 Fable 对邻域上限的核对分别说明了这两个维度。

## 本次验证范围

| 检查 | 本次结果 |
| --- | --- |
| `cargo test --workspace --locked`，另加 `--all-features`、`--release` 各一次 | 三种配置各 300 项通过，0 失败。额外复现实验独立于原测试集。 |
| `cargo fmt --all -- --check`、`cargo clippy --workspace --locked --all-targets -- -D warnings`、`cargo check --locked -p kokoro --no-default-features`、`cargo doc --workspace --no-deps --locked` | 全部通过。 |
| `cargo build -p kokoro-ffi --locked`，MSVC `/W4 /WX` 编译、链接并执行 [header.c](../../crates/kokoro-ffi/tests/header.c) | 成功。当前头文件与 DLL 的 103 个函数名一致。这里只验证现有接口。 |
| `cargo run --release --locked -p stress-test -- --mode managed --voices 1024 --real-voices 128 --block-size 256 --sample-rate 48000 --seconds 5 --features` | 移动、恢复及四组 RTPC 组合均通过。与第 5 节单独计时的集中起播实验分开解读。 |
| `cargo run --release --locked -p stress-test -- --mode logic --voices 512 --objects 128 --schedule-burst 128 --block-size 256 --sample-rate 48000 --seconds 5` | 常规引擎 128 个预约/块，渲染 p99 为 643.0 µs，0/938 超时；无丢命令。 |
| `stress-test --mode virtual`，32 路逻辑播放、8 个真实槽、每轮 12 秒 | 工具默认带宽通过；`--stream-bandwidth 384000` 两次因欠载失败。复现命令和对照组见 Astra 第 4 节。 |

范围限本仓库及本机模拟回调，没有重跑真实音频设备、独立 `kokoro-godot`、macOS/Linux 或长时间实机播放。建议按[发布清单](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/docs/PROGRESS.md#L259)记录验收时对应的核心和适配器提交，并保留人工试听。当前 [CI 配置](https://github.com/xmimu/kokoro/blob/ab6d6c9754ba24e1796e9cc1f8cfcf603b06b594/.github/workflows/ci.yml#L4)可用于三平台构建验证。
