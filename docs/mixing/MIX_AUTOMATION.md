# 动态混音与 Bus 自动化（0.5）

一个全局 Parameter 可以同时驱动多个 Bus 的音量、滤波器和 Send。渲染端在内部块开始时按 FIFO 处理命令，过渡按采样帧推进。没有绑定时，原有 Voice Parameter、Bus、快照和混音层的用法不变。

## 示例：水下、战斗和对白

```rust
use kokoro_dsp::{Biquad, Reverb};
use kokoro_engine::{
    BusParameterMapping, ParameterCurve, ParameterOperation, BusParameterTarget, EngineControl, EngineError,
};

fn setup(c: &EngineControl) -> Result<(), EngineError> {
    let music = c.create_bus("Music", None)?;
    let wet = c.create_bus("WaterReturn", None)?;
    let index = c.add_bus_effect_with_id(music, Box::new(Biquad::low_pass(16_000., 0.707)))?;
    c.add_bus_effect(wet, Box::new(Reverb::new(0.5, 0.5, 1.).with_dry(0.)))?;
    c.set_bus_send(music, wet, 0.)?;
    c.save_snapshot("base")?;
    c.set_user_volume(music, 0.5)?;

    c.bind_bus_parameters(&[
        BusParameterMapping::new("depth", BusParameterTarget::FilterFrequency { bus: music, index },
                            0., 1., 16_000., 800.)
            .with_curve(ParameterCurve::Logarithmic)
            .with_smoothing_ms(30.),
        BusParameterMapping::new("depth", BusParameterTarget::FilterQ { bus: music, index },
                            0., 1., 0.707, 1.1)
            .with_smoothing_ms(30.),
        BusParameterMapping::new("depth", BusParameterTarget::SendGain { source: music, target: wet },
                            0., 1., 0., 0.75)
            .with_curve(ParameterCurve::Power { exponent: 2. }),
        BusParameterMapping::new("depth", BusParameterTarget::Volume { bus: music },
                            0., 1., 0., -6.)
            .with_curve(ParameterCurve::Decibels)
            .with_mode(ParameterOperation::Multiply)
            .with_smoothing_ms(80.),
    ])?;
    Ok(())
}
```

把音乐事件路由到 `Music`。游戏按场景变化调用下列方法，保留每个 `push_mix_layer` 返回的 ID，离开对应场景时单独撤销：

```rust
let music = c.bus_id("Music").unwrap();
c.set_parameter("depth", 1.)?;                              // 入水，四个目标同一条命令
let combat = c.push_mix_layer(&[(music, 6.)], 80.)?;   // 战斗音乐 +6 dB
let speech = c.push_mix_layer(&[(music, -12.)], 15.)?; // 对白期间音乐 -12 dB
c.apply_snapshot("base")?;                            // 保留玩家音量、两个层和当前水深
// 后续游戏帧：允许任意顺序离开
c.pop_mix_layer(combat, 120.)?;
c.clear_parameter("depth")?;
c.pop_mix_layer(speech, 60.)?;
```

每次调用单独提交。在渲染之前连续提交进入和退出命令，可能听不到中间状态。多个绑定可提前装好，再用一次 `set_parameter` 激活。

## 0.5.1 曲线与批量绑定

`BusParameterMapping::new(name, target, input_min, input_max, output_min, output_max)` 默认线性覆盖，优先级 0，过渡 5 ms。名称占 1–32 个 UTF-8 字节。输入端点必须有限且严格递增。输入先夹到端点，再归一化为 `t ∈ [0, 1]`。两个输出端点 `a`、`b` 可以反向或相等。所有数值必须有限。

| `.with_curve(ParameterCurve::…)` | 计算和校验 |
| --- | --- |
| `Linear` | `a + (b - a) × t` |
| `Decibels` | 按 dB 插值后转为线性振幅 `10^((a + (b - a) × t) / 20)`。只用于音量或 Send 的 `Override`、`Multiply`，端点为 −120 至 +24 dB。需要完全静音时使用可达 0 的线性增益曲线。 |
| `Logarithmic` | `a^(1-t) × b^t`，两个输出端点必须严格为正。适合扫频。 |
| `Stepped { steps }` | 将区间分为 1–65,535 段，用 `floor(t × steps) / steps` 作线性映射。抵达输入上限才取最后一级。 |
| `Power { exponent }` | 用 `t^exponent` 作线性映射，指数必须大于 0。 |
| `Hermite { start_slope, end_slope }` | 单调三次 Hermite 插值。两端斜率以归一化坐标表示，范围均为 0–3。两端取 0 为平滑起止，取 1 等同线性。 |

曲线决定目标值，`.with_smoothing_ms(ms)` 决定听到新目标所需的时间。例中水深为 0.5 时，截止频率约 3578 Hz，Send 增益为 0.1875，音乐音量乘以 −3 dB 对应的 0.708。它们按各自的过渡时间变化。

`bind_bus_parameter(binding)` 注册单条。调用 `bind_bus_parameters(&[...])` 可用一个命令一次提交多条，按切片顺序增加或替换 `(名称, 目标)`。重复键取最后一条，保留其他绑定，空切片不入队。任何一条非法、目标不存在、超出每目标 `EngineConfig::max_parameters` 限制或队列已满，整批均不生效。绑定本身不占用全局值槽。

C 宿主可用 [kokoro.h](../../crates/kokoro-ffi/include/kokoro.h) 中的 `KokoroBusParameterMapping` 和 `kokoro_engine_bind_bus_parameters`。结构体全零初始化时 `smoothing_ms` 为 0，需要淡化时显式赋值。原单条入口仍使用线性覆盖和 5 ms。

## 参数归属与回落

| `BusParameterTarget` | 覆盖值与最终结果的范围 |
| --- | --- |
| `Volume { bus }` | 效果前的 Bus 音量，线性 0–16，支持 Master |
| `FilterFrequency { bus, index }` | 内置 `lowpass` 或 `highpass` 的 `frequency`，20–20,000 Hz。Biquad 还会限制到采样率的 0.45 倍。 |
| `FilterQ { bus, index }` | 同一类效果的 `q`，0.1–20 |
| `SendGain { source, target }` | 已配置的推子后 Send，线性 0–16 |

滤波器用 `add_bus_effect_with_id` 返回的插入索引定位。绑定时检查效果名、参数描述和可恢复的有限基础值。只使用显式 `set_parameter` 的全局值，也支持先设值再绑定。对象或实例的覆盖只影响相应 Voice。一个名称可以同时驱动 Voice 和 Bus。显式设为零仍参与计算。

每个目标独立解析 `.with_mode(ParameterOperation::…)`，按以下顺序合成。

1. `Override` 选取优先级最高的有效覆盖。用 `.with_priority(i16)` 指定优先级，同级按最近绑定决胜。写入值不改变顺序。没有覆盖时取最新基础值。
2. `Add` 累加所有有效偏移。偏移单位与目标相同，端点的绝对值不得超过该目标的上限。
3. `Multiply` 乘入所有有效倍率。线性倍率端点范围为 0–16。最后将总结果夹到目标范围。比如基础值 0.5，加 0.25，再乘 0.5，得到 0.375。

`clear_parameter(name)` 释放全局值槽并保留绑定，无局部覆盖的 Voice 退出该绑定。`unbind_bus_parameter(name, target)` 只移除指定绑定，未知绑定报错。两种操作都会重新合成其余有效绑定。全部失效后回到最新基础值。

手动 `set_bus_volume`、`set_bus_effect_param_at`、按名设参、`set_bus_send`、批量路由和恢复快照均可更新基础值。有效绑定继续参与计算。`save_snapshot` 只记录基础值，不捕获 Parameter、绑定、玩家音量、混音层、旁路或 DSP 历史。移除 Send 或恢复缺少该边的快照时释放路由槽，原绑定休眠。再次建立同一条边时直接使用当前有效值。Parameter 更新不会创建路由。各混音层在效果前乘入，各自保留过渡时长。`set_user_volume` 在效果后作用于直达和 Send。

### 过渡与同帧冲突

- 时长为 0–60,000 ms。一个目标共用一条过渡，所有有效绑定中优先级最高、同级最近绑定的那条决定时长。最后一个有效绑定退出时，用其时长回到基础值，后续手动调整恢复默认 5 ms。
- Bus 音量和已有 Send 按帧线性过渡，重定向从当前值出发。重复相同目标不会重启，改为零时长可立即结束。所有过渡按剩余帧数用双精度计算，避免小幅变化逐帧累加时越过目标。新 Send 直接采用目标增益。
- Biquad 和参数均衡器共用双精度二阶滤波计算，音频缓冲区仍为单精度。Biquad 在两套固定系数间交叉淡化。频率和 Q 共用一套系数，同一帧两者都变化时取较长时长。非零过渡期间仅保留最新请求，在当前淡化结束后逐帧接续。零时长可立即切换。处理前撤回同块内的参数变更不会重置滤波历史。第三方效果通过 `AudioEffect::set_param_smoothed` 可自行实现过渡，默认交给原 `set_param`。
- 渲染端在内部块边界按 FIFO 处理命令。需避免中间状态或部分成功时用一次批量绑定。批量绑定不包含全局值写入。

## 事件、对象与实例

```rust
let event = control.event_id("Engine").unwrap();
control.set_parameters(ParameterScope::Event(event), &[("rpm", Some(0.6)), ("boost", Some(1.))])?;
control.set_parameters(ParameterScope::Instance(ticket.id), &[("rpm", None)])?;
```

在注册事件时用 `ParameterMapping::new("rpm", VoiceParameterTarget::Pitch, 0., 1., 0.5, 2.).with_curve(ParameterCurve::Logarithmic).with_smoothing_ms(30.)` 配置映射。与 Bus 同样默认覆盖、优先级 0、5 ms，按声明顺序决胜。Gain、Pitch、Pan 的基础值依次为 1、1、0，范围 0–16、0.01–16、−1–1。仅 Gain 可以用 dB。先按名称取实例、对象、事件、全局中首个显式值，再按目标执行覆盖、加、乘。不参与的绑定不影响平滑，最后一项退出沿用上次生效的时长。首次发声直接采用目标。局部写入不影响 Bus。事件替换创建空作用域，旧声部继续用旧定义。终态实例拒绝写入。

每批一个作用域，数量及每个事件绑定数均受 max_parameters 限制。事件和实例只接受绑定名，对象可为后续播放预置值。重复键最后一次有效，非法项或队列满则整批失败。C 用 `kokoro_engine_set_parameters`，作用域 0/1/2 对应事件、对象、实例，clear 释放覆盖。C 绑定零初始化表示立即切换。

## 旁路、尾音和路由

`set_bus_effect_bypass(bus, index, bypass, fade_ms)` 在同一个效果的输入与输出间线性交叉淡化。`true` 切到干声，`false` 恢复效果；时长须有限且非负，零立即切换。重复相同目标不会重启未完成的淡化，传零可以立即结束。旁路期间效果仍接收输入，参数与尾音继续推进，恢复时能听到当前历史。Mute/Solo 在效果后门控，均不会冻结效果。要让返回总线自然收尾，降低或移除源 Send，保持返回效果启用；直接旁路返回效果会隐藏它的湿声。

`replace_bus_sends(&[BusSendState { source, target, gain }, ...])` 一次替换全部 Send，空切片清空。单条增删仍可用 `set_bus_send` 和 `remove_bus_send`。整批替换和 `apply_snapshot` 在控制端用 `kokoro_mixer::RoutingPlan::compile_smoothed` 合并父级依赖、验证最终图并排序；因此能在满槽时直接反转边。拒绝未知 Bus、Master 发出、自环、重复、超容量、父级或 Send 形成的环，以及非有限或负增益。与单条写入一致，基础增益超过 16 时截到 16。

渲染端在块边界用 `Mixer::apply_prepared_routing` 核对 Bus 布局，再按源和目标保留原有平滑进度。底层计划要求从 Master 0 起连续编号、父级先于子级；引擎创建的 Bus 满足此约束。快照早于新增 Bus 时，保留新 Bus 和父级，但清除快照未记录的 Send。图切换不会重建效果链。

## 独立侧链

```rust
control.set_sidechain(music, Some(Sidechain {
    source: dialogue, detector: Detector::Rms { window_ms: 10. },
    dynamics: Dynamics::Duck { depth_db: 6. }, threshold_db: -24.,
    attack_ms: 5., hold_ms: 50., release_ms: 120.,
}))?;
```

每个目标可接一个检测源。读取源经效果、玩家音量和 Mute/Solo 后的同帧输出，目标效果后、玩家音量前施加联动增益。检测边不传音频、不占 Send，也不做前瞻或额外时延补偿。两路效果延迟不同会反映到触发时间。源被门控时输入零，目标静音期间包络继续运行。与 Send、父级一起排拓扑序，拒绝环、Master 作源和非法参数。快照只替换音频边。相同配置重排保留历史，改配置重置包络，传 None 立即断开。

Peak 取声道最大绝对值，Rms 对声道平均功率作指数平滑后开方，窗口为正时间常数。超过阈值（−120 到 +24 dB）后，Duck 固定降低 0–120 dB，Compress 按 1–100 的 ratio 压缩超过阈值的 dB 部分。启动和释放为线性增益的指数时间常数，减弱衰减前保持指定帧数。时间上限 60000 ms，零立即生效。C 用 `kokoro_engine_set_sidechain`，NULL 断开。

`cargo test --locked -p kokoro-engine --test mix_automation` 覆盖 48 kHz 第 7 帧脉冲、48 帧保持、静音、Solo、环路、背压、1 ms 启动释放和跨块逐样本对照。

## 多段参数均衡

一个 `parametric_eq` 槽可串联 1–8 段，每段可选峰值、低架或高架。创建时整组检查，运行时按插入顺序从 1 编号。段数与类型在创建时确定。

```rust
use kokoro_dsp::{EqBand, EqKind, ParametricEq};
let eq = ParametricEq::new(&[
    EqBand { kind: EqKind::LowShelf, frequency: 160., q: 0.7071, gain_db: 6. },
    EqBand { kind: EqKind::Peak, frequency: 1200., q: 2., gain_db: -9. },
    EqBand { kind: EqKind::HighShelf, frequency: 6500., q: 0.7071, gain_db: 4. },
]).unwrap();
let slot = c.add_bus_effect_with_id(bus, Box::new(eq))?;
c.set_bus_effect_param_at(bus, slot, "b2.gain_db", -3.)?;
```

| 参数 | 可写范围 | 含义 |
| --- | --- | --- |
| `b1.frequency` | 20–20000 Hz | 峰值中心或架式中点，计算系数时最高取采样率的 45% |
| `b1.q` | 0.1–12 | 架式取 1/√2 时单调，更高的 Q 会出现谐振 |
| `b1.gain_db` | −24 至 +24 dB | 0 dB 稳态逐样本直通 |

越界、非有限值和不存在的段在控制侧拒绝。C 调用 `kokoro_engine_add_eq_effect` 传入 `KokoroEqBand` 数组，再用 `kokoro_engine_set_bus_effect_param_at` 写同名参数。效果槽索引从 0 开始。支持快照和旁路。各段左右声道状态独立，采用双精度二阶滤波，无额外缓冲延迟。每次重调在 5 ms 内交叉淡化两套滤波器，期间重复写入只保留最新目标。高增益叠加可能削波，试听时请留出余量。

运行 `cargo run --locked --release -p kokoro-dsp --example eq_sweep > sweep.csv` 可复测。每个频点先渲染 200 ms，再用后 200 ms 的正弦输出 RMS 与独立计算的理论值比较。44.1、48、96、192 kHz 各测 20 Hz 至 19 kHz 的 33 点，最大绝对误差小于 0.000001 dB。48 kHz 下，20、1200、19000 Hz 分别实测 +5.998、−8.994、+3.996 dB。示例采用上表中的单调架式 Q 和上面三段的初始增益。

## 指定汇合 Bus 的延迟补偿

```rust
let group = c.create_bus("MusicGroup", None)?;
c.set_bus_latency_compensation(group, 1024)?; // 允许每条路径最多 1024 帧
// 后续可动态增删 Send、追加 Bus 和效果、切换旁路或恢复快照。
c.set_bus_latency_compensation(group, 0)?;    // 撤销这一组的请求
```

默认关闭。`max_frames: usize` 是上限，实际延迟由路径决定。控制端从选定的 Bus 沿父子和 Send 的输入方向查找所有上游 Bus，逐个汇合点计算最迟输入。直达的 Voice 合成信号从零帧起算；每条 Bus 路径的输出时延等于最迟输入加上该 Bus 全部效果的 `AudioEffect::latency_frames()` 之和。每条父级边和 Send 边只补到接收端的最迟输入。例：两个子 Bus 处理延迟分别为 3 帧和 17 帧，则快支路补 14 帧，直接送入汇合点的信号补 17 帧。汇合 Bus 自己若有 5 帧处理延迟，该组最慢路径共 22 帧。

- 只计 Bus 效果在 `prepare` 后声明的固定处理延迟，参数变化期间应保持声明不变。创作回声、混响预延迟、HRTF 耳间差不纳入声明。补偿从 Bus 输入开始，不重排 Voice 内部效果、触发帧、结束通知或播放游标。源结束后，宿主需要继续渲染以输出延迟线中的声音。
- 旁路的干声按该效果的声明延迟持续推进，即使当前全湿也保留干声历史；切到旁路和恢复时干湿两路同帧到达。关闭补偿时保持原有即时干声。静音、Solo、零增益 Send 不改变图的处理时延，避免调音时信号来回移位。
- 多组可重叠，分别验证各自的上限。撤销一个请求仍保留其他请求覆盖的路径。独立组保持原时序；若两个组共享一个上游 Bus，它们接收同一个已经混合的 Bus 输出，分流后各边分别补偿。在 Master 启用会覆盖全图。
- 单组最多 65,536 帧。每份计划的直达、父级、Send、旁路延迟线总计最多 1,048,576 个双声道帧（8 MiB）；同一引擎包括准备中、已排队、当前和待回收计划共最多 4,194,304 帧（32 MiB）。这两个上限只计延迟线样本，单声道同样按双声道预留。超过任一上限返回 `CapacityExceeded("bus latency compensation")`。频繁切图时先 `maintain()` 回收退役计划，再重试。
- 变更预算、增加 Bus 或效果、修改路由和应用快照时，控制端先验证最终图和预算，准备延迟线，再用一条命令提交。校验失败、队列满或关闭时原图和预算不变。快照不保存补偿开关。切图保留目标和长度都未变化的延迟线历史；新增或改变长度的线从静音开始，移除的线不再输出，切图不做拓扑交叉淡化。需要避免播放途中改变路径长度时，可提前建立增益为零的 Send，只自动化增益。

## 运行时重采样质量

`c.set_resampling_quality(kokoro_engine::ResamplingQuality::High)?` 通过一条普通命令切换整个引擎的变速质量，下一内部块起同时影响已播放和新建的 PCM、流式 Voice，保留分数游标、环缓冲和采样历史。与素材导入和解码阶段的采样率转换独立。

| 枚举及数值 | 运行时处理 |
| --- | --- |
| `Linear = 0` | 两点线性插值，计算量最低；加速时不抗混叠 |
| `Balanced = 1`（默认） | 33–257 点对称抗混叠滤波及线性插值。分数倍速共享两相邻窗口的采样和系数；整数位置只算一次滤波 |
| `High = 2` | 64–512 点 Blackman 窗 sinc，按速率与分数相位双线性插值系数。减速也处理分数位置，改善通带和镜像抑制 |

首次选择 High 时控制线程构造共享只读系数表（按倍频程分四组，约 2.25 MiB），可提前预热。每个渲染器预分配 10 KiB 工作区，对高于 2 倍的连续 PCM 复用相同速率下的插值系数。原速附近采用平滑过渡，避免轻微的速度变化造成滤波器突切。三档都不增加输出帧数。首尾、Seek 后或实时流式前瞻不足时，没有完整窗口的采样回落到线性插值。离线渲染会等待流式输入。已回绕的短循环只重复循环内样本。切档不跨档淡化，建议在加载或过场时切换；阻带衰减随速率和频率变化。详见[0.25–16 倍速实测](RESAMPLING_VALIDATION.md)。

48 kHz 立体声 WAV，左声道 18 kHz、右声道 1 kHz，输入振幅 0.25。`resampling.rs` 在稳定区间取 5,760 帧测单频振幅。PCM 和流式结果在下列精度相同：

| 档位 | 1.5 倍：21 kHz 混叠 | 1.5 倍：1.5 kHz 通带 | 0.75 倍：13.5 kHz 通带 | 0.75 倍：22.5 kHz 镜像 |
| --- | ---: | ---: | ---: | ---: |
| Linear | 0.1728262 | 0.2497112 | 0.1582630 | 0.0600142 |
| Balanced | 0.0003037 | 0.2497055 | 0.1582630 | 0.0600142 |
| High | 0.0000220 | 0.2499793 | 0.2499945 | 0.0000079 |

### 分数倍速实测（历史版本）

Windows x64 / Rust 1.96.0 Release。对照 `95e6a2e` 与本次优化，使用同一台机器、32 路固定位置空间 PCM 循环、48 kHz 双声道、256 帧、预热 47 块，每轮统计 938 块。以下为三轮各指标的中位数，单位 µs；超时列合计三轮。基线使用原来的默认变速滤波。

| 倍速与档位 | 基线块均值 | 本次块均值 | 基线 p99 | 本次 p99 | 本次超时 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1.25 Balanced | 479.8 | 302.5 | 803.4 | 523.8 | 0 |
| 1.333 Balanced | 444.2 | 333.0 | 792.2 | 560.1 | 0 |
| 2 Balanced | 277.8 | 209.8 | 493.0 | 405.1 | 2 |
| 1.25 Linear | — | 78.1 | — | 114.0 | 0 |
| 1.25 High | — | 767.2 | — | 1056.1 | 0 |

1.25 和 1.333 倍的默认档块均值分别下降约 37% 和 25%。基线各轮均未超时；优化后 2 倍速第三轮超时 2/938，最慢块 9866.0 µs，仍通过工具的 1% 门槛。另用同一配置跑 128 路 1.25 倍速各一轮，Linear / Balanced / High p99 分别为 494.4 / 1543.4 / 3664.3 µs，三轮各 0/938 超时。这是离线 CPU 抽测，未计流式 I/O、真实声卡或 HRTF 消耗。

```sh
cargo run --release --locked -p stress-test -- --mode steady --voices 32 --block-size 256 --sample-rate 48000 --seconds 5 --spatial --pitch 1.25 --quality balanced
```

`--quality` 接受 `linear`、`balanced`、`high`，仅用于 `--mode steady`。复测基线时去掉该参数。

## 实时边界与限制

- 校验、Bus 目标计算与批量路由编译在控制侧，Voice 在渲染端按各自作用域计算。提交失败（包括 `CommandQueueFull`）不更新控制镜像，可在队列恢复后重试。每次 Parameter 写入只占一个普通命令槽，最多三个变更目标直接存入命令。更多目标和批量路由计划由控制端分配，渲染后交回垃圾队列。宿主需持续调用 `maintain()`，否则回收积压时会暂停消费命令。
- 渲染使用预分配的旁路缓冲、增益包络和路由查表空间。内置路径不做堆操作、加锁或 I/O。自定义效果仍需遵守 `AudioEffect` 的实时契约。旁路不节省效果计算量。
- Bus 和 Voice 使用相同的曲线。暂不支持按采样帧预约曲线、任意插件参数自动化或动态修改父级。

## 自动验证

```sh
cargo test --locked -p kokoro-engine -p kokoro-dsp -p kokoro-mixer -p stress-test
cargo test --locked --release -p kokoro-engine --test latency --test resampling --test realtime
cargo fmt --all -- --check
cargo clippy --locked -p kokoro-engine -p kokoro-mixer -p kokoro-dsp -p stress-test --all-targets --all-features -- -D warnings
```

- `kokoro-engine/tests/mix_automation.rs`：水下、战斗、对白 6 × 6 种进入及撤销顺序；快照和玩家音量；优先级、清除、解绑与休眠；单槽背压；整批反转路由；脉冲尾音；旁路、Mute、Solo；同名 Voice 与 Bus 参数隔离。六种曲线、同帧重绑、整批失败回滚、音量叠加和自定义过渡覆盖 1、37、64、257、512 帧分块。每 37 帧重设滤波和 Send 的扫频测试，按 1、64、257、512 帧内部分块逐样本对照手动设参。
- `kokoro-engine/tests/latency.rs`：脉冲验证分组、嵌套、Send、旁路与重排，1/7/64/257 帧分块对照，创作回声、计划及总驻留预算、队列回滚和回收。
- `kokoro-engine/tests/resampling.rs`：三档频谱、切档前后游标、流式环回绕、短循环、分块和 EOF。`source.rs` 对照优化前的两次独立卷积，验证 Balanced 结果逐样本相等。
- `kokoro-engine/tests/realtime.rs`：六目标批量 Parameter、旁路、快照、整批替换、回收堵塞及恢复、延迟线重编译和三档 PCM/流式切换，统计回调内分配、扩容和释放。
- `kokoro-dsp/tests/automation.rs`：同一块取消参数变化后脉冲尾音保持一致，频率与 Q 过渡共同生效，零时长可提前结束。`kokoro-mixer/src/routing.rs`：布局不匹配时原路由和估算保持不变，重排槽位时继续原有淡化。

## 0.5.3 快照叠加、前瞻与主输出测量

先用 `save_snapshot` 保存基础状态。调用 `push_snapshot("quiet", 10, 0.7, 500.)` 冻结该快照已有总线的绝对推子值，返回和普通混音层共用的句柄（共 64 个槽）。每帧从当前自动化推子开始，按优先级从小到大、同级从早到晚计算 `v += (snapshot - v) * weight`。之后叠加 dB 层和效果，玩家音量仍独立生效。用 `set_mix_layer_weight` 改目标、`pop_mix_layer` 撤销，各自指定毫秒数。完整替换用 `apply_snapshot`，叠加不切换静音、独奏、Send、效果参数或拓扑。

声部准入与路由诊断按相同顺序估算快照增益。淡化期间取每层剩余权重区间中较响的一端。权重稳定为 1 时，静音快照覆盖基础推子，避免无声事件抢占可听声部。

`Limiter::with_lookahead(0.9, 240)` 在 48 kHz 延迟 5 ms。检测端按整个前瞻窗口的最大值压低增益。峰值输出后开始指数释放，窗口中的后续峰值仍受保护。准备阶段为每帧前瞻额外分配 8 字节保存区间最大值，每帧最多更新 16 层。它限制采样峰值，插值峰值可能更高。要约束重建波形，在输出链末端选用 [`TruePeakLimiter` 的 16 倍检测](TRUE_PEAK.md)，此时 C 入口为 `kokoro_engine_add_true_peak_limiter`。先对汇合总线设置 `set_bus_latency_compensation`，预算至少覆盖最长串联延迟，旁路也保持延迟。离线渲染记得补尾。C 对应 `kokoro_engine_add_lookahead_limiter`、`kokoro_engine_push_snapshot` 和 `kokoro_engine_master_levels`。

`master_levels()` 读取最近内部块的 400 ms K 加权瞬时 LUFS（启动补零，静音下限 −120）与线性真峰值估计。单声道或左右声道能量相加，原采样与 24 抽头 Blackman 窗 sinc 的三个插值相位取最大，插值约晚 12 帧。轮询可能漏峰。全节目综合响度、双门限和全段峰值见[离线分析](PROGRAMME.md)。真峰值为插值估计，未经认证。运行 `cargo run -p kokoro-dsp --example master_levels` 检查四档采样率。
