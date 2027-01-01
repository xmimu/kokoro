# 运动、近场与单声部诊断

世界坐标按米计，速度为世界坐标系下的米/秒。宿主用 `set_emitter_motion` 和 `set_listener_motion` 提交姿态及速度，多视角用 `set_listeners` 中的 `SpatialListener.velocity`。若摄像机和衰减参考点分离，请传参考点速度。瞬移时两端各自显式传零速度，或使用清零速度的 `set_emitter_position`、`set_listener`。引擎不从位置差估算速度，也不外推位置。

## 多普勒

`EngineControl::set_motion_config(MotionConfig { speed_of_sound: 343., near_radius: 0.5, dominant_only: false })` 给出默认值。声速允许 1–20000 m/s，近场半径允许 0–100 m。非法配置在控制端拒绝。对从参考点指向声源的单位向量 n，目标倍速为

```text
max(0.01 c, c + dot(listener_velocity, n))
-----------------------------------------
max(0.01 c, c + dot(source_velocity, n))
```

结果限于 0.5–2。近场内以距离除以半径得到 t，再以 t²(3−2t) 从 1 插值到限幅后的倍速。半径零关闭软化。重合、等速或任一端速度超过 4 倍声速时均回到 1。超速保护不能识别较小的错误速度。近场处理只影响多普勒，不改动实测 HRIR。

单视角使用自己的倍速。多视角共享一个播放时钟，按权重乘以透射和距离衰减后声像前增益的平方加权，或用 `dominant_only` 仅采用贡献最大的视角。同分取较小槽号，所有视角都无声时多视角倍速为 1。倍速与音高控制相乘，最终速率限制为 0.01–16，播放过程中沿用 5 ms 速率平滑。独立计算可调用 `kokoro_spatial::spatialize_motion`。

## 诊断

用 `control.probe_motion(Some(voice))?` 选一个空间声部，`control.motion_sample()` 读取最近渲染片段，`probe_motion(None)` 停用。单个探针通过原子快照发布，不累计历史。暂停、虚拟、无实际渲染或读取与更新冲突时可以返回空。读者应用 `voice` 和 `frame` 去重，也要允许遗漏中间片段。

- `frame`、`frames` 为片段起点和渲染帧数。`render_ns` 只计该声部的源读取、处理与双耳渲染，不能代表整个回调耗时。
- `listener` 从零开始，表示主导视角，`distance` 取该视角的参考距离，`pitch` 为多普勒目标值。保护位 `flags` 的 1、2、4 分别表示近场、限幅、速度或距离异常。
- `requested` 和 `selected` 分别为请求档和实际选择的目标档，交叉淡变中仍可混入上一档。0–5 分别为 Auto、Pan、Parametric、HrtfLow、HrtfMedium、HrtfHigh。
- `reason` 的 0–5 分别为按请求选档、未启用双耳、双耳名额不足、抽头预算不足、自适应降档、使用参数模型库。

C 使用 `kokoro_engine_set_motion_config`、`kokoro_engine_set_listeners`、`kokoro_engine_set_emitter_motion`。将句柄传给 `kokoro_engine_probe_motion`，传 0 停用。`kokoro_engine_motion_sample(engine, &sample)` 返回 1 表示成功，0 表示暂时无样本，负数表示错误。

## 复跑

```sh
cargo run --release -p kokoro-engine --example motion_pass
cargo test -p kokoro-engine -p kokoro-spatial --test motion --test realtime --test spatial_audio --test scene
```

Apple M5 Pro、macOS arm64、48 kHz、每段 200 帧、参数双耳，双视角迎面与擦肩后切单视角传送。每阶段统计含首段，切换次数不跨阶段累计。

| 阶段 | 段 | 目标倍速范围 | 近场段 | 主导视角切换 | 单声部 p95 / max (ns) |
|---|---:|---|---:|---:|---|
| 迎面 | 240 | 1.002934–1.042116 | 8 | 0 | 16791 / 34750 |
| 擦肩 | 240 | 0.963109–1.034277 | 28 | 1 | 13834 / 20375 |
| 传送 | 24 | 1–1 | 0 | 0 | 7042 / 10791 |
