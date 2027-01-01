# 音乐与容器

游戏在同一个对象上创建音乐父实例。每次提交一个同步组，组里每条轨道引用一个已注册的 Event。父实例持有时钟，可以在播放中继续安排段落、叠层和提示音。控制线程负责选片、申请流会话和计算所有候选帧，Renderer 负责预留、同帧起播和交叉淡化。

[可运行示例](../crates/kokoro/examples/music_trace.rs)使用两个常量测试信号，不访问声卡。运行 `cargo run --locked -p kokoro --no-default-features --example music_trace` 可查看 JSONL。48 kHz 时两轨同时在第 37 帧开始，第 3 拍从 123 改到 137 BPM，第 4 拍在第 91303 帧切换。

## Rust

以下片段假定已经注册两个循环事件和一个单次事件。提前量由宿主根据块长、命令积压和解码时间决定。

```rust
let actor = c.create_audio_object()?;
let rate = c.audio_config().sample_rate;
let start = c.sample_position() + u64::from(rate) / 4;
let clock = TempoMap::new(rate, start, &[
    TempoPoint { beat: 0, bpm: 123., beats_per_bar: 4 },
    TempoPoint { beat: 7, bpm: 137., beats_per_bar: 4 },
])?;
let bed = c.post_music(actor, clock, MusicCue {
    role: MusicRole::Segment { crossfade_frames: 0 },
    grid: Quantization::Beat, retries: 1,
    ..MusicCue::layer(start, vec![MusicTrack::new("Surf"), MusicTrack::new("Creek")])
})?;
let hit = c.schedule_music(bed.parent, MusicCue {
    role: MusicRole::Stinger, grid: Quantization::Beat, retries: 0,
    ..MusicCue::layer(start + 1, vec![MusicTrack::new("Chime")])
})?;
// 在宿主退出这一段时调用 c.stop_instance(bed.parent)?
```

- `MusicGroup` 返回 `parent`、`sync_group`、原量化帧 `target_sample` 和按轨道顺序排列的 `children`。每个子实例有自己的 `id`、`voice` 和可保留的状态票据。组号用首个子实例的 ID 标识，只作关联。成功返回表示进入 FIFO，最终结果查 `instance_status` 或子票据。
- `Layer` 将内容并行叠加。每轨 `gain` 在 0–16 内，默认 1。`Blend { parameter, silent_at, full_at }` 将 Parameter 线性映射到 0–1 并钳位，交换端点即可反向。两条反向斜坡可连续混合。零增益轨道仍按时推进。参数按子实例、父实例、对象、事件已有同名映射、全局、缺省 0 的顺序读取。父实例修改覆盖现有和后续子轨。Selector 在提交时读取对象和全局条件，GlobalOnly 固定读全局。
- `Segment` 在整组成功接纳后切走同一父实例的旧段落。正数 `crossfade_frames` 用互补线性增益淡入新轨并淡出旧轨，覆盖新轨事件的淡入。0 表示直接停止旧段落，新轨沿用事件淡入。较早目标的延期段落随成功切换取消。`Stinger` 只接受有限事件，可以跨段落播完。Layer 和 Stinger 均不参与段落替换。Mix Layer 继续控制总线，Snapshot 继续保存混音设置。
- 停止父实例会封闭后续提交，Renderer 在处理命令时取消全部预约并按事件淡出在播轨道。销毁对象会立即停止其所有轨道。`stop_all` 同时封闭所有父实例。停止尚未起播的子实例或 Voice 会取消整个预约组。起播后单轨停止只影响该轨。父状态优先显示 Playing、Scheduled、Submitted。有轨道正常结束时最终为 Finished，全部未起播时可查 Rejected 及原因或 Cancelled。终态父实例不能追加。父子记录均按有界容量回收，优先淘汰最早的终态。
- 父实例统一的是起播与生命周期。单轨的暂停、调音高、随机变调、素材前奏、循环长度及总线延迟仍会影响后续对齐。需要持续锁相时应使用等长循环、相同播放速度及对齐的路由延迟。Tempo Map 不拉伸音频。音乐流由组保留会话，不接受单轨 Seek。

## 时钟与失败处理

`TempoMap::new(rate, origin, points)` 使用引擎采样率和绝对帧原点，首项拍号索引为 0，随后严格递增。BPM 有限且每拍至少一帧，`beats_per_bar` 为正整数。仅变速保留小节内位置，变更拍数从该拍重开小节。分段累计保留小数并使用补偿求和，`sample_at_beat` 只在最终目标取整，再加整数原点。拒绝溢出和偏移达到 2^53 帧的映射。

`at` 为绝对帧。`Exact` 直接使用该帧。`Beat` / `Bar` 取大于或等于该帧的第一拍或小节线，边界本身可命中。需要严格下一拍时加一帧。首次目标与最多 16 个重试目标都在控制线程预计算。

| 时机 | 整组行为 |
| --- | --- |
| 提交 | 一次性检查描述、对象、事件、实例容量及流许可。出错或 FIFO 满时返回错误，不提交子轨、不推进选片序列。已申请的流由 worker 回收。入队后的拒播会消耗选片位置 |
| Renderer 消费命令 | 一次预留整组预约槽、逻辑容量、真实槽及 Voice Group 预算。静音也保留，普通播放不能抢走。容量不足或任一轨未选中时全组拒播。新旧段落重叠需同时容纳两组，包括零帧切换 |
| 到点 | 对整组检查源、预读、暂停、冷却和并发，包含同组重复事件。需要抢占才能通过并发限制时全组拒播。解码失败直接拒播。任何失败都保留当前段落 |
| 错过目标或预读未完成 | `retries=0` 放弃本次起播，终态 Rejected。正数允许移到后续 Beat / Bar，已过去的边界也占次数，耗尽则拒播。Exact 只能使用 0。延期保留原预算。离线导出在到期块等待流预读，设备回调只读取就绪状态 |
| 起播后 | 继续沿用流欠载、效果排尾和路由诊断。宿主定期调用 `maintain()` 回收资源。起播后单轨读盘故障不会触发整个组重播 |

## 追踪与宿主

`VoiceTrace` 用 `parent` → `sync_group` → `instance` / `event.handle` 关联。JSONL 写作 `parent_id`、`sync_group`、`instance_id`、`handle`。`requested_sample` 保留原量化帧，`target_sample` 为当前目标，`Started.sample_position` 为实际起播帧。`Deferred` 的通知帧是做出延期决定的时刻，目标字段给出新帧。`NotReady`、`MissedStart` 表示未就绪和错过期限，`MusicBudget` 表示真实槽或分组预算不足。`Cancelled` 可携带 `Stopped` 或 `Superseded`。这些是基础通知，独立于日志过滤。Trace 级 Engine 日志记录逐条件来源和参数写入作用域，Mixing 记录 Mix Layer 变化。

[C 头文件](../crates/kokoro-ffi/include/kokoro.h)的 `kokoro_engine_post_music` 和 `kokoro_engine_schedule_music` 借用描述数组，必填输出组，子项输出可传 NULL 或可写的 `track_count` 项。返回码沿用现有约定。`KokoroVoiceEvent` 已扩展，必须重新编译宿主。非零 `sync_group` 表示目标有效，帧 0 有效。[头文件用例](../crates/kokoro-ffi/tests/header.c)展示从预约到停止。Godot 同名 Manager 方法返回字典，字段与按键见独立适配器仓库的 `docs/GODOT.md`。
