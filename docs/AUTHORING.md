# Authoring、Bank 与编辑器规划

本文补充[路线图](ROADMAP.md)中的内容检查、制作数据、编译器和编辑器规划。当前已有运行时发布机制 `BankUpdate`（见 [MIDDLEWARE](MIDDLEWARE.md) 第 5 节）与 Godot 侧 `AudioEvent` / `AudioBank` 资源。下文的源项目与编辑器草案采用 0.7 的[命名计划](NAMING_PLAN.md)和[诊断设计](DIAGNOSTICS_PLAN.md)。

## 1. 目标与非目标

目标：

1. 将制作数据与运行时注册状态分离：源项目 → 校验与依赖图 → 版本化 `CompiledBank` → 运行时注册。
2. 编译产物不依赖 Godot，可在无 Godot 环境加载、验证和测试。
3. 校验、编译和诊断由宿主无关的 Rust 层实现，编辑器、CLI 与 CI 共用同一套规则。
4. 支持增量构建、显式删除规则、版本迁移与失败回滚；旧实例完成播放，新触发使用新定义。
5. 提供第一方编辑、试听、依赖检查与 Profiler 入口，诊断读取不阻塞音频线程。

非目标（沿用 ROADMAP）：DAW、完整第三方工程格式兼容、在线协作、网络音频同步、动态 DSP Graph 编辑器。0.8 不引入多轨音乐编辑；容器和音乐编辑随 0.7 能力之后再扩展。

## 2. 分层与所有权

```text
Authoring Source（文本、可版本控制）
   │  编辑器 / CLI / 脚本
   ▼
kokoro-bank：校验 + 依赖图 + 迁移 + 确定性编译
   │
   ▼
CompiledBank（不可变、带 schema/引擎版本、内容寻址）
   │  运行时加载
   ▼
EngineControl::begin_bank_update() → commit_bank_update()
```

| 层 | 内容 | 可变性 | 归属 |
| --- | --- | --- | --- |
| 源项目 | `Project`、事件、Bus、效果、参数、素材引用 | 可编辑、文本 | `kokoro-authoring` |
| 编译产物 | `CompiledBank`：已解析索引的定义与素材清单 | 不可变、确定性 | `kokoro-bank` |
| 运行时状态 | `RegisteredEvent`、选片序列、冷却记录、事件表 | 运行期可变 | `kokoro-engine` |

- 三者的分离原则见 [MIDDLEWARE](MIDDLEWARE.md) 第 5 节。
- 运行时只消费 `CompiledBank` 或已经构造好的 `EventDefinition`；游戏线程不遍历 DSP 图或编译源项目。
- 旧、新版本可并存：存量 `EventInstance` / Voice 持有旧定义与素材，新触发注册到新版本；删除与替换不产生悬垂引用。

## 3. 仓库与 Crate 归属

不新增顶层仓库：

```text
kokoro/（现有主仓库）
├── crates/
│   ├── kokoro-authoring/   # 源 schema、稳定 ID、校验、诊断
│   ├── kokoro-bank/        # CompiledBank 格式、编译、加载、迁移
│   └── kokoro-engine/      # 通过 BankUpdate 接收编译产物
├── tools/
│   └── kokoro-bankc/       # CLI：validate / build / inspect / diff / watch / migrate
└── ...

kokoro-godot/（已有独立仓库）
└── editor/                  # Godot EditorPlugin、Dock、试听
```

理由：

- `kokoro-authoring`、`kokoro-bank` 与引擎共享格式、容量与路由规则，必须在同一个 PR 和 CI 中同步演进，避免编译器与加载端约定漂移。
- 主仓库约束 `kokoro-engine` 及以下 crate 不依赖 `godot`（见 [ARCHITECTURE](ARCHITECTURE.md) 第 2 节），因此 Godot EditorPlugin 放在 `kokoro-godot`。
- 独立桌面编辑器在需求明确、需要独立发布节奏或独立技术栈时再拆 `kokoro-editor`，复用已发布的 authoring/bank crate。

## 4. 源项目模型（`kokoro-authoring`）

源格式使用文本（JSON/TOML 择一，或分文件项目），便于版本控制、diff 和 CI；不把 `.tres` 作为长期唯一真源，Godot `.tres` 作为导入/导出适配层。

建议字段（最终以 crate 类型为准）：

```text
Project
  schema_version: u32
  assets:        map<AssetKey, { path, hash, load_mode }>
  buses:         map<BusKey, { name, parent, volume, mute, sends, effects }>
  events:        map<EventKey, EventDesc>
  parameters / selectors: 定义
  snapshots / mix_layers: 定义
  budgets:       { voices, buses, effects, memory_bytes, streams, ... }

EventDesc
  stable_id / name / bus_key
  clips:         [ { asset_key, weight, volume, pitch, loop_region,
                     selector_requirements: [ { name, value, scope } ] } ]
  selection / concurrency / priority / spatial / fades / randomization
  parameter_mappings
```

约定：

- 每个事件、Bus、参数等使用**稳定 ID**（UUID 或稳定字符串 key）；显示名可改，引用不依赖显示名。
- Selector 条件的 `scope` 默认为 `Inherited`，需要限定全局值时写 `GlobalOnly`。校验器与运行时共用条件匹配规则。混音配置和映射独立定义，选择器只保存离散值。
- 素材引用用相对路径 + 内容 hash（或 key + revision）；同一素材在项目内共享一次解码/探测结果。
- 源模型保留语义引用（如 `bus: "SFX/Weapons"`），编译时解析为运行时索引/BusId；音频线程不做名称查找。
- 重复名称、未定义引用、并行数组长度不一致、循环范围非法、模式冲突、预算超限、Bus/Send 环等由校验器统一检查。

## 5. 编译产物（`CompiledBank`）与编译管线

编译流程：

```text
读取源项目
  → schema 校验与迁移（如需）
  → 构建依赖图与反向索引
  → 资源探测/引用解析（保持原始采样率，由运行时重采样）
  → 全量校验（含最终注册集合的预算）
  → 确定性序列化 → CompiledBank
```

实现要求：

- 固定魔数、`schema_version`、引擎兼容版本范围；不兼容时明确报错，不静默降级。
- 确定性：稳定排序、固定浮点精度、map 遍历顺序确定；同一源项目应产出字节一致的产物，便于缓存、diff 与回归测试。
- 内容寻址：素材按 hash 引用；增量构建只重建变化的定义与素材，并记录构建清单。
- 删除规则显式化：删除事件或素材在产物中体现为移除条目；未列出项是否保留由显式策略决定，不隐式保留。
- 迁移链：旧 schema → 新 schema 的逐级迁移，迁移失败停止编译。
- 产物可内嵌素材或外置素材清单 + 文件；加载器负责校验文件存在性、hash、预算和版本。
- 校验与诊断结构至少包含：错误码、severity、消息、源文件/字段定位（如 JSON pointer）、关联对象 key。编辑器与 `kokoro-bankc validate` 输出同一结构。

`kokoro-bankc` 命令：

| 命令 | 用途 |
| --- | --- |
| `validate` | 校验源项目；返回非零退出码供 CI 使用 |
| `build` | 生成 `CompiledBank`，支持增量与指定输出目录 |
| `inspect` | 查看产物版本、事件、素材、预算与依赖 |
| `diff` | 对比两份源或产物，列出增删改与预算变化 |
| `watch` | 监听源项目变化并增量重建，供编辑器或开发流程使用 |
| `migrate` | 将旧 schema 项目迁移到当前版本 |

## 6. 运行时接入

当前用 `begin_bank_update` → `BankUpdate::load_bytes` → `add_event` 组装批次。`validate_bank_update(&update)` 返回首错，`diagnose_bank_update(&update)` 收集多条诊断和并发收紧警告；两者都不发布。`commit_bank_update(update)` 会再次校验。`load_bytes` 和 `add_event` 的失败在组装时处理。

[audio_check](../crates/kokoro/examples/audio_check.rs) 支持单文件检查和 `--batch`。检查清单只描述本次检查需要的素材、事件、条件样例与负载。清单中的名称在单次检查内解析，暂不承诺稳定 ID、版本迁移或产物兼容性。正式工程、依赖图和 `kokoro-bankc` 仍在 0.8。宿主通过 Rust `poll_voice_trace` 或 C `kokoro_engine_poll_voice_event` 读取播放记录；用例见 [API](API.md#离线检查示例) 和 [测试记录](TESTING.md#04x-离线验收)。

接入约定：

- 加载 `CompiledBank` 时先离线校验产物完整性和版本，再构造 `BankUpdate`；全部通过后一次提交。
- 提交校验所属引擎、素材注册表、同名事件版本、引用身份、配置、事件容量与预算；任何失败回滚事件、选片状态和 ID。
- 提交后旧实例继续持有旧定义与素材直到结束；新触发使用新定义。按需创建的 Bus 是独立操作，批次失败时可能保留空 Bus（现有语义保持不变）。
- 热重载使用新 revision，不修改已发布产物；编辑器提示仍引用旧版本的实例数量。

## 7. 编辑器方案

### 第一阶段：Godot EditorPlugin（0.9）

在 `kokoro-godot` 仓库提供 `EditorPlugin` + Dock：

- 事件编辑器提供 Clip 表、选片、并发与优先级、Bus 路由、效果链、Parameter 映射、Selector 条件与作用域、Snapshot 和 Mix Layer。
- 素材导入：WAV/OGG/FLAC 拖入，波形显示与循环区间编辑。
- 试听：调用 GDExtension 的独立临时引擎或受控预览会话；支持单 Clip、事件触发、Bus/效果器调参、3D 声源与 Listener 预览。
- 保存时调用 `kokoro-bank` 校验/编译；运行中游戏可通过现有重载接口接收新 Bank。
- 依赖检查：素材/事件/Bus 的反向依赖与删除影响提示。
- Profiler 通过[宿主诊断分发](DIAGNOSTICS_PLAN.md)订阅日志和追踪，读取已发布的指标。沿 `AudioObjectId → EventInstanceId → VoiceHandle → Bus` 查看拒播、欠载、积压和预算。暂停录制时不影响游戏轮询与独立导出。
- UI 可用 GDScript，但校验、编译与序列化必须走 Rust 库，不在 UI 重复实现规则。

### 第二阶段：独立桌面编辑器（按需）

当需要服务非 Godot 宿主或独立发布时：

- 抽出 UI 无关的编辑核心（命令栈、撤销/重做、选择、预览会话管理、依赖索引），Godot 插件与独立编辑器共用。
- 候选技术栈：Tauri + Web 前端适合表单、波形、Diff 与插件生态；egui/iced 交付简单、单一 Rust 栈，复杂波形与 3D 预览成本更高。二选一，不先做纯 Web 在线编辑器。
- 技术栈与发布方式在启动第二阶段前单独决策，不在 0.8 阻塞范围。

## 8. 分阶段交付与验收

| 阶段 | 交付 | 验收 |
| --- | --- | --- |
| 0.4.x-A（随 0.6.0 交付） | `diagnose_bank_update` 和 `audio_check --batch` | 已覆盖越界循环、失效引用、选片、并发收紧与预算；预检保留注册表、ID 和选片进度 |
| 0.4.x-B（随 0.6.0 交付） | JSONL 导出、统一的宿主通知与实例预约 | 已覆盖同帧脚步的五种原因，消费者停顿时可继续渲染、读取终态和回收 |
| 0.8-A | `kokoro-authoring` 源 schema、稳定 ID、校验器与诊断 | 合法项目通过；重复名称、缺失引用、循环范围、模式冲突、路由环、预算超限均有可定位诊断；`kokoro-bankc validate` 可在 CI 运行 |
| 0.8-B | `kokoro-bank` 确定性编译与加载、`CompiledBank` 版本与迁移 | 同一源项目两次编译字节一致；无 Godot 环境可加载；旧 schema 可迁移；不兼容版本明确报错 |
| 0.8-C | 增量构建、删除规则、热更新接入 `BankUpdate` | 仅变化部分重建；损坏、过期、超预算或引用失效时回滚；旧实例完成且新触发使用新定义；资源和路由共同提交 |
| 0.9-A | Godot EditorPlugin：编辑、试听、依赖检查 | 编辑器修改可编译并热重载到运行中的演示工程；试听不依赖主游戏音频状态；保存失败保留旧版本 |
| 0.9-B | Profiler 与日志视图 | 从日志定位对象、实例、Voice 和路由，显示拒播、欠载、预算和数据缺口。暂停或断开分析器不影响其他订阅者、音频回调与实例终态 |
| 后续 | 独立桌面编辑器与容器/音乐编辑 | 在 UI 无关编辑核心稳定、且有多宿主需求后再定 |

## 9. 开放问题

- 源格式最终选型（JSON、TOML 或分文件目录布局）与文件组织方式。
- `CompiledBank` 是否内嵌素材、是否允许外部素材引用，以及发行包的默认策略。
- 素材导入是否引入转码/响度处理，或在 0.8 仅做校验与 hash（推荐沿用运行时重采样，导入只做校验与哈希）。
- 独立桌面编辑器的技术栈与是否需要 3D 预览。
- 编辑器插件与 `kokoro-godot` 的版本绑定方式，以及 EditorPlugin 的资源格式与 `.tres` 适配边界。

## 10. 相关文档

- [ROADMAP](ROADMAP.md)：0.7–1.0 版本范围与总验收。
- [MIDDLEWARE](MIDDLEWARE.md)：对象、实例、参数作用域、版本发布与 `.tres` 分离原则。
- [ARCHITECTURE](ARCHITECTURE.md)：分层、线程模型与宿主依赖约束。
- [STABILITY](STABILITY.md)：容量、预算、回滚与热重载契约。
- [API](API.md)：`BankUpdate` 与运行时接口。
