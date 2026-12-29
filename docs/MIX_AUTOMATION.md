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

渲染端在块边界用 `Mixer::apply_routing_plan` 核对 Bus 布局，再按源和目标保留原有平滑进度。底层计划要求从 Master 0 起连续编号、父级先于子级；引擎创建的 Bus 满足此约束。快照早于新增 Bus 时，保留新 Bus 和父级，但清除快照未记录的 Send。图切换不会重建效果链。

## 实时边界与限制

- 校验、优先级选择、目标计算与批量路由编译在控制侧。提交失败（包括 `CommandQueueFull`）不更新控制镜像，可在队列恢复后重试。每次 RTPC 写入只占一个普通命令槽，最多三个变更目标直接存入命令。更多目标和批量路由计划由控制端分配，渲染后交回垃圾队列。宿主需持续调用 `maintain()`，否则回收积压时会暂停消费命令。
- 渲染使用预分配的旁路缓冲、增益包络和路由查表空间。内置路径不做堆操作、加锁或 I/O。自定义效果仍需遵守 `AudioEffect` 的实时契约。旁路不节省效果计算量。
- 仅 Rust API。支持按块提交的线性全局映射；未增加采样帧预约曲线、任意插件参数自动化、动态修改父级、拓扑交叉淡化、路径延迟补偿或重采样质量档。旁路不补偿自定义效果的处理延迟，干湿叠加可能产生相位差。变速成本与质量档仍需专项基准。未改 Voice、空间、FFI 或 Godot 接口。

## 自动验证

```sh
cargo test --locked -p kokoro-engine -p kokoro-dsp -p kokoro-mixer
cargo test --locked --release -p kokoro-engine --test mix_automation --test realtime
cargo fmt --all -- --check
cargo clippy --locked -p kokoro-engine -p kokoro-mixer -p kokoro-dsp --all-targets --all-features -- -D warnings
```

- `kokoro-engine/tests/mix_automation.rs`：水下、战斗、对白 6 × 6 种进入及撤销顺序；快照和玩家音量；优先级、清除、解绑与休眠；单槽背压；整批反转路由；脉冲尾音；旁路、Mute、Solo；同名 Voice 与 Bus 参数隔离。每 37 帧重设滤波和 Send 的扫频测试，按 1、64、257、512 帧内部分块逐样本对照手动设参。
- `kokoro-engine/tests/realtime.rs`：五目标 RTPC、旁路、快照、整批替换、回收堵塞及恢复，统计回调内分配、扩容和释放。
- `kokoro-dsp/tests/automation.rs`：同一块取消参数变化后脉冲尾音保持一致。`kokoro-mixer/src/routing.rs`：布局不匹配时原路由和估算保持不变，重排槽位时继续原有淡化。
