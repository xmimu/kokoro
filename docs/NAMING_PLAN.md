# 0.7 前置 A · 游戏输入与混音命名计划

**已在 0.7 开发版完成本地联调，尚未发版。** 下表以 0.6.1 为对照。实现见 [API](API.md) 和 [C 头文件](../crates/kokoro-ffi/include/kokoro.h)，验收记录见[测试与验证](TESTING.md)。后续的[日志与诊断](DIAGNOSTICS_PLAN.md)也已接入开发版。

## 设计决定

游戏通过 **Parameter（参数）** 传入连续数值，例如车速。通过 **Selector（选择器）** 传入离散选项，例如路面材质或战斗阶段。输入如何影响声音，由参数映射或选片条件定义。保留 Event、Bank、Clip、Voice、Bus、Snapshot 等通用术语。

| 0.6.1 | 开发版名称 | 职责 |
| --- | --- | --- |
| RTPC | Parameter | 保存和更新数值，支持按作用域覆盖与清除 |
| RTPC Binding | Parameter Mapping | 将输入映射到 Voice 或 Bus 属性，定义曲线、合成方式与平滑 |
| Switch | Selector | 选片时按单次触发、对象、全局的顺序查值 |
| State | Selector，条件指定 `GlobalOnly` | 选片时仅读取全局值，不引入独立的 Mode |
| Mix State | Mix Layer（混音层） | 一次可加权、淡变、独立撤销的混音调整 |
| Snapshot | Snapshot（快照） | 以名称保存可重复使用的基础混音配置 |

命名调整限于以上概念。`InstanceState`、`BusSendState`、`max_event_states` 等仍表示运行时状态或数据记录。`SelectionMode` 仍表示随机、顺序等选片算法。音乐容器中的 Layer 表示同时发声的内容，混音层统一写作 Mix Layer。

## 作用域与时序

### Parameter

- Voice 从实例、对象、事件、全局依次查找首个有效值。清除覆盖后回落到上一级的**最新值**。零是有效输入，全部缺失时该映射不参与计算。Bus 自动化继续只读全局参数。
- 单次触发可带入初值，播放期间可继续更新。保留现有曲线、平滑、批量更新和失败回滚语义。拒绝非有限值，事件或实例引用未绑定参数时整批失败。

### Selector

把 Clip 的两组条件合为 `selector_requirements`。每条记录包含 `name`、`value` 和 `scope`，作用域属于**读取条件**。全局只有一张选择器表，同名写入更新同一个值。对象覆盖和单次触发覆盖各自独立。

| 条件作用域 | 查找顺序 | 例子 |
| --- | --- | --- |
| `Inherited`（默认） | 单次触发 → 对象 → 全局 | `Surface = Wood`，允许角色或某一步临时改变材质 |
| `GlobalOnly` | 只读全局，即使局部存在同名值也忽略 | `Gameplay = Combat`，全局未设置时条件不成立 |

1. 每条条件先取值再比较。高优先级的值不匹配时，不继续向下查找。所有条件都满足的 Clip 才参与选片。没有候选时保留 `Rejected(Conditions)` 诊断。
2. 提交播放或预约时确定选片。随后修改选择器只影响新提交，不重选已预约或已播放的 Clip。单次覆盖随此次提交结束，不写回对象。
3. 名称和值沿用 1–32 字节 UTF-8 限制。同一 Clip 对同一名称和作用域要求不同值时，注册和离线检查都报错，指出事件、Clip 索引及字段。旧 Switch 与 State 若在示例中同名但含义不同，直接改成两个可辨认的名称。
4. 用 `max_selectors` 替代 `max_switches` 和 `max_states`，分别限制全局、单个对象和单次提交的键数。对容量边界验证新增、覆盖和清除，失败时保留原值。数值参数容量统一叫 `max_parameters`。

## 混音边界

以进入战斗为例，`Gameplay = Combat` 参与选片。游戏可以同时推入 `BattleMix` 快照层。退出战斗时只撤销该层，水下、对白等独立调整和玩家音量继续生效。单独写入选择器不会改推子、切换快照或启动音乐。未来若支持条件联动，由规则引用对应的混音或音乐操作。

| 操作 | 含义 |
| --- | --- |
| `save_snapshot` / `apply_snapshot` | 保存或恢复基础推子、静音、独奏、Send 和已跟踪的效果参数。玩家音量、运行中的混音层和 DSP 历史不进入快照 |
| `push_snapshot` | 冻结快照中的绝对推子值，按优先级和权重混合，返回 `MixLayerId`。不切换路由、静音、独奏或效果参数 |
| `push_mix_layer` | 为指定总线叠加相对 dB 调整，返回 `MixLayerId` |
| `set_mix_layer_weight` / `pop_mix_layer` | 通过句柄调整或撤销上述任一层，支持独立淡变 |

保持[当前混音顺序](mixing/MIX_AUTOMATION.md#053-快照叠加前瞻与主输出测量)。快照是可复用的配置，每次推入都产生独立句柄。

## 接口与数据改动

以下使用 Rust 接口名。C 函数保留 `kokoro_engine_` 前缀，Godot 通过 `AudioManager` 使用同一组动词。

| 0.6.1 入口或字段 | 开发版 |
| --- | --- |
| `set_rtpc`、`clear_rtpc`、`set_object_rtpc`、`clear_object_rtpc` | `set_parameter`、`clear_parameter`、`set_object_parameter`、`clear_object_parameter` |
| `set_parameters`、`set_instance_parameter`、`clear_instance_parameter` | 保留现有命名和作用域语义 |
| `RtpcBinding`、`BusRtpcBinding`、`rtpc_bindings` | `ParameterMapping`、`BusParameterMapping`、`parameter_mappings` |
| `RtpcTarget`、`BusRtpcTarget`、`BusRtpcCurve`、`BusRtpcMode` | `VoiceParameterTarget`、`BusParameterTarget`、`ParameterCurve`、`ParameterOperation` |
| `bind_bus_rtpc`、`bind_bus_rtpcs`、`unbind_bus_rtpc` | `bind_bus_parameter`、`bind_bus_parameters`、`unbind_bus_parameter` |
| `set_switch`、`set_state` | 统一为 `set_selector`，提供 `clear_selector`。只读全局的约束写在 Clip 上 |
| `set_object_switch`、`clear_object_switch` | `set_object_selector`、`clear_object_selector` |
| `EventParameters.rtpcs`、`EventParameters.switches` | `parameters`、`selectors`。构造方法为 `with_parameter`、`with_selector` |
| `SwitchRequirement`、`StateRequirement` | `SelectorRequirement`，由 `SelectorScope` 决定读取范围 |
| `MixStateId`、`push_mix_state`、`set_mix_weight`、`pop_mix_state` | `MixLayerId`、`push_mix_layer`、`set_mix_layer_weight`、`pop_mix_layer` |

C 的 `post_event` 和 `schedule_instance` 在 `out_voice` 前增加可空的 `KokoroEventParameters` 指针。Godot 的 `post_event_with_inputs` 和 `schedule_instance_with_inputs` 接收选择器与参数字典。Inspector 用 `KokoroSelectorRequirement` 和 `KokoroParameterMapping` 两种资源分别描述条件和映射。

## 实施与验收

每步随实现更新调用方、示例、测试和使用文档。两个仓库按同一核心版本联调，直接替换旧接口和资源字段，不保留别名、旧格式读取或迁移工具。历史发布记录保留当时用语。

- [x] **核心和离线工具**。统一选片、定义校验、Bank 预检与 [audio_check](../crates/kokoro/examples/audio_check/batch.rs) 的条件解析。更新清单、探针、示例及基准。验证同一事件两名角色分别命中木板和金属，单次覆盖不串扰，全局限定忽略两级局部覆盖，预约后改值不改选片。
- [x] **Rust 与 C**。更新门面导出、配置、头文件、枚举、常量和调用程序。C 用带 Clip 索引、名称、值和作用域的条件列表表达复合条件，校验指针、长度和索引。用新头文件编译运行 [header.c](../crates/kokoro-ffi/tests/header.c)，对照 Rust 的选片、拒播、参数回落和混音结果。
- [x] **Godot**。更新 Manager、Inspector 资源、字段报错、Demo、导出包与脚本。C 和 Godot 补齐触发与预约时的局部输入，避免为单次覆盖临时改写对象。验证一条 Clip 同时匹配材质和全局战斗条件，坏资源报错保留原始索引。
- [x] **回归**。完成[本地联调](TESTING.md#07-前置-a-本地联调)，覆盖参数清除、批量回滚、快照层与 dB 层任意顺序撤销、玩家音量、跨块 PCM 与回调零分配。核对两个仓库的当前示例和文档，更新[术语表](GLOSSARY.md)与[中间件设计](MIDDLEWARE.md)。
