# 高级空间音频（Rust 核心）

第三人称游戏可用摄像机决定左右声像，用玩家位置决定距离和 Doppler。分屏时，最多四个视角合成一份单声道或立体声输出。每个 Voice 仍只读一次音源，共用一个播放游标。

未配置时沿用原来的单 Listener、零速度、无遮挡、无区域发送。`PlayOptions::at_position` 或 `on_emitter` 启用空间化；无位置的声音不经过这些区域。默认朝向为 −Z，向上为 +Y，右侧为 +X，位置用米、速度用米/秒。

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
- 沿用 `doppler_pitch` 的径向相对速度近似，声速 343 m/s，倍数限于 `[0.5, 2]`。单视角直接用该倍数；多视角按 `weight * 遮挡后声像前增益²` 加权，全部无声时用 1。与已有音高和 RTPC 相乘后，最终速率限于 `[0.01, 16]`。内存 PCM、流式读取、`PlayFromElapsedTime` 虚拟推进都使用该速率；迟到 `CatchUp` 仍限于内存 PCM，按接纳时速率补算，不回放历史姿态。
- 自定义曲线：`AttenuationModel::Curve(AttenuationCurve::new(&[(0.25, 0.6), (0.75, 0.1)]).unwrap())`，赋给 `SpatialConfig.attenuation` 再传入 `EventDefinition::with_spatial`。横坐标是 `min_distance` 到 `max_distance` 的归一化距离，纵坐标是 `[0,1]` 线性增益。隐含端点 `(0,1)` 和 `(1,0)`，最多六个严格递增的内部点，分段线性插值；非法点返回 `None`。旧模型继续可用。Rust 对 `AttenuationModel` 的穷举匹配需补 `Curve` 分支。

## 遮挡与区域边界

`EngineControl::set_emitter_occlusion(id, slot, Occlusion { sample_frame, amount })` 仅消费宿主测量结果。每个 Emitter 的 0–3 号 Listener 槽各自记录最新采样帧。帧号取检测开始时的 `sample_position()`；未来帧拒绝入队，更早的结果在渲染侧忽略，同帧按命令顺序覆盖。时间戳用于排序，命令仍在内部块边界生效。`amount` 在 `[0,1]`，线性透射增益为 `1 - amount`，同时影响干声和区域发送。没有自动过期；恢复通视、换人复用槽位、瞬移后需要提交新测量或显式清零。销毁 Emitter 后 Voice 停在最后位置，解除速度和遮挡跟踪。引擎不做射线检测、频率相关吸收、绕射或传播延迟。

`set_reverb_zones(return_bus, zones)` 整组替换最多 `kokoro_engine::MAX_REVERB_ZONES`（8）个球形区域。每个 Voice 用自己的**发声点**计算 `ReverbZone::send_at`，同一干声 Bus 下的角色可以分别处于室内外。要求 `0 ≤ inner_radius < outer_radius`、`send ∈ [0,1]`。内圈全量，外圈为零，过渡带使用三次 smoothstep，两端斜率为零；重叠时取最大值。向同一返回 Bus 提交空数组可平滑撤销发送，已有混响尾音由返回 Bus 继续处理。

**发送位置在 Voice 效果之后、干声 Bus 之前。** 干声 Bus 的音量、Mute 和效果只作用于干声路径。将两条路径接到同一父 Bus 可一起控制；Solo 遵循各自的 Bus 图。返回 Bus 必须已创建且不能是 Master，直接路由到返回 Bus 的 Voice 不再重复发送。区域共用一个返回 Bus，需要宿主自己挂纯湿效果；更换返回 Bus 会立即换路，建议先在旧 Bus 上清空区域并等淡出结束。区域设置独立于普通 Bus Send 和快照。

## 平滑、实时约束与验证

首次混音直接采用当前空间目标；此后左右增益、Doppler、湿声量以 5 ms 线性过渡，重复目标不重启。管理模式按同一组目标估计声像前增益、干声和湿声路由，下降时投影包络，按越阈帧拆块。虚拟恢复按当前目标评分，避免冻结的旧增益阻止恢复。估算不分析素材样本、声道抵消或效果器实际输出。

监听数组和曲线有固定上限；发声点速度和遮挡表在引擎创建时预留，更新复用原有有序表。区域数组在控制侧准备，替换后的旧数组通过垃圾队列回收。湿声复用干声已消费的 Voice 缓冲区。设备回调路径不申请、扩容或释放堆内存，不加锁、不读文件；`render_planar_offline` 仅供离线验证，允许等待流数据。

```sh
cargo test --locked -p kokoro-spatial -p kokoro-engine
cargo fmt --all -- --check
cargo clippy --locked -p kokoro-spatial -p kokoro-engine --all-targets --all-features -- -D warnings
```

- `kokoro-spatial/tests/scene.rs`：曲线节点与距离、分屏功率和音高、球壳边界。
- `kokoro-engine/tests/spatial_audio.rs`：48 kHz，1/64/257 帧分块，转镜头、分屏、瞬移、乱序遮挡、虚拟时钟和恢复、迟到起播、湿声独立路由与尾音、内存和流式变速 PCM 对照、参数校验及队列背压。第 37 帧全遮挡时，零交接淡化的循环在第 277 帧虚拟化。
- `kokoro-engine/tests/realtime.rs`：跟踪分配、扩容和释放，覆盖四视角、八区域、变速、遮挡虚拟化/恢复、区域数组替换、效果处理及销毁发声点。

暂未接入 HRTF。当前实现支持等功率立体声；双耳卷积需要来源与许可明确的 HRIR 数据、按真实槽预算的滤波历史、方向切换和尾音测试，并需实测设备延迟与耳机听感。此次未验证独立多设备输出、真实声卡、人工听音、长时间压力、跨平台或 C/Godot 接口。
