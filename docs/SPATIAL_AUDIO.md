# 高级空间音频（Rust 核心）

第三人称游戏可用摄像机决定左右声像，用玩家位置决定距离和 Doppler。分屏时，最多四个视角合成一份单声道或立体声输出。每个 Voice 仍只读一次音源，共用一个播放游标。

未配置时沿用原来的单 Listener、等功率声像、零速度、无遮挡、无区域发送。`PlayOptions::at_position` 或 `on_emitter` 启用空间化；无位置的声音不经过双耳处理和区域发送。默认朝向为 −Z，向上为 +Y，右侧为 +X，位置用米、速度用米/秒。

## 接入示例

下面假定 `step` 已注册，宿主已用 `c.create_emitter()?` 创建并保存了 `id`。先把干声和湿声送到同一父 Bus，便于统一控制音量和静音。

```rust
use kokoro_dsp::Reverb;
use kokoro_engine::{EngineControl, EngineError, Occlusion, PlayOptions};
use kokoro_spatial::{Listener, ReverbZone, SpatialListener};
use kokoro_types::EmitterId;

fn setup_and_play_step(c: &EngineControl, id: EmitterId) -> Result<(), EngineError> {
    let sfx = c.create_bus("SFX", None)?;
    let dry = c.create_bus("Steps", Some(sfx))?;
    let wet = c.create_bus("Room", Some(sfx))?;
    c.add_bus_effect(wet, Box::new(Reverb::new(0.6, 0.4, 1.).with_dry(0.)))?;
    c.set_reverb_zones(wet, &[ReverbZone {
        center: [0.; 3], inner_radius: 3., outer_radius: 5., send: 0.4,
    }])?;
    c.set_listeners(&[
        SpatialListener {
            camera: Listener::at([0., 2., 5.]),
            attenuation_position: Some([0.; 3]),
            ..Default::default()
        },
        SpatialListener {
            camera: Listener::at([8., 2., 5.]),
            attenuation_position: Some([8., 0., 0.]),
            ..Default::default()
        },
    ])?;
    c.set_emitter_motion(id, [4., 0., 0.], [-2., 0., 0.])?;
    // 宿主在发起检测时记录帧号，结果返回后仍使用这个帧号。
    let sample_frame = c.sample_position();
    c.set_emitter_occlusion(id, 0, Occlusion { sample_frame, amount: 0.6 })?;
    c.play_event_with("step", PlayOptions::new().on_bus(dry).on_emitter(id))?;
    Ok(())
}
```

Bus、效果器、区域和 Emitter 通常只需初始化一次。宿主定期调用 `maintain()`，处理退役对象及流式恢复，发声点退出时调用 `destroy_emitter(id)`。队列满时控制调用会失败，宿主可在后续帧重试。同一帧内先发姿态和路由，再发播放命令，保证接纳时使用新参数。

## 视角、速度与距离

- `EngineControl::set_listeners(&[SpatialListener])` 用一条命令替换全部视角。数组长度为 1 到 `kokoro_spatial::MAX_LISTENERS`（4），`weight` 在 `[0,1]`，至少一项大于零。`camera` 决定声像和前后；`attenuation_position: None` 跟随摄像机，`Some` 使用独立参考点。旧的 `set_attenuation_position` 只改第 0 个参考点；`set_listener` 恢复单视角、将监听速度归零并保留第 0 个参考点。
- `spatialize_from` 可查每个视角的 `distance`、`pan` 和 `behind`。`spatialize_listeners` 返回合成后的 `SpatialMix`。每声道增益为 `sqrt(sum(weight * gain²) / sum(weight))`，其中每个 `gain` 已计入距离、遮挡和该声道的等功率声像。单声道使用声像前的增益。两个完全相同的视角不会使响度翻倍；远处或被挡住的视角仍计入权重分母。零权重表示停用该槽位。
- `set_emitter_motion(id, position, velocity)` 同步设置位置和速度。`SpatialListener.velocity` 对应距离参考点。只更新位置的 `set_emitter_position`、批量 `set_emitter_positions` 都会清零对应速度，即使位置未变。瞬移时给零速度；引擎不会从两次位置差推断速度，也不会用速度外推位置。
- [运动与诊断](spatial/MOTION.md)分别投影声源和监听者速度。默认声速 343 m/s，近场半径 0.5 m，倍数限于 `[0.5, 2]`。单视角直接用该倍数；多视角按 `weight * 遮挡后声像前增益²` 加权，全部无声时用 1。与已有音高和 Parameter 相乘后，最终速率限于 `[0.01, 16]`。内存 PCM、流式读取、`PlayFromElapsedTime` 虚拟推进都使用该速率；迟到 `CatchUp` 仍限于内存 PCM，按接纳时速率补算，不回放历史姿态。
- 自定义曲线：`AttenuationModel::Curve(AttenuationCurve::new(&[(0.25, 0.6), (0.75, 0.1)]).unwrap())`，赋给 `SpatialConfig.attenuation` 再传入 `EventDefinition::with_spatial`。横坐标是 `min_distance` 到 `max_distance` 的归一化距离，纵坐标是 `[0,1]` 线性增益。隐含端点 `(0,1)` 和 `(1,0)`，最多六个严格递增的内部点，分段线性插值；非法点返回 `None`。旧模型继续可用。Rust 对 `AttenuationModel` 的穷举匹配需补 `Curve` 分支。

## 可选双耳空间化（HRTF）

双声道引擎可在运行中调用 `EngineControl::set_binaural`。默认 `BinauralMode::Off` 保留原来的声像和左右源声道。启用后，定位声音以 `(L + R) / 2` 作为点声源输入，适合单声道素材。相位相反的立体声内容可能抵消；需要保留声场的音乐和环境声可继续无位置播放。单声道引擎拒绝开启双耳模式，仍可独立使用低通遮挡。

| 模式 | 方向响应 |
| --- | --- |
| `BinauralMode::Parametric` | 内置合成模型：根据方位产生左右耳电平差、远耳的分数采样延迟（最大 630 μs）和高频衰减；根据仰角和后方分量加入短反射。以 48 kHz 为例，最侧向远耳在第 30 帧开始响应。 |
| `BinauralMode::Hrir(bank)` | 默认选择夹角最小的左右耳响应，同角度按输入顺序选取。可在控制侧显式[启用双线性插值](HRTF.md#可选的方向插值)，二分查找最多四个相邻方向。两种模式均使用直接 FIR 卷积。 |
| `BinauralMode::Off` | 已在播放的声音平滑切回普通声像，新声音直接使用普通声像。 |

实测数据可通过 [SOFA 离线编译与 Bank 加载](HRTF.md)准备。Rust 使用 `kokoro_hrtf::CompiledHrtf`，C 使用 `kokoro_engine_set_hrtf_bank`。宿主需确认数据许可。还可选择[内置 Viking T](HRTF.md#内置-viking-t-与分发)。音频回调不打开文件。

以下是**自制合成脉冲**通过原数组接口接线的示例。

```rust
use kokoro_engine::{EngineControl, EngineError};
use kokoro_spatial::{BinauralMode, HrirBank, HrirDirection};

fn use_custom_ears(c: &EngineControl) -> Result<(), EngineError> {
    let points = [
        HrirDirection {
            direction: [-1., 0., 0.],
            left: &[1., 0., 0.], right: &[0., 0.3, 0.1],
        },
        HrirDirection {
            direction: [1., 0., 0.],
            left: &[0., 0.3, 0.1], right: &[1., 0., 0.],
        },
    ];
    let bank = HrirBank::new(c.audio_config().sample_rate, &points)
        .map_err(EngineError::InvalidValue)?;
    c.set_binaural(BinauralMode::Hrir(bank))
}
```

`HrirBank::new` 在控制侧验证并复制借用切片。`direction` 从头部指向声源，使用相机局部坐标（+X 右、+Y 上、−Z 前），可用 `Listener::local_direction` 查看。方向需有限、可归一化且不重复（单位向量点积 ≥ `1 - 1e-6` 视为重复）。支持 1–2048 个方向（`MAX_HRIR_DIRECTIONS`），每个方向左右等长、各 1–256 抽头（`MAX_HRIR_TAPS`），不同方向允许不同长度。每耳系数绝对值之和至多 16，两耳不能同时全零。保留负系数和前导零。采样率必须与引擎匹配；超长、非有限、错误采样率或超预算的输入会被拒绝。`sample_rate()`、`max_taps()`、`directions()`、`resident_bytes()` 和 `nearest(direction)` 可供宿主自检。

**方向与分屏。** 双耳输入使用原有声像前增益。最多四个视角按 `weight × (距离增益 × 透射增益)²` 的相对占比线性合成脉冲响应，每个真实 Voice 只读一次音源、执行一次双耳卷积。零权重或完全遮挡的视角不参与合成。多个方向的延时、相位可能互相干涉，输出仍是一份立体声。首次发声直接用目标响应；转头、切换数据集时按样本在 5 ms 内插值 FIR 系数，中途改向从当前系数继续，相同目标不重启。动态开启或关闭时在普通声像与双耳输出间过渡 5 ms。

### 事件与声部的空间档位

事件用 `EventDefinition::with_spatial_profile` 设默认值，播放用 `PlayOptions::with_spatial_profile` 单次覆盖。运行中调用 `set_voice_spatial_profile`，传 `None` 恢复这个声部起播时持有的事件定义。覆盖跟随声部句柄，适用于预约、暂停和虚拟的声部。热替换同名事件不会修改旧声部。未定位或全局双耳关闭时不会因选档而额外创建卷积池。

| Rust 档位 | C / Godot 值 | 双耳开启时的行为 |
|---|---:|---|
| `Auto` | 0 | 事件默认值。固定名额时走高档。自适应达到上限时为高档，低于上限时为中档，不超过上限一半时为低档 |
| `Pan` | 1 | 普通声像，不抢双耳名额，保留距离、遮挡和区域发送 |
| `Parametric` | 2 | 使用合成头部模型。自定义小预算不足以容纳该模型时用普通声像，不占名额 |
| `HrtfLow` | 3 | 按 20 ms 间隔更新运动方向 |
| `HrtfMedium` | 4 | 按 10 ms 间隔更新运动方向 |
| `HrtfHigh` | 5 | 每个渲染片段响应方向变化 |

三档实测模式使用同一份完整脉冲，遵循所选库的插值方式。全局只开启参数模型时，各双耳档位均使用参数模型。名额耗尽时，包括显式高档在内的所有双耳声部仍按优先级分配。重要近场提示建议单独设高优先级和高档，背景循环声可设低档。

```rust
use kokoro_engine::{EngineControl, EngineError, PlayOptions, SpatialProfile};

fn play_beacon(control: &EngineControl) -> Result<kokoro_types::VoiceHandle, EngineError> {
    let options = PlayOptions::new()
        .at_position([2., 1., -4.])
        .with_priority(210)
        .with_spatial_profile(SpatialProfile::HrtfHigh);
    control.play_event_with("Beacon", options)
}

// 例如在玩家离开当前房间时调用
fn background(control: &EngineControl, h: kokoro_types::VoiceHandle) -> Result<(), EngineError> {
    control.set_voice_spatial_profile(h, Some(SpatialProfile::HrtfLow))
}
```

C 的 `KokoroEventDesc.spatial_profile` 使用 `KOKORO_SPATIAL_*` 常量。宿主需要与新头文件一同构建。单次播放用 `kokoro_engine_play_event_at_with_profile`，运行中用 `kokoro_engine_set_voice_spatial_profile`。后两个接口接受 `KOKORO_SPATIAL_INHERIT`（−1）继承或恢复事件设置。Godot 的 `AudioEvent.spatial_profile`、`AudioManager.play_event_at`、`AudioManager.set_voice_spatial_profile` 使用相同编号。显式 0 表示自动档，即便事件默认使用普通声像也会参与双耳分配。

中低档将不同物理槽的更新时间错开，按音频帧计时，到期后在下一渲染片段开始时使用最新姿态。首次发声、换档、任一有效视角方向跳过 30°、视角从无声变为可听、归一化权重变化至少 0.25 均可提前更新。换档保留输入历史和当前过渡进度。普通声像及超额声部在双耳池开启时只写单声道历史。新建池接管已在播放的声部时，先让干声继续，等输入历史足够后再渐变 5 ms。已进入尾音阶段的声部保持原响应。详见[运行负载与切换回归](hrtf/HRTF_RUNTIME.md#分档实测)。

**运动声源降级。** Rust 的 `set_binaural_with_voice_limit(mode, tap_pairs_per_frame, limit)` 和 C 的 `kokoro_engine_enable_builtin_hrtf_limited(engine, tap_budget, limit)` 接受正整数上限。在每个渲染片段用固定大小的计数表，优先保留高优先级的真实定位声部。未到期、已暂停、等待流绑定、虚拟和尾音声部不占新名额，同级按物理槽顺序。超出名额的声部继续普通声像播放，名额恢复时重新进入双耳。已发声的声部过渡 5 ms，尾音自然结束。默认接口不限额。固定上限不读取时钟。渐变和尾音期间卷积数可能暂时超过上限，完整抽头和内存预算仍然生效。

**预算与回收。** `set_binaural_with_budget(mode, tap_pairs_per_frame)` 限制每输出帧的立体声抽头对数，`set_binaural` 默认采用 `kokoro_engine::DEFAULT_BINAURAL_TAP_BUDGET`（32768）。全局模式所需预算为 `EngineConfig.max_voices × mode.max_taps(sample_rate)`，不乘逻辑槽或视角数。如果本次预算还能容纳参数模型，保留两种模式中较长的核作为预算高水位，允许单独覆盖参数模型。参数模型最长为 `ceil(0.00063 × sample_rate) + 2`，超出 256 时拒绝。切换中可能保留较长的历史核，尤其是暂停中的 Voice；在 `Off` 淡出且通过 `maintain()` 完成全部回收前，预算按期间最长核检查。暂停会冻结该 Voice 的淡出，需要恢复或停止它才能释放对应池。预算只约束 FIR 长度；方向变化时每个活跃视角还需最多 2048 次方向比较，系数过渡也需要额外计算。设备上线前应按实际负载测回调时长。

**自适应上限。** 可显式调用 `set_adaptive_binaural(mode, tap_pairs_per_frame, min_voices, max_voices, target_percent)`。连续两个约 10 ms 的测量窗口超标，或最近 32 窗内累计三次超标时减少名额。连续半秒负载不超过目标的 70% 时逐步恢复。`binaural_stats()` 可读取下一块上限、目标百分比和最近一窗的渲染耗时占比。详见[接口、开销与设备复测](hrtf/HRTF_RUNTIME.md)。

每个真实槽预留固定长度的输入历史、当前核和目标核。256 帧输入历史写入两个相邻副本，每帧卷积连续读取一次，避免在回绕处拆分内循环。镜像比单份历史每槽多用 1,024 字节，128 个槽增加 128 KiB，计入效果预算。开启时在控制线程创建，关闭后通过垃圾队列回收。历史池和 HRIR 数据与 Voice 效果共用 `max_effect_memory_bytes`，可从 `voice_management_diagnostics().resident_effect_bytes` 查看。替换时新旧池需要同时容纳，失败保留原模式和计费。虚拟、未到期的 Voice 不分配卷积槽；恢复、Seek 和复用槽位清空旧 FIR 与低通历史。暂停保留历史，恢复后继续；正常 EOF 和有淡出的 Stop 发送零输入，依次保留 `核长 - 1` 帧、低通衰减和 Voice 效果尾音。立即停止和抢占沿用原有截断规则。双耳处理接在音源之后，低通、Parameter 声像、Voice 效果与区域发送之前。

## 遮挡与区域边界

`EngineControl::set_emitter_occlusion(id, slot, Occlusion { sample_frame, amount })` 仅消费宿主测量结果。每个 Emitter 的 0–3 号 Listener 槽各自记录最新采样帧。帧号取检测开始时的 `sample_position()`；未来帧拒绝入队，更早的结果在渲染侧忽略，同帧按命令顺序覆盖。时间戳用于排序，命令仍在内部块边界生效。`amount` 在 `[0,1]`，线性透射增益为 `1 - amount`，同时影响干声和区域发送。没有自动过期；恢复通视、换人复用槽位、瞬移后需要提交新测量或显式清零。销毁 Emitter 后 Voice 停在最后位置，解除速度和遮挡跟踪。射线检测由宿主执行。需要绕射时调用[控制端求解器](#多层遮挡和滑动门)。

频率相关遮挡使用 `c.set_emitter_occlusion_filtered(id, slot, Occlusion { sample_frame, amount }, Some(1200.))`。一次命令同时发布透射量和低通截止频率，范围为 20 Hz 到采样率的一半。传 `None` 或使用原增益接口可清除低通，两种接口共用同一时间戳。即使 `amount = 0`，仍可单独衰减高频。使用一阶低通 `y = (1 - p) × x + p × y_prev`，`p = min(exp(-2π f / sample_rate), 0.9999)`；系数变化平滑 5 ms，尾音按约 −100 dB 估算。普通立体声按各视角在该耳的可听功率加权极点；单声道与双耳模式按声像前可听功率加权。多视角共用滤波状态，适用于一份合成输出。

`set_reverb_zones(return_bus, zones)` 整组替换最多 `kokoro_engine::MAX_REVERB_ZONES`（8）个球形区域。每个 Voice 用自己的**发声点**计算 `ReverbZone::send_at`，同一干声 Bus 下的角色可以分别处于室内外。要求 `0 ≤ inner_radius < outer_radius`、`send ∈ [0,1]`。内圈全量，外圈为零，过渡带使用三次 smoothstep，两端斜率为零；重叠时取最大值。向同一返回 Bus 提交空数组可平滑撤销发送，已有混响尾音由返回 Bus 继续处理。

**发送位置在 Voice 效果之后、干声 Bus 之前。** 干声 Bus 的音量、Mute 和效果只作用于干声路径。将两条路径接到同一父 Bus 可一起控制；Solo 遵循各自的 Bus 图。返回 Bus 必须已创建且不能是 Master，直接路由到返回 Bus 的 Voice 不再重复发送。区域共用一个返回 Bus，需要宿主自己挂纯湿效果；更换返回 Bus 会立即换路，建议先在旧 Bus 上清空区域并等淡出结束。区域设置独立于普通 Bus Send 和快照。

### 三频段材质

```rust
control.set_emitter_propagation(id, 0, Propagation {
    sample_frame: control.sample_position(), valid_frames: 9600,
    blocked: 0.8, transmission: [0.8, 0.4, 0.1],
})?;
```

C 的 `kokoro_engine_set_emitter_propagation` 按值接收 `KokoroPropagation`。blocked 是遮挡比例，transmission 为低中高频线性透射振幅，四个值均为 0–1。每带增益为 1 − blocked × (1 − transmission)。最大值参与距离衰减和虚拟化，剩余比例按各视角对每耳贡献的功率合成，再用 400 Hz、4 kHz 一阶互补分频（上限为采样率的 45%）。三带相等时无需分频。双耳在卷积后处理，区域返回仍取处理后的 Voice。分频带有重叠，参数并非中心频点的精确幅值。

三种遮挡接口共用时间戳，等时后写覆盖，旧结果丢弃，未来时间报错。新接口必须给正有效期。测量在 `sample_frame + valid_frames` 这一帧的播放接纳前失效，立即播放和定时播放遵循同一规则。过期结果只保留时间戳以防老结果复活。旧接口持续至下次更新。首次发声直接取目标，播放中总增益和各带比例分别用 5 ms 线性过渡。按截止帧拆块。48 kHz 单声道全遮挡、透射 [0.8, 0.4, 0.1]，50、1200、16000 Hz 稳态增益实测 0.796、0.462、0.119。复跑 `cargo test -p kokoro-engine --test spatial_audio -- --nocapture`。

### 多层遮挡和滑动门

[控制端求解器](../crates/kokoro-spatial/src/rooms/propagation.rs)接收物理检测结果、房间编号和场景几何。宿主在射线开始时记录采样帧，测量结束后提交结果。求解使用固定容量的栈上数组，音频回调只接收与手动设置三频段透射相同的命令。

```rust
use kokoro::engine::Propagation;
use kokoro::spatial::rooms::{AcousticSolution, Portal, SlidingPanel};

let frame = control.sample_position();
let portals = [
    Portal { rooms: [0, 1], center: [0., 1.25, 3.], extent: [1.15, 1.25, 0.], open: 1. },
    Portal { rooms: [1, 2], center: [0., 1.25, -3.], extent: [1.15, 1.25, 0.], open: 1. },
];
let curtain = [0.96, 0.80, 0.55];
let panel = SlidingPanel { portal_index: 1, offset: [0.; 3], transmission: curtain };
let wall = [0.18, 0.04, 0.01];
let layers = [curtain, wall];
let result = AcousticSolution::solve(
    &portals, &[panel], &[&layers, &[wall]], 2, [0., 1.55, -6.], 0, [7., 0.67, 14.5],
).expect("valid physical samples");
control.set_emitter_propagation(id, 0, Propagation::from_solution(frame, 9600, &result))?;
```

- 输入 1–32 条等权射线，每条带 0–4 层低中高频振幅。同一碰撞体只提交一次，空层列表表示直达。每条受阻射线逐层相乘，并按频段与门洞路径取较大值。同房间或门户不连通时只用实测射线。
- 门框使用完整矩形，`open` 是基础透过功率，普通滑门填 1。每个门框最多一块滑动门扇。`offset` 是门扇相对关闭位置沿门框平面内任一坐标轴的有符号位移，单位为米。零位移时走门扇透射，位移达到门宽或门高时完全打开。核心从位移求开口和覆盖矩形，在选中的房间路径上计算各分支的绕射和材质损耗，按面积加权合并功率。沿途前四扇滑门分别计算几何路径，最多 16 个组合。其余滑门保留面积与材质权重，用整扇门框近似几何。
- `hits` 是受阻射线数。`blocked` 与 `transmission` 用于提交，`gain` 已计入未受阻射线。固定声源可采用按中频能量和遮挡比例求出的 `apparent`。移动车辆保留真实位置和速度以计算多普勒。`excess_seconds` 是绕行路程对应的延时估计，干声不插入延迟。
- C 调用 `kokoro_solve_propagation`，将返回的 `blocked` 和 `transmission` 填入 `KokoroPropagation`。参数非法时 Rust 返回 `None`，C 返回错误码并保留输出。参见 [C 用例](../crates/kokoro-ffi/tests/header.c) 和[走廊双向行车回归](../crates/kokoro-spatial/tests/propagation.rs)。

## 声源指向性与空气吸收

两项按发声点设置，默认全向且无空气损耗。各视角独立使用从声源到衰减原点的方向与距离，未指定原点时取监听者位置。声像仍随相机变化。与原点重合时两项增益均为 1。

```rust
c.set_emitter_directivity(id, Some(kokoro_engine::Directivity {
    forward: [0., 0., 1.],
    inner_degrees: 30., outer_degrees: 120., outer_gain: 0.15,
}))?;
c.set_emitter_air_absorption(id, [0.02, 0.25, 1.0])?;
```

`forward` 为有限、非零的世界空间发声轴，宿主在声源转动时更新。两个角度均为半角，满足 0° ≤ 内角 < 外角 ≤ 180°。内锥增益为 1，外锥以外取线性增益 `outer_gain`（0–1），中间按夹角余弦做 smoothstep。传 `None` 恢复全向。C 用 `kokoro_engine_set_emitter_directivity`，传空指针清除。

空气吸收按低、中、高三带传入 0–12 dB/m 的损耗，假定一个世界单位为一米。上例为便于短距离试听而放大的值。每带将材质透射乘以 `10^(-距离 × 损耗 / 20)`，提取最大增益后复用遮挡的分频器。传全零关闭，C 用 `kokoro_engine_set_emitter_air_absorption`。两项均独立于射线结果的有效期，运行中平滑 5 ms。姿态、材质或模型更新时重算并缓存，多个声部共用。独立的环境返回路径见下文。

运行 `cargo test --locked -p kokoro-engine --test spatial_audio -- --nocapture` 可复测。10 m、材质透射 [0.5, 1, 1]、空气损耗 [0, 0.60206, 1.20412] dB/m 时，各带目标为 [0.5, 0.5, 0.25]。分频带重叠，50、1200、16000 Hz 正弦实测增益分别为 0.500、0.485、0.259。回归另覆盖分屏、衰减原点变化、墙体过期、关闭和销毁。

## 平滑、实时约束与验证

首次混音直接采用当前空间目标；此后左右增益、Doppler、湿声量以 5 ms 线性过渡，重复目标不重启。管理模式按同一组目标估计声像前增益、干声和湿声路由，下降时投影包络，按越阈帧拆块。虚拟恢复按当前目标评分，避免冻结的旧增益阻止恢复。估算不分析素材样本、声道抵消或效果器实际输出。

当增益降至阈值以下且输出路由仍可听时，引擎会等双耳卷积和遮挡低通的尾音播完，再执行阈值触发的虚拟化或停止。这段时间仍占用真实槽位。暂停会冻结等待时间，增益回升到阈值以上会取消等待。手动虚拟化、抢占和路由完全静音仍按原规则处理。

监听数组和曲线有固定上限；发声点速度和遮挡表在引擎创建时预留，更新复用原有有序表。区域数组在控制侧准备，替换后的旧数组通过垃圾队列回收。湿声复用干声已消费的 Voice 缓冲区。设备回调路径不申请、扩容或释放堆内存，不加锁、不读文件；`render_planar_offline` 仅供离线验证，允许等待流数据。

```sh
cargo test --locked -p kokoro-spatial -p kokoro-engine
cargo fmt --all -- --check
cargo clippy --locked -p kokoro-spatial -p kokoro-engine --all-targets --all-features -- -D warnings
```

- `kokoro-spatial/tests/scene.rs`：曲线节点与距离、分屏功率和音高、球壳边界。
- `kokoro-engine/tests/spatial_audio.rs`：48 kHz，1/64/257 帧分块，转镜头、分屏、瞬移、乱序遮挡、虚拟时钟和恢复、迟到起播、湿声独立路由与尾音、内存和流式变速 PCM 对照、参数校验及队列背压。第 37 帧全遮挡时，零交接淡化的循环在第 277 帧虚拟化。
- `kokoro-spatial/tests/binaural.rs`、`kokoro-engine/tests/binaural.rs`：自制脉冲、内置头影与时差、方向和模式中途切换、滤波与尾音、最长抽头、分屏、暂停/恢复、虚拟与复用、流式 Seek、队列与预算失败。
- `kokoro-engine/tests/realtime.rs`：跟踪分配、扩容和释放，覆盖四视角、八区域、变速、遮挡虚拟化/恢复、区域数组替换、双耳数据集替换、效果处理及销毁发声点。

参数模型和实测 HRIR 分开验证。实测库的[方向留出结果](HRTF.md#垂直留出快速转头与声部上限)不能代表个人听感。分屏不提供独立多设备输出。C 与 Godot 的 Windows 联调见[测试记录](TESTING.md)，双耳和三档变速联合抽测见[性能基准](BENCHMARKS.md)。[本机设备长测](hrtf/HRTF_RUNTIME.md)使用静音输出。尚未完成耳机听评和同条件跨平台复测。

## 独立反射与监听区域

调用 `set_environments` 原子替换最多 8 个监听区域。每个 `EnvironmentZone` 指定独立的非 Master 返回 Bus。`extent` 为轴对齐盒半尺寸，球用 [半径, 0, 0]。内部覆盖率为 1，向外按欧氏距离在 blend 米内线性降至 0。优先级从高到低分配剩余覆盖率，同级合计超过 1 时按比例归一。各相机按监听权重混合，不跟随距离锚点。首次配置立即生效，之后每个返回独立平滑 65 ms，传空数组淡出输入，已经送进延迟线的声音继续衰减。区域替换按 BusId 保留淡变。旧的 set_reverb_zones 是按发声位置选择的后效果发送，两者可独立使用。

启用声部管理后，同一批命令中先设置区域、监听者和遮挡，再立即播放，接纳评分就会计入本次环境发送。直达声完全被遮挡时，可听的反射仍能让短音起播。播放命令之后才提交的区域变化不会追溯修改已经作出的接纳决定。

所有定位声部在音量、Parameter、淡变和距离衰减后，直达声的遮挡、指向、空气吸收、声像、HRTF 和 Voice 效果前汇成单声道。声音只读取一次，按监听位置送到各返回。控制玩家音量或静音时请使用直达和返回共用的父总线（例如 Master）。孤立静音直达总线不会切断反射。环境声部共享房间响应，分屏共享混合后的空间场，运行时不会自动为每个声源求镜像。门户路由和镜像烘焙由宿主在控制端调用，见下文。

给返回安装 `kokoro_dsp::RoomReverb::new(first_ms, rt60, damping, early, late)`，成功返回纯湿效果。四个左右交错反射抽头的首达时间 1–80 ms，独立的八线 Householder FDN 用各线长度计算反馈，低频 RT60 为 0.1–12 秒。阻尼和早晚反射电平为 0–1，任一路为零就不分配该路延迟线。固定最大尾长为最长延迟加两倍 RT60，静音后按写入年龄隔离旧样本。反射是声学延时，无需延迟补偿。C 接口为 `kokoro_engine_set_environments` 和 `kokoro_engine_add_room_reverb`。

运行 `cargo run --release -p kokoro-engine --example room_walk`。48 kHz 双声道，每组 3000 个 256 帧块，从室外进大厅、走廊、小室再返回。只计渲染，含启动与尾音，不含设备、Godot、双耳卷积。Apple M5 Pro 本机三轮交错运行，按三轮 p95 中位数比较。将发送中稳定增益的样本分开批量累加，空闲网络跳过静音块后，1 / 32 / 128 路早反射加 FDN 从 19.3 / 52.1 / 152.3 微秒降至 18.9 / 48.0 / 137.1 微秒。128 路优化后三轮 p99 为 149.2 / 150.2 / 162.5 微秒，最大 185.7 微秒。

## 房间门户与离线响应

控制端使用 `kokoro_spatial::rooms::PortalPath::find` 或 `kokoro_portal_path`。宿主确定声源和耳朵所属的凸房间 ID。最多 32 个双向矩形开孔，半尺寸仅一个轴为零。开度表示透过功率，零会断开连接。路径搜索先按门心间距与开度代价选择通路，再将折点约束到开口内。返回路径米数、额外秒数、首段方向上的虚拟声源和三带振幅。绕射按 250、1000、4000 Hz 与额外路程估算。该函数只提供控制值，未向干声插入传播延迟。该接口只求一条路径。合并门扇和开口时使用 `AcousticSolution::solve`。两者均未建模曲面或动态网格反射。

`RoomBake::bake` 与 `kokoro_bake_room` 在控制端生成浮点交错立体声湿响应。位置相对于房间最小角，以米为单位，面反射振幅顺序为 −X、+X、−Y、+Y、−Z、+Z。镜像总阶数 1–12，听者朝 −Z。直达声到达时为时间零，响应不含直达声。烘焙结果只对指定听音点和声源有效。C 先传 NULL 和 0 查询样本数，再用对应容量写入。卷积接入和分区延迟见[卷积混响](spatial/CONVOLUTION.md)。

```sh
cargo run -p kokoro-engine --example bake_room -- booth.wav
cargo run -p kokoro-engine --example bake_room -- hall.wav 48000 6 12 4.6 6 3 1 2 6 1.55 4 0.6 0.6 0.4 0.5 0.7 0.5
```

第二条命令依次指定采样率、阶数、尺寸、声源、耳朵和六个面。输出使用新文件，已有路径会被拒绝。
