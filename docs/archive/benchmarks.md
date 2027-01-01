# 历史性能基准与压力矩阵

> 历史归档。保留最初负载、算法版本、硬件和失败样本。复测方法见[性能基准](../TESTING.md#负载与统计口径)。当前范围见[项目状态](../STATUS.md)。旧路径、版本号与“本轮”等措辞按记录时理解。

> 最新复测：2026-12-29，Windows x64
> 工具：`examples/stress-test`（按系统时钟模拟回调或离线渲染）。真实声卡与 Godot 的结果见[测试记录](progress.md)。
>
> 以下按平台和日期保留历史测量。不同平台、声源组合及工具链的耗时不能直接比较。

## 双耳与重采样联合抽测（2026-12-29）

Windows x64，Rust 1.96.0 Release，32 路空间 PCM 循环，1.25 倍速，内置参数双耳模型，48 kHz 双声道，256 帧。每档单独预热 47 块，再测 938 块。三组均在结束后清空 Voice，无丢命令。固定方向、内存音源，未计入第三方数据加载、持续转头或设备 I/O。

| 质量档 | 均值 (µs) | p99 (µs) | 最慢 (µs) | 超时 |
| --- | ---: | ---: | ---: | ---: |
| Linear | 178.7 | 315.0 | 2380.4 | 0 |
| Balanced | 393.1 | 507.5 | 705.8 | 0 |
| High | 834.5 | 1053.8 | 2212.5 | 0 |

```bash
cargo run --release --locked -p stress-test -- --mode steady --voices 32 --block-size 256 --sample-rate 48000 --seconds 5 --binaural --pitch 1.25 --quality balanced
```

`--binaural` 自动启用 `--spatial`，仅用于 `steady`。替换 `balanced` 为 `linear` 或 `high` 可复测。关闭双耳的三轮前后对照见[分数倍速实测](#分数倍速实测)：优化后 Balanced 1.25 倍速均值中位数降低约 37%，2 倍速第三轮有 2/938 块超时，未超过工具的 1% 门槛。

## 0.5 / 0.6 初次集成基线 `95e6a2e`：空间 PCM 变速（2026-12-29）

Windows x64，Rust 1.96.0 Release。`steady` 模式支持 `--pitch 0.01..16`，默认 1。以下按顺序运行，每组 32 路固定空间位置、双声道 48 kHz、256 帧，预热 47 块后统计 938 块。测量离线合成的内存循环，无设备、流式 I/O 或效果器。

| 倍速 | 均值 (µs) | p50 (µs) | p99 (µs) | 最慢 (µs) | 超时 |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 70.4 | 69.4 | 84.3 | 219.0 | 0 |
| 0.75 | 72.9 | 69.6 | 149.3 | 405.6 | 0 |
| 1.25 | 456.5 | 449.4 | 645.3 | 894.7 | 0 |
| 2 | 266.8 | 261.0 | 440.8 | 496.0 | 0 |

1.25 倍速均值约为原速的 6.5 倍。加速抗混叠路径在分数游标处需对两个相邻位置滤波再插值，2 倍速从整数起点推进可省去第二次滤波。Doppler 可能产生持续的分数速率，选择质量档前需继续测高并发、流式与频谱差异。此次未改动滤波质量或引入路径延迟补偿。

```bash
cargo run --release --locked -p stress-test -- --mode steady --voices 32 --block-size 256 --sample-rate 48000 --seconds 5 --spatial --pitch 1.25
cargo run --release --locked -p stress-test -- --mode managed --voices 256 --real-voices 32 --seconds 5 --block-size 256 --features
```

第二条命令另测托管移动与恢复，主负载 938 块 p99 192.5 µs、超时 0、回调堆操作 0、RSS +0.9 MB。两项均为短时抽检。

## 0.4 长时间测试（2026-12-29）

核心 `7e55d8229e6109036a9cc03b681cecc22c9a2423`，Windows 11 x64 26100，Intel Core i7-14700KF，Rust 1.96.0，Release。多个进程并行运行，部分时间与编译重叠。下表记录混合负载下的耗时，不能与单进程计时直接比较。每次渲染调用超过块时长记一次超时。验收要求超时率 ≤1%、RSS 增长 ≤32 MiB；实时流式另要求欠载为零且停止后归还全部会话和 PCM 环。

### 流式实时模拟

每组实际运行 600 秒，48 kHz 双声道，每块 256 帧，预算 5.333 ms。3 组共 337,500 块，**零欠载，3 次渲染超时**。停止后活跃数、流会话、环缓冲负载全部归零。

| 场景 | 解码上限（帧/秒） | 超时 / 块 | 最慢渲染 | RSS 变化 | 恢复平均 / p95 / 最大（ms） |
|---|---:|---:|---:|---:|---:|
| 32 路 WAV 持续播放 | 1,536,000 | 2 / 112,500 | 6.443 ms | −3.0 MiB | 无交接 |
| 32 逻辑 / 8 真实，默认带宽 | 1,536,000 | 0 / 112,500 | 4.379 ms | +1.2 MiB | 10.94 / 11.12 / 21.46 |
| 32 逻辑 / 8 真实，紧带宽 | 384,000 | 1 / 112,500 | 6.154 ms | +1.1 MiB | 62.09 / 79.81 / 96.18 |

两组虚拟化各完成 100 个六秒周期：批量降级、虚拟时停止和替换、恢复、Seek。每组虚拟化 924 次、恢复 800 次，命令错误、降级遗漏和回调分配操作均为零。恢复时间从发出批量恢复命令算到真实槽与流会话全部到位。紧带宽正好等于 8 路原速消费量，恢复 p95 比默认带宽多 68.69 ms。需要快速恢复的场景应预留解码余量。32 路同相 WAV 叠加的浮点峰值为 15.9985，仅用于内存吞吐测试，未送往声卡。

```bash
cargo run --release --locked -p stress-test -- --mode stream --voices 32 --sample-rate 48000 --block-size 256 --seconds 600
cargo run --release --locked -p stress-test -- --mode virtual --voices 32 --real-voices 8 --sample-rate 48000 --block-size 256 --seconds 600 --cycle-seconds 6
cargo run --release --locked -p stress-test -- --mode virtual --voices 32 --real-voices 8 --sample-rate 48000 --block-size 256 --seconds 600 --cycle-seconds 6 --stream-bandwidth 384000
```

### 离线持续负载

除特别注明外，以下每项渲染 10 分钟音频，48 kHz、256 帧。全部通过工具断言。超时反映耗时尖峰，是否会造成可闻断音还取决于设备缓冲和调度。

| 负载 | 超时 / 块 | 观测 |
|---|---:|---|
| `long` 256 路空间、DSP、路由与参数变化，**60 分钟音频** | 52 / 675,000 | 墙钟 386.34 秒，平均 572 µs，最大 14.77 ms。替换 3,590 次，3,846 次播放全部完成；RSS +0.7 MiB，后半段均值 +0.3 MiB |
| `long` 256 路，48 kHz 三轮 | 1、40、0 / 各 112,500 | 第二轮与 Release 编译重叠，较低负载下复测零超时。每轮替换 598 次，RSS +0.3 MiB |
| `long` 256 路，44.1 / 96 kHz | 0 / 103,360；0 / 225,000 | 各增长 0.3 MiB，停止后清空 |
| `steady` 512 路空间和效果，128 帧 | 8 / 225,000 | p99 1.152 ms，预算 2.667 ms，最大 3.964 ms |
| `steady` 512 路，192 kHz，64 帧 | 124 / 1,800,000 | p99 59.4 µs，预算 333.3 µs，最大 3.348 ms。RSS +13.8 MiB；工具保留的 180 万个 `u64` 耗时样本占 13.73 MiB |
| `churn` 每 128 帧发起 8 次 | 0 / 225,000 | 180 万次播放全部完成，无拒播、抢占或丢命令 |
| `logic` 64 个对象，每块 64 次预约 | 0 / 112,500 | 720 万次预约，命令积压峰值 192，丢命令 0，停播后活跃数 0 |
| `managed` 1,024 逻辑 / 128 真实 | 0 / 112,500 | p99 498.1 µs，4,106,888 次半径检查，恢复遗漏、溢出和回调分配均为 0。1,024 路同帧预约起播 p50 1.222 ms，0/15 超时 |
| `managed --features` 组上限 127 / 126，各关闭、开启 Gain RTPC | 0、0、1、1 / 各 112,500 | 四组逐样本检查通过，回调分配为 0 |

`matrix --seconds 10` 的 44.1 / 48 / 192 kHz × 64 / 128 / 256 / 512 帧 × 100 / 256 / 512 路共 36 组全部通过。最高平均单核负载为 13.2%（192 kHz、64 帧、512 路）。

```bash
cargo run --release --locked -p stress-test -- --mode long --voices 256 --minutes 60 --features --effects --spatial
cargo run --release --locked -p stress-test -- --mode managed --voices 1024 --real-voices 128 --seconds 600 --features --schedule-burst 256
cargo run --release --locked -p stress-test -- --mode steady --voices 512 --block-size 128 --seconds 600 --spatial --effects --features
cargo run --release --locked -p stress-test -- --mode steady --voices 512 --sample-rate 192000 --block-size 64 --seconds 600
```

## 五卷复查后的对照实验（2026-12-28）

Windows x64，Intel Core i7-14700KF，Rust 1.96.0，Release，48 kHz 双声道。修改前为 `ab6d6c9`，修改后为本次 0.4 候选工作树。以下计时均未使用声卡。独立程序的具体设置见[复查基线](middleware-review-04.md)。

### 同一复现程序，修订前后对照

| 负载 | 修改前中位数 | 修改后中位数 | 超时次数（前 → 后） |
| --- | ---: | ---: | ---: |
| 256 路同帧起播，1,024 个发声点的前 256 项 | 1.820 ms | 0.447 ms | 0/15 → 0/15 |
| 同样坐标和声音，改用后 256 项 | 7.253 ms | 0.449 ms | 15/15 → 0/15 |
| 1,024 个逻辑播放、128 真实槽、半径 12、上限 2，首次直接播放 | 9.282 ms | 1.494 ms | 15/15 → 0/15 |
| 同配置提前 4 块提交预约，只计起播块 | 8.840 ms | 1.404 ms | 15/15 → 0/15 |
| 有新计划的 64 帧块，1,024 个常驻对象实例 | 250.7 µs | 36.6 µs | 0/300 → 0/300 |
| 有新计划的 64 帧块，2,048 个常驻对象实例 | 978.2 µs | 62.0 µs | 1/300 → 0/300 |

前四项是 256 帧块，预算 5.333 ms。前两项关闭半径检查，第三、四项开启；后两项使用 64 个对象，计时不含控制端生成计划的时间。索引和同帧评分复用均在预分配空间内完成。

单声道恒定 0.25 的 WAV，每轮输出 115,200 帧。循环 `[36000,48000)` 在 48,000 和 96,000 帧/秒预算下，缺失样本数从 55,201 和 31,201 均降为 0。整段循环及 240,000 帧/秒对照也为 0。96→48 kHz 转换时，30 kHz 正弦折叠到 18 kHz 的振幅从 0.25 降至约 0.000003；18 kHz 正弦加速两倍后，12 kHz 分量从 0.25 降至约 0.00044。测试信号的结果不代表所有素材的频率响应。

### 仓库自带负载

```bash
cargo run --release --locked -p stress-test -- --mode managed --voices 1024 --real-voices 128 --block-size 256 --sample-rate 48000 --seconds 5 --features --schedule-burst 256
cargo run --release --locked -p stress-test -- --mode virtual --voices 32 --real-voices 8 --block-size 256 --sample-rate 48000 --seconds 120 --cycle-seconds 6 --stream-bandwidth 384000
```

- `managed` 单独记录首块和预热后负载。首块 1.466 ms，移动和批量恢复 p99 为 498.7 µs，0/938 超时、回调分配计数 0、恢复遗漏 0。`--features` 在已定位的同一引擎中各测 15 次预约；前 256 项、后 256 项、全部 1,024 项起播块的中位数分别为 611.1、612.9、1,225.2 µs，均无超时和回调分配。工具检查预约数量、接纳数量、分配和起播块中位数，同时输出超时次数。此场景开启半径限制，与上表前两项的配置不同。
- `virtual` 默认带宽按 32 个逻辑播放计算，为 1,536,000 帧/秒；12 秒 2 次恢复均值 10.60 ms、欠载 0。显式给 384,000 帧/秒相当于 `configure_streams(8)`。修改前两个 12 秒周期测试分别出现 14、40 次欠载；仅更改定位后复跑仍有一轮出现 21 次。改为优先服务余量最少的流后，12 秒复测欠载 0。120 秒独立复测 20 个周期，22,500 块中欠载、超时、回调分配均为 0；批量恢复平均 59.01 ms、p95 74.83 ms、最大 75.06 ms。峰值 8 个会话，停止后活跃声、会话和 PCM 环全部归零。恢复指标按所需真实槽和许可全部到位计时。
- `matrix` 36/36 通过；`stream` 32 路实时 6 秒，欠载 0、0/1125 超时；`steady` 512 路、128 帧、空间与效果开启，p99 为 669.5 µs，0/1875 超时。旧平台及声卡结果保留在后文。

## 有限音与虚拟候选混合负载（2026-12-28，复查前）

Windows x64，Intel Core i7-14700KF，Rust 1.96.0，Release，48 kHz 双声道，256 帧（预算 5333.3 µs）。命令先跑移动与批量恢复，再分别测量 1023 个同组循环和 1 个有限前景音。组上限 127 时真实槽刚好用满；上限 126 时全局还有一个空槽，循环候选不能使用它。`binding=true` 仅为前景音添加恒定 Gain RTPC，输出应保持相同。

```bash
cargo run --release -p stress-test --locked -- --mode managed --voices 1024 --real-voices 128 --seconds 5 --features
```

| 循环组上限 | Gain 绑定 | p50 µs | p99 µs | 最大 µs | 超时 / 回调 |
|---:|:---:|---:|---:|---:|---:|
| 127 | 否 | 264.0 | 409.2 | 1311.8 | 0 / 938 |
| 127 | 是 | 264.1 | 440.0 | 509.5 | 0 / 938 |
| 126 | 否 | 695.6 | 1260.4 | 1595.3 | 0 / 938 |
| 126 | 是 | 693.7 | 1226.2 | 1521.4 | 0 / 938 |

四组均通过逐样本输出、回调零分配、RSS、无拒播和排空检查。移动与批量恢复部分 p99 为 726.8 µs，0/938 超时，恢复遗漏 0。`voice_timeline.rs` 另用渲染段数量检测恒定增益和 Pitch 平滑造成的逐帧退化，不依赖机器速度。此次另跑 36 组矩阵、18 万次 churn、logic、steady（空间与效果）、600 秒离线音频、6 秒实时 stream 和 12 秒实时 virtual，均通过工具断言。声卡和 600 秒实时流式记录仍为历史数据。

## 0.4 Voice 管理与虚拟化基准（2026-12-26，macOS arm64 / Apple M5 Pro / Rust 1.98）

### 实时流式虚拟化长测

命令：`cargo run --release -p stress-test -- --mode virtual --voices 32 --real-voices 8 --block-size 256 --sample-rate 48000 --seconds 600 --cycle-seconds 6`

每 6 秒周期执行全部真实流降级（音量 0）、虚拟中 Stop 并替换、批量恢复（音量 1）及真实/虚拟 Seek；每个回调由线程局部 GlobalAllocator 统计分配/释放/扩容。

| 指标 | 结果 |
| --- | --- |
| 参数 | 32 逻辑 Voice / 8 真实流 / 8 会话，48 kHz，Block 256，600 秒实时 |
| 音频 / wall / 周期 | 600.000 s / 600.002 s / 112,500 块 / 100 周期 |
| 欠载 / 降级遗漏 / 命令错误 | 0 / 0 / 0 |
| 峰值会话 / PCM 环负载峰值 | 8 / 768,000 bytes |
| 恢复延迟（100 次） | 平均 159.48 ms，p95 197.38 ms，最大 213.96 ms |
| 回调 allocator 操作 | 0（单回调最大 0） |
| `peak_real` / `peak_virtual` | 8 / 32 |
| `virtualizations` / `realizations` | 924 / 800 |
| 停止后 active / sessions / ring | 0 / 0 / 0 bytes |
| RSS | 7.8 MB → 12.4 MB（+4.7 MB） |

扩大规模抽检 `--voices 1024 --real-voices 128 --seconds 12 --cycle-seconds 6`：欠载 0，峰值会话 128，环负载峰值 12,288,000 bytes，2 次恢复平均 113.23 ms / 最大 139.77 ms，回调 allocator 操作 0，`peak_real=128`、`peak_virtual=1024`、`virtualizations=1154`、`realizations=256`，停止后全部归零。该轮暴露并修复了恢复候选稳定排序使用临时缓冲的问题，改为原地 `sort_unstable_by` 并由 `tests/realtime.rs::large_restore_sort_does_not_touch_allocator` 回归。

### `L=1024,R=128` 动态移动与批量恢复

命令：`cargo run --release -p stress-test -- --mode managed --voices 1024 --real-voices 128 --block-size 256 --sample-rate 48000 --seconds 5`

每 0.25 秒移动 16 个 Emitter（稀疏位置与密集簇之间切换，触发半径重评与恢复），每秒对全部逻辑 Voice 执行显式批量虚拟化，0.5 秒后批量恢复；组 7 半径 12、`max_within_radius=2`。以下为补齐策略/路由预估/效果预算/虚拟时钟后的历史复测；5 次超时来自主机调度抖动，超时率 0.533%，低于 1% 门槛。

| 指标 | 结果 |
| --- | --- |
| 音频 / 块 / 预热 | 5.003 s / 938 块 / 4 块 |
| 渲染平均 / p50 / p95 / p99 / 最大 | 413.9 / 289.0 / 783.8 / 810.3 / 6590.0 µs |
| 预算 / Load / RTF | 5333.3 µs / 7.8% / 12.88× |
| 超时率 | 0.533%（5 / 938，门槛 ≤ 1%） |
| 峰值真实 / 峰值虚拟 | 128 / 1024 |
| `virtualizations` / `realizations` | 1536 / 640 |
| 半径检查 / 推迟 / 桶溢出 | 17,617 / 0 / 0 |
| 源读取帧 / 真实 Voice 渲染块 | 15,466,496 / 60,416 |
| Voice DSP 调用 / 流会话峰值 | 0 / 0（PCM 场景；流式峰值见上节 128） |
| RSS | 8.4 MB → 9.1 MB（+0.8 MB） |
| 命令错误 / 丢弃 / 拒绝 / 抢占 | 0 / 0 / 0 / 0 |

上表为压测工具修正前的历史记录，不能当作本轮对当前工具的复验。修正移动批次切换、回调分配与恢复断言后，本轮重跑同命令（5 秒）结果：`Assertions: PASS`，超时 0 / 938，回调 allocator 操作 0（单回调最大 0），`radius_checks=19,408`、`radius_demotions=56`、`move_noops=0`、`restore_misses=0`、`virtualizations=1,592`、`realizations=696`，停止后全部归零。600 秒 virtual 长测、36 组矩阵与其他历史段未在本轮重跑。

### 36 组矩阵复跑

`cargo run --release -p stress-test -- --mode matrix --markdown`：**36/36 PASS**，所有组 `dropped_commands=0`、`stolen=0`、`rejected=0`。最重负载组合为 192 kHz / Block 128 / 512 Voice：平均 62.6 µs、p99 73.7 µs、预算 666.7 µs、Load 9.4%、RTF 10.65×；最紧绝对预算组合 192 kHz / Block 64 / 512 Voice：平均 30.8 µs、p99 37.4 µs、预算 333.3 µs、Load 9.2%。本机比 0.3 基线更快，差异来自 CPU/运行环境，不与旧 Windows 数据直接对比。

## 中间件重构复测（2026-12-24，Windows x86_64 / Rust 1.96）

Release 默认矩阵 **36/36 通过**，所有配置 `Dropped=0`。下表前两行来自矩阵，其他三行来自独立模式。churn 和 long 同时运行，不能直接将耗时差归因于代码变更。超时率门槛为 1%。

| 配置 | 平均 / Block | p99 | 超时 / Block 数 |
| --- | ---: | ---: | ---: |
| 192 kHz / 64 / 512 Voice | 61.2 µs | 118.7 µs | 矩阵 PASS |
| 192 kHz / 256 / 512 Voice | 191.7 µs | 482.2 µs | 矩阵 PASS |
| 48 kHz / 128 / 256 Voice，`--features --spatial --effects`，5 s | 273.5 µs | 371.7 µs | 0 / 1875 |
| 48 kHz / 128 / 256 Voice，churn，60 s | 19.8 µs | 24.1 µs | 1 / 22500 |
| 48 kHz / 256 / 256 Voice，long，600 s | 68.4 µs | 未采集 | 0 / 112500 |

churn 完成 18 万次播放，工作集增长 0.9 MB；long 完成 598 次替换，增长 0.2 MB。两者排空后活跃数为零。以上为离线渲染，未覆盖十分钟持续设备流式播放或虚拟恢复开销。

## 稳定性修订复测（2026-12-24，Windows x86_64 / Rust 1.96）

Release 默认矩阵共 **36 组**（3 种采样率 × 4 种 Block × 3 种 Voice 数），全部通过。以下为单独运行的结果。测试用音频时长与程序运行耗时分别统计；Windows 通过 `GetProcessMemoryInfo` 读取工作集。

| 配置 | 音频时长 | 平均耗时 / Block | p99 | 超时 / Block 数 |
| --- | ---: | ---: | ---: | ---: |
| 192 kHz / 64 / 512 Voice | 10 s | 38.4 µs | 52.3 µs | 0 / 30000 |
| 192 kHz / 256 / 512 Voice | 10 s | 130.0 µs | 165.8 µs | 0 / 7500 |
| 48 kHz / 128 / 256 Voice，`--features --spatial --effects` | 5 s | 271.0 µs | 338.7 µs | 0 / 1875 |
| 48 kHz / 128 / 256 Voice，churn | 60 s | 18.7 µs | 27.2 µs | 0 / 22500 |
| 48 kHz / 256 / 256 Voice，long | 600 s | 67.8 µs | 未采集 | 0 / 112500 |

默认矩阵主要覆盖原速、声道匹配、恒定增益的连续 PCM 复制路径。变速、空间化、逐 Voice 效果和尾音使用逐帧路径，性能需单独评估。长测使用内存资产，未验证 10 分钟实时 Streaming。以下为原始 macOS 历史基线。

## 0.3 Audio Logic 基准（2026-12-25，Windows x86_64 / Rust 1.96）

`stress-test --mode logic` 每块对全部对象轮换 `set_object_rtpc` / `set_object_switch` / `set_object_importance`（3 × objects 条命令），并向未来采样点集中预约 `schedule_burst` 个 one-shot 实例；随后调用 `tick_logic`、渲染一个块并 `maintain`。两块配置均渲染 5 秒音频（938 块，预热 47 块），超时 0，`dropped_commands=0`，排空后 `pending_commands=0`，RSS 稳定（增量来自对象与注册表一次性初始化）。

| 配置（48 kHz / Block 256） | 渲染平均 / p99 | 对象更新 p50 / p99 | 预约批次 p50 / p99 | `tick_logic` p50 / p99 | 峰值待处理命令 | 预约实例数 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 256 Voice，64 对象，64 预约/块 | 201.9 / 233.4 µs | 13.9 / 19.1 µs | 18.2 / 25.1 µs | 3.5 / 6.9 µs | 192 | 60,032 |
| 512 Voice，128 对象，128 预约/块 | 511.2 / 588.1 µs | 27.7 / 38.6 µs | 35.2 / 49.3 µs | 7.2 / 13.6 µs | 384 | 120,064 |

说明：表中时间为控制线程侧批次耗时与 Renderer 块耗时分开计时；峰值待处理命令在每块提交压力批次后、Renderer 消费前读取。两组配置的峰值活跃 Voice 分别达到 256 和 512，均未发生抢占或拒绝。复现命令：

```bash
cargo run --release -p stress-test -- --mode logic
cargo run --release -p stress-test -- --mode logic --voices 512 --objects 128 --schedule-burst 128
```

## 1. 测试环境

| 项目 | 值 |
| --- | --- |
| CPU | Apple M5 Pro（arm64） |
| 内存 | 24 GB |
| 系统 | macOS 27.2.1（26B131） |
| Rust | rustc 1.98.0 / cargo 1.98.0 |
| 构建配置 | `--release`，workspace profile：`lto = "thin"`、`codegen-units = 1` |
| 引擎配置 | 2 声道、1 秒立体声正弦循环资产（220 Hz / 330 Hz，幅度 0.02）、SFX Bus → Master、无 Limiter |
| 测量方式 | 预分配输出缓冲；`Instant` 测量每次 `render_interleaved` 调用；预热 0.25 秒音频不计入统计；`black_box` 防止优化消除 |

指标定义：

- **RTF**（Real-Time Factor）= 渲染音频秒数 / 渲染墙钟秒数；`> 1` 表示快于实时，越高余量越大。
- **Budget** = `block_size / sample_rate`（每个 Block 的实时预算）。
- **Load %** = 平均每 Block 渲染耗时 / Budget；近似单核实时占用（音频线程视角）。
- **p50 / p95 / p99** = 每 Block 渲染耗时（µs）的分位数。
- **RSS** = 进程常驻内存（`ps -o rss= -p <pid>` 采样）。

## 2. Voice / Block / 采样率矩阵

命令：

```bash
cargo run --release -p stress-test -- --mode matrix --markdown
```

每格渲染 2.0 秒音频（另有 0.25 秒预热），固定测试非空间、无效果器的核心混音路径；每组均验证 `active_voices`、`peak_voices`、`total_plays`、`stolen`、`rejected`、`dropped`、音频时钟与 Drain 后的不变量。

| Rate (Hz) | Block | Voices | RTF | Avg (us) | p50 (us) | p95 (us) | p99 (us) | Budget (us) | Load % | Peak V | Dropped | Status |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :--- |
| 44100 | 64 | 100 | 46.74 | 31.0 | 31.0 | 37.1 | 40.1 | 1451.2 | 2.1 | 100 | 0 | PASS |
| 44100 | 64 | 256 | 23.84 | 60.9 | 59.7 | 66.0 | 71.8 | 1451.2 | 4.2 | 256 | 0 | PASS |
| 44100 | 64 | 512 | 12.16 | 119.3 | 118.4 | 128.1 | 136.6 | 1451.2 | 8.2 | 512 | 0 | PASS |
| 44100 | 128 | 100 | 63.96 | 45.4 | 47.0 | 50.0 | 56.8 | 2902.5 | 1.6 | 100 | 0 | PASS |
| 44100 | 128 | 256 | 23.97 | 121.1 | 119.3 | 129.0 | 144.3 | 2902.5 | 4.2 | 256 | 0 | PASS |
| 44100 | 128 | 512 | 11.97 | 242.5 | 240.7 | 257.8 | 268.5 | 2902.5 | 8.4 | 512 | 0 | PASS |
| 44100 | 256 | 100 | 61.55 | 94.3 | 93.0 | 99.9 | 115.5 | 5805.0 | 1.6 | 100 | 0 | PASS |
| 44100 | 256 | 256 | 24.11 | 240.8 | 239.0 | 255.7 | 269.5 | 5805.0 | 4.1 | 256 | 0 | PASS |
| 44100 | 256 | 512 | 12.10 | 479.8 | 475.6 | 502.4 | 518.1 | 5805.0 | 8.3 | 512 | 0 | PASS |
| 44100 | 512 | 100 | 61.91 | 187.5 | 184.6 | 199.0 | 213.7 | 11610.0 | 1.6 | 100 | 0 | PASS |
| 44100 | 512 | 256 | 24.98 | 464.8 | 473.0 | 497.6 | 510.4 | 11610.0 | 4.0 | 256 | 0 | PASS |
| 44100 | 512 | 512 | 12.17 | 954.2 | 949.1 | 988.2 | 1003.9 | 11610.0 | 8.2 | 512 | 0 | PASS |
| 48000 | 64 | 100 | 56.00 | 23.8 | 23.4 | 25.2 | 29.7 | 1333.3 | 1.8 | 100 | 0 | PASS |
| 48000 | 64 | 256 | 22.02 | 60.5 | 59.5 | 64.6 | 73.6 | 1333.3 | 4.5 | 256 | 0 | PASS |
| 48000 | 64 | 512 | 11.09 | 120.2 | 118.9 | 128.8 | 139.7 | 1333.3 | 9.0 | 512 | 0 | PASS |
| 48000 | 128 | 100 | 55.88 | 47.7 | 46.8 | 51.3 | 58.9 | 2666.7 | 1.8 | 100 | 0 | PASS |
| 48000 | 128 | 256 | 22.05 | 120.9 | 119.3 | 128.5 | 139.8 | 2666.7 | 4.5 | 256 | 0 | PASS |
| 48000 | 128 | 512 | 11.02 | 242.0 | 240.3 | 255.8 | 268.3 | 2666.7 | 9.1 | 512 | 0 | PASS |
| 48000 | 256 | 100 | 56.44 | 94.5 | 92.8 | 100.5 | 111.3 | 5333.3 | 1.8 | 100 | 0 | PASS |
| 48000 | 256 | 256 | 22.12 | 241.1 | 239.3 | 256.5 | 265.1 | 5333.3 | 4.5 | 256 | 0 | PASS |
| 48000 | 256 | 512 | 11.10 | 480.6 | 476.7 | 503.0 | 512.2 | 5333.3 | 9.0 | 512 | 0 | PASS |
| 48000 | 512 | 100 | 56.54 | 188.7 | 187.4 | 199.0 | 213.3 | 10666.7 | 1.8 | 100 | 0 | PASS |
| 48000 | 512 | 256 | 22.26 | 479.2 | 476.0 | 501.8 | 515.0 | 10666.7 | 4.5 | 256 | 0 | PASS |
| 48000 | 512 | 512 | 11.13 | 958.5 | 954.4 | 993.7 | 1008.2 | 10666.7 | 9.0 | 512 | 0 | PASS |
| 192000 | 64 | 100 | 14.32 | 23.3 | 23.4 | 25.0 | 29.7 | 333.3 | 7.0 | 100 | 0 | PASS |
| 192000 | 64 | 256 | 5.51 | 60.5 | 59.6 | 65.1 | 74.0 | 333.3 | 18.2 | 256 | 0 | PASS |
| 192000 | 64 | 512 | 2.75 | 121.1 | 119.3 | 128.7 | 143.1 | 333.3 | 36.3 | 512 | 0 | PASS |
| 192000 | 128 | 100 | 13.95 | 47.8 | 46.9 | 50.5 | 57.8 | 666.7 | 7.2 | 100 | 0 | PASS |
| 192000 | 128 | 256 | 5.46 | 122.1 | 119.9 | 129.5 | 140.8 | 666.7 | 18.3 | 256 | 0 | PASS |
| 192000 | 128 | 512 | 2.76 | 241.9 | 241.1 | 258.4 | 270.3 | 666.7 | 36.3 | 512 | 0 | PASS |
| 192000 | 256 | 100 | 14.06 | 94.9 | 93.0 | 101.5 | 109.6 | 1333.3 | 7.1 | 100 | 0 | PASS |
| 192000 | 256 | 256 | 5.52 | 241.6 | 239.5 | 255.3 | 268.9 | 1333.3 | 18.1 | 256 | 0 | PASS |
| 192000 | 256 | 512 | 2.75 | 484.3 | 481.9 | 507.3 | 515.8 | 1333.3 | 36.3 | 512 | 0 | PASS |
| 192000 | 512 | 100 | 14.07 | 189.5 | 187.5 | 201.7 | 212.2 | 2666.7 | 7.1 | 100 | 0 | PASS |
| 192000 | 512 | 256 | 5.52 | 483.3 | 482.2 | 506.5 | 514.1 | 2666.7 | 18.1 | 256 | 0 | PASS |
| 192000 | 512 | 512 | 2.77 | 961.5 | 957.1 | 1004.6 | 1020.2 | 2666.7 | 36.1 | 512 | 0 | PASS |

### 关键观察

- 所有 36 组均 `PASS`：`dropped_commands = 0`、`stolen = 0`、`rejected = 0`，停止后 `completed + stolen == total_plays` 且 `active_voices = 0`。
- 512 Voice 的最差实时场景是 **192 kHz / Block 64**：平均 121.1 µs、p99 143.1 µs，实时预算 333.3 µs，Load 36.3%，RTF 2.75×，仍保留约 2.3 倍 p99 余量。
- 48 kHz / Block 128、512 Voice：平均 242.0 µs、p99 268.3 µs，预算 2666.7 µs，Load 9.1%，RTF 11.02×。
- 100 Voice、48 kHz / Block 64：平均 23.8 µs、p99 29.7 µs，预算 1333.3 µs，Load 1.8%，RTF 56.0×。
- 相同 Voice 数量下，Block 大小对 RTF/Load 基本无影响；在相同 Block 大小下，192 kHz 每秒需要渲染的 Block 数是 48 kHz 的 4 倍，因此 RTF 约为 48 kHz 的 1/4，Load 约为 4 倍。
- 44.1 kHz 与 48 kHz 之间的小幅波动来自 CPU 调频/测量噪声，不代表实现差异。

## 3. 高频 Play/Stop（Churn）

命令：

```bash
cargo run --release -p stress-test -- --mode churn --voices 256 --block-size 128 --sample-rate 48000 --seconds 60
```

| 指标 | 结果 |
| --- | --- |
| 参数 | 48 kHz、Block 128、256 Voice 池、8 plays/Block、生命周期 16 Block、60 秒音频 |
| Block 数 | 22,500（预热 94 Block） |
| 总播放次数 | 180,000（完成 180,000） |
| 峰值活跃 Voice | 128（稳态 128，未触发抢占） |
| RTF | 43.07× |
| Block 耗时 | 平均 61.9 µs，p50 60.6 µs，p95 69.6 µs，p99 84.3 µs，最大 127.2 µs |
| 实时预算 / Load | 2666.7 µs / 2.3% |
| `dropped_commands` | 0 |
| RSS | 7.0 MB → 7.0 MB（+0.1 MB） |
| 不变量 | PASS（`active=0`、`completed=180000`、`stolen=0`、`rejected=0`、时钟一致） |

结论：高频 Play/Stop 生命周期、命令队列处理、garbage 回收在 60 秒音频（18 万次 Voice 创建/停止）下无丢命令、无 Voice 泄漏、RSS 稳定。

## 4. 长时运行（10 分钟音频）

命令：

```bash
cargo run --release -p stress-test -- --mode long --voices 256 --block-size 256 --sample-rate 48000 --minutes 10
```

| 指标 | 结果 |
| --- | --- |
| 参数 | 48 kHz、Block 256、256 Voice、10 分钟音频；每秒替换 1 个 Voice（StopImmediate + 新 Play） |
| Block 数 | 112,500（预热 47 Block） |
| Voice 替换次数 | 598（总播放 854） |
| RTF | 21.70×（渲染 600 秒音频用 27.65 秒墙钟） |
| Block 耗时 | 平均 245.8 µs，最小 177.6 µs，最大 359.4 µs |
| 实时预算 / Load | 5333.3 µs / 4.6% |
| RSS | start 7.0 MB，min 7.0 MB，max 7.2 MB，end 7.2 MB，增长 +0.2 MB；前后半段均值增长 +0.0 MB |
| 不变量 | PASS（`active=0`、`completed=854`、`stolen=0`、`rejected=0`、时钟一致） |

说明：长时模式使用固定内存的在线统计（不保存每 Block 样本，避免测量自身影响 RSS）；渲染 10 分钟音频实际墙钟约 28 秒，适合常规回归。

## 5. 空间化与效果器路径抽检

同一配置 5 秒稳态对比（48 kHz / Block 128 / 256 Voice）：

| 配置 | RTF | 平均 µs | p95 µs | p99 µs | Load % | 不变量 |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| 基线（非空间、无效果器） | 22.05× | 120.9 | 128.5 | 139.8 | 4.5 | PASS |
| `--spatial`（固定 3D 位置） | 19.37× | 137.6 | 163.4 | 175.8 | 5.2 | PASS |
| `--effects`（SFX 上 Gain + Lowpass） | 21.30× | 125.2 | 131.8 | 144.3 | 4.7 | PASS |
| `--features`（0.2 新功能：Compressor/Reverb/Chorus + Send + RTPC/Switch/State/Snapshot） | 17.06× | 156.3 | 181.8 | 196.8 | 5.9 | PASS |

`--features` 512 Voice 抽检（48 kHz / Block 128 / 3 秒）：

| 配置 | RTF | 平均 µs | p99 µs | Load % | 不变量 |
| --- | ---: | ---: | ---: | ---: | --- |
| 基线 512 Voice | 9.76× | 273.1 | 322.9 | 10.2 | PASS |
| `--features` 512 Voice | 8.68× | 307.1 | 333.8 | 11.5 | PASS |

结论：当前空间化、Bus 效果器与 0.2 新功能路径的额外开销可控，512 Voice 下仍低于实时预算的 12%；RSS 增长 +0.0 MB。

## 6. 总体结论与后续判断

1. **未发现需要立即修复的性能瓶颈**：512 Voice 在全部采样率/Block 组合下均保持实时余量；最紧的 192 kHz / Block 64 也有 2.75× RTF。
2. **Voice 线性扫描暂不需要优化**：稳态矩阵与 60 秒高频 churn 均未出现 `dropped_commands`、丢 Voice 或 RSS 增长；`find_voice` 线性扫描在 512 池、每 Block 16 条命令下仍远低于预算。保留为 0.2 的可选优化项。
3. **内存稳定**：18 万次 Voice 生命周期后 RSS +0.1 MB；10 分钟音频 +0.2 MB，无持续增长趋势。
4. **尚未覆盖的场景**：
   - 该轮未单独计时的突发起播已在本文开头补测；加载整关的文件 I/O 需另测；
   - 真实音频设备回调抖动与 Godot 调度开销需结合 Godot/CoreAudio 实机验证；
   - 仅使用合成正弦测试音频，未包含解码/重采样（解码已由 `kokoro-decoder` 测试覆盖，加载耗时应在资源管线中单独评估）；
   - 每 Voice 效果器、Streaming 长时运行与动态 DSP Graph 尚未纳入离线压测工具（0.2 `--features` 覆盖 Bus 效果器/Send/RTPC/Switch/State/Snapshot；每 Voice 效果器与 Streaming 由集成测试覆盖；10 分钟实时 Streaming 由 `standalone-player --soak-seconds 600` 单独验收：Windows 默认设备 44.1 kHz / 2ch 下 600.1 s 音频、`underruns=0`、`dropped_commands=0`、后端错误 0，见 `docs/TESTING.md`）。
5. **复现命令**：

```bash
cargo run --release -p stress-test -- --mode matrix --markdown
cargo run --release -p stress-test -- --mode churn --voices 256 --block-size 128 --sample-rate 48000 --seconds 60
cargo run --release -p stress-test -- --mode long --voices 256 --block-size 256 --sample-rate 48000 --minutes 10
cargo run --release -p stress-test -- --mode steady --voices 256 --block-size 128 --sample-rate 48000 --seconds 5 --spatial
cargo run --release -p stress-test -- --mode steady --voices 256 --block-size 128 --sample-rate 48000 --seconds 5 --effects
cargo run --release -p stress-test -- --mode steady --voices 256 --block-size 128 --sample-rate 48000 --seconds 5 --features
cargo run --release -p stress-test -- --mode steady --voices 512 --block-size 128 --sample-rate 48000 --seconds 3 --features
cargo run --release -p stress-test -- --mode logic
cargo run --release -p stress-test -- --mode logic --voices 512 --objects 128 --schedule-burst 128
```

## 分数倍速实测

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

## 早期测试矩阵与压力命令

工具：`examples/stress-test`（离线渲染，无音频设备依赖），完整基线结果见 [docs/BENCHMARKS.md](benchmarks.md)。

```bash
# 36 组 Voice / Block / 采样率矩阵（Markdown 表格）
cargo run --release -p stress-test -- --mode matrix --markdown

# 移动与批量恢复，另测 4 组有限音 RTPC 对照（3 ≤ R < L）
cargo run --release -p stress-test -- --mode managed --voices 1024 --real-voices 128 --seconds 5 --features

# 高频 Play/Stop（60 秒音频）
cargo run --release -p stress-test -- --mode churn --voices 256 --block-size 128 --sample-rate 48000 --seconds 60

# 长时运行（10 分钟音频，每秒替换 1 个 Voice）
cargo run --release -p stress-test -- --mode long --voices 256 --block-size 256 --sample-rate 48000 --minutes 10

# 单配置稳态（可叠加 --spatial / --effects）
cargo run --release -p stress-test -- --mode steady --voices 256 --block-size 128 --sample-rate 48000 --seconds 5

# Audio Logic：密集对象更新 + 集中预约
cargo run --release -p stress-test -- --mode logic --objects 64 --schedule-burst 64

# 实时流式虚拟化往返长测（降级、恢复、Seek、Stop）
cargo run --release -p stress-test -- --mode virtual --voices 32 --real-voices 8 --block-size 256 --sample-rate 48000 --seconds 600 --cycle-seconds 6

# Voice 管理性能：L=1024,R=128 动态移动 + 半径限制 + 批量恢复
cargo run --release -p stress-test -- --mode managed --voices 1024 --real-voices 128 --block-size 256 --sample-rate 48000 --seconds 5
```

已完成的测试维度与结果摘要：

| 项目 | 目标 | 结果 |
| --- | --- | --- |
| Voice 数量 | 100 / 256 / 512 | 36 组矩阵全部 PASS |
| Block Size | 64 / 128 / 256 / 512 | 全部 PASS |
| Sample Rate | 44.1 kHz / 48 kHz / 192 kHz | 全部 PASS |
| 最紧组合 | 512 Voice / 192 kHz / Block 64 | 平均 121.1 µs，p99 143.1 µs，预算 333.3 µs，Load 36.3%，RTF 2.75× |
| 高频 Play/Stop | 60 秒音频，8 plays/Block | 180,000 次播放/停止，`dropped_commands=0`，RSS +0.1 MB |
| 长时运行 | 10 分钟音频，256 Voice，每秒替换 1 个 Voice | 112,500 Block，RSS +0.2 MB，前后半段均值 +0.0 MB |
| 实时 Streaming | `standalone-player --soak-seconds 600`，44.1 kHz / 2ch，循环区域 | 600.1 s 音频，`underruns=0`，`dropped_commands=0`，后端错误 0，PASS |
| 空间化 / 效果器 | 256 Voice 稳态抽检 | 仍远低于实时预算，全部 PASS |
| Audio Logic | 48 kHz / Block 256，256 Voice + 64 对象 + 64 预约/块（5 秒） | 渲染 p99 233.4 µs，`tick_logic` p99 6.9 µs，峰值待处理命令 192，`dropped_commands=0` |
| 实时流式虚拟化 | `virtual`，32 逻辑 / 8 真实流，600 秒实时 | 欠载 0，峰值会话 8，环负载峰值 768,000 B，恢复延迟 avg 159.48 / max 213.96 ms，回调分配 0，PASS |
| Voice 管理性能 | `managed`，L=1024 / R=128，48 kHz / Block 256，5 秒 | 渲染 p99 810.3 µs，超时率 0.533%（5/938，门槛 ≤1%），峰值真实 128 / 虚拟 1024，实际读帧 15,466,496，voice DSP 调用 0，RSS +0.8 MB，PASS |
| 不变量 | `active_voices` 回落、`completed + stolen == total_plays`、时钟一致 | 全部 PASS |

说明：压测工具使用 `--release` 构建；结果依赖机器性能，跨机器对比时请以相同环境复测。同帧突发起播与紧带宽结果见[最新性能基准](benchmarks.md)。设备中断与端到端延迟需单独实机测试。
