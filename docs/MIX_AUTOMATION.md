# 动态混音与 Bus 自动化（0.5）

在 Rust 控制端用一个全局 RTPC 同时驱动多个 Bus 效果实例和 Send。渲染端在内部块开始时按 FIFO 处理命令，过渡按采样帧推进。没有绑定时，原有 Voice RTPC、Bus、快照和混音层的用法不变。

## 示例：水下、战斗和对白

```rust
use kokoro_dsp::{Biquad, Reverb};
use kokoro_engine::{BusRtpcBinding, BusRtpcTarget, EngineControl, EngineError};

fn setup(c: &EngineControl) -> Result<(), EngineError> {
    let music = c.create_bus("Music", None)?;
    let wet = c.create_bus("WaterReturn", None)?;
    let index = c.add_bus_effect_with_id(music, Box::new(Biquad::low_pass(16_000., 0.707)))?;
    c.add_bus_effect(wet, Box::new(Reverb::new(0.5, 0.5, 1.).with_dry(0.)))?;
    c.set_bus_send(music, wet, 0.)?;
    c.save_snapshot("base")?;
    c.set_user_volume(music, 0.5)?;

    for (target, from, to) in [
        (BusRtpcTarget::FilterFrequency { bus: music, index }, 16_000., 800.),
        (BusRtpcTarget::FilterQ { bus: music, index }, 0.707, 1.1),
        (BusRtpcTarget::SendGain { source: music, target: wet }, 0., 0.75),
    ] {
        c.bind_bus_rtpc(BusRtpcBinding::new("depth", target, 0., 1., from, to))?;
    }
    Ok(())
}
```

把音乐事件路由到 `Music`。游戏按场景变化调用下列方法，保留每个 `push_mix_state` 返回的 ID，离开对应场景时单独撤销：

```rust
let music = c.bus_id("Music").unwrap();
c.set_rtpc("depth", 1.)?;                              // 入水，三个目标同一条命令
let combat = c.push_mix_state(&[(music, 6.)], 80.)?;   // 战斗音乐 +6 dB
let speech = c.push_mix_state(&[(music, -12.)], 15.)?; // 对白期间音乐 -12 dB
c.apply_snapshot("base")?;                            // 保留玩家音量、两个层和当前水深
// 后续游戏帧：允许任意顺序离开
c.pop_mix_state(combat, 120.)?;
c.clear_rtpc("depth")?;
c.pop_mix_state(speech, 60.)?;
```

每次调用单独提交。在渲染之前连续提交进入和退出命令，可能听不到中间状态。多个绑定可提前装好，再用一次 `set_rtpc` 激活。

## 参数归属与回落

- `BusRtpcBinding::new(name, target, input_min, input_max, output_min, output_max)` 要求名称为 1–32 字节、输入端点有限且严格递增。输入夹到区间后线性映射；允许输出反向或恒定。所有输出端点必须在下表范围内。

  | `BusRtpcTarget` | 目标及范围 |
  | --- | --- |
  | `FilterFrequency { bus, index }` | `lowpass` / `highpass` 的 `frequency`，20–20,000 Hz；Biquad 还会限制到采样率的 0.45 倍 |
  | `FilterQ { bus, index }` | 同一类效果的 `q`，0.1–20 |
  | `SendGain { source, target }` | 已配置的推子后 Send，线性 0–16 |

- `bind_bus_rtpc(binding)` 以 `(名称, 目标)` 为键，重复绑定替换映射。每个目标最多 `EngineConfig::max_rtpcs` 条绑定。滤波按 `add_bus_effect_with_id` 返回的插入索引定位；检查效果名、参数描述和可恢复的有限基础值。绑定本身不占用全局值槽。
- 只使用显式 `set_rtpc` 的全局值，支持先设值再绑定。对象、实例覆盖只影响相应 Voice。一个名称可以同时驱动 Voice 和 Bus。`clear_rtpc(name)` 释放全局值槽、保留绑定；无局部覆盖的 Voice 重新读到零。显式设为零仍参与 Bus 优先级比较。
- 每个目标单独选取最高优先级的有效绑定。用 `.with_priority(i16)` 指定，默认 0，同级取最近绑定的那条。写入值不改变同级顺序。`unbind_bus_rtpc(name, target)` 删除该绑定，未知绑定报错。解绑或清除值后，下一条有效绑定接管；没有有效绑定时回到最新基础值。
- 手动 `set_bus_effect_param_at`、按名设参、`set_bus_send` 和恢复快照均可更新基础值。生效中的 RTPC 继续覆盖它。`save_snapshot` 记录基础值，不捕获 RTPC、绑定、玩家音量、混音层、旁路或 DSP 历史。移除 Send 或恢复缺少该边的快照时释放路由槽，原绑定休眠。再次建立同一条边时直接使用当前有效值。RTPC 更新不会创建路由。
- 各混音层在效果前乘入，各自保留过渡时长；`set_user_volume` 在效果后作用于直达和 Send。Send 已有边以 5 ms 线性过渡，新边直接使用目标增益。Biquad 在两个固定滤波器间交叉淡化 5 ms。淡化期间只保留最近的目标；回到当前系数对应的参数时保留历史，不额外启动淡化。

## 旁路、尾音和路由

`set_bus_effect_bypass(bus, index, bypass, fade_ms)` 在同一个效果的输入与输出间线性交叉淡化。`true` 切到干声，`false` 恢复效果；时长须有限且非负，零立即切换。重复相同目标不会重启未完成的淡化，传零可以立即结束。旁路期间效果仍接收输入，参数与尾音继续推进，恢复时能听到当前历史。Mute/Solo 在效果后门控，均不会冻结效果。要让返回总线自然收尾，降低或移除源 Send，保持返回效果启用；直接旁路返回效果会隐藏它的湿声。

`replace_bus_sends(&[BusSendState { source, target, gain }, ...])` 一次替换全部 Send，空切片清空。单条增删仍可用 `set_bus_send` 和 `remove_bus_send`。整批替换和 `apply_snapshot` 在控制端用 `kokoro_mixer::RoutingPlan::compile` 合并父级依赖、验证最终图并排序；因此能在满槽时直接反转边。拒绝未知 Bus、Master 发出、自环、重复、超容量、父级或 Send 形成的环，以及非有限或负增益。与单条写入一致，基础增益超过 16 时截到 16。

渲染端在块边界用 `Mixer::apply_prepared_routing` 核对 Bus 布局，再按源和目标保留原有平滑进度。底层计划要求从 Master 0 起连续编号、父级先于子级；引擎创建的 Bus 满足此约束。快照早于新增 Bus 时，保留新 Bus 和父级，但清除快照未记录的 Send。图切换不会重建效果链。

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
| `Balanced = 1`（默认） | 沿用 33 点对称抗混叠滤波及线性插值。分数倍速共享两相邻窗口的采样和系数；整数位置只算一次滤波 |
| `High = 2` | 64 点 Blackman 窗 sinc，按速率与分数相位双线性插值系数。减速也处理分数位置，改善通带和镜像抑制 |

首次选择 High 时控制线程构造共享只读系数表（241 个速率节点 × 33 个相位节点 × 64 个系数，约 1.94 MiB），可提前预热。渲染端只访问已准备好的表。三档都不增加输出帧数。首尾、Seek 后或实时流式前瞻不足时，没有完整窗口的采样回落到线性插值。离线渲染会等待流式输入。已回绕的短循环只重复循环内样本。切档不跨档淡化，建议在加载或过场时切换；固定长度滤波器的阻带衰减随速率和频率变化。

48 kHz 立体声 WAV，左声道 18 kHz、右声道 1 kHz，输入振幅 0.25。`resampling.rs` 在稳定区间取 5,760 帧测单频振幅。PCM 和流式结果在下列精度相同：

| 档位 | 1.5 倍：21 kHz 混叠 | 1.5 倍：1.5 kHz 通带 | 0.75 倍：13.5 kHz 通带 | 0.75 倍：22.5 kHz 镜像 |
| --- | ---: | ---: | ---: | ---: |
| Linear | 0.1728262 | 0.2497112 | 0.1582630 | 0.0600142 |
| Balanced | 0.0003037 | 0.2497055 | 0.1582630 | 0.0600142 |
| High | 0.0000220 | 0.2499793 | 0.2499945 | 0.0000079 |

### 分数倍速实测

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

- 校验、优先级选择、目标计算与批量路由编译在控制侧。提交失败（包括 `CommandQueueFull`）不更新控制镜像，可在队列恢复后重试。每次 RTPC 写入只占一个普通命令槽，最多三个变更目标直接存入命令。更多目标和批量路由计划由控制端分配，渲染后交回垃圾队列。宿主需持续调用 `maintain()`，否则回收积压时会暂停消费命令。
- 渲染使用预分配的旁路缓冲、增益包络和路由查表空间。内置路径不做堆操作、加锁或 I/O。自定义效果仍需遵守 `AudioEffect` 的实时契约。旁路不节省效果计算量。
- 此处说明 Rust API。支持按块提交的线性全局映射；未增加采样帧预约曲线、任意插件参数自动化或动态修改父级。

## 自动验证

```sh
cargo test --locked -p kokoro-engine -p kokoro-dsp -p kokoro-mixer -p stress-test
cargo test --locked --release -p kokoro-engine --test latency --test resampling --test realtime
cargo fmt --all -- --check
cargo clippy --locked -p kokoro-engine -p kokoro-mixer -p kokoro-dsp -p stress-test --all-targets --all-features -- -D warnings
```

- `kokoro-engine/tests/mix_automation.rs`：水下、战斗、对白 6 × 6 种进入及撤销顺序；快照和玩家音量；优先级、清除、解绑与休眠；单槽背压；整批反转路由；脉冲尾音；旁路、Mute、Solo；同名 Voice 与 Bus 参数隔离。每 37 帧重设滤波和 Send 的扫频测试，按 1、64、257、512 帧内部分块逐样本对照手动设参。
- `kokoro-engine/tests/latency.rs`：脉冲验证分组、嵌套、Send、旁路与重排，1/7/64/257 帧分块对照，创作回声、计划及总驻留预算、队列回滚和回收。
- `kokoro-engine/tests/resampling.rs`：三档频谱、切档前后游标、流式环回绕、短循环、分块和 EOF。`source.rs` 对照优化前的两次独立卷积，验证 Balanced 结果逐样本相等。
- `kokoro-engine/tests/realtime.rs`：五目标 RTPC、旁路、快照、整批替换、回收堵塞及恢复、延迟线重编译和三档 PCM/流式切换，统计回调内分配、扩容和释放。
- `kokoro-dsp/tests/automation.rs`：同一块取消参数变化后脉冲尾音保持一致。`kokoro-mixer/src/routing.rs`：布局不匹配时原路由和估算保持不变，重排槽位时继续原有淡化。
