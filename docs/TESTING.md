# 测试与发布验收

核心验收分别回答三个问题。离线 PCM 和状态断言验证处理结果。压力测试检查确定负载下的时间、内存和回收上限。实际驱动与宿主验证调度、设备输出和交付物。驱动块长、宿主混音和导出时丢失资源都可能导致离线通过的版本在真机上失败。

报告需写明提交、平台、工具链、特性、采样率、内部块与设备回调帧数。区分默认工作区、Release 定向、外部数据与宿主测试，分别列出通过、失败和跳过项。失败后复跑保留首轮日志，列明每次改变的条件。

## 工作区与构建组合

核心工作区包括 11 个库及 3 个可执行项目。Linux 启用 CPAL 时要有 ALSA 开发文件和 pkg-config。下列 Shell 片段从仓库根目录运行，Windows 链接检查使用 MSVC 命令提示符。CI 在 Windows、Linux 和 macOS 上跑编译、测试、严格 Clippy、文档与 C 链接。Linux 另用 Rust 1.94 检查关闭默认特性的门面。

```sh
cargo fmt --all -- --check
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
cargo check --locked -p kokoro --no-default-features
cargo test --locked -p kokoro --no-default-features --test spatial_mix --examples
cargo test --locked -p kokoro-hrtf -p kokoro-ffi --features builtin-hrtf
cargo check --locked -p stress-test --features device-probe --example hrtf_device
```

特性组合变动时另跑 `cargo test --workspace --locked --all-features`。需要比较优化构建时保留完整命令和目标列表。只跑若干集成目标不能标成全量 Release。

## 离线结果与错误路径

同一配置、已就绪素材、随机种子和命令序列应能复现。对采样帧调度、滤波状态和环缓冲边界要更换分块再比较。对异步预读与恢复，同时记录实际就绪和开始帧。后台线程何时完成不能由离线渲染了多少帧推断。

```sh
set -e
cargo run --locked -p offline-render -- target/kokoro_offline.wav
cargo run --locked -p kokoro --no-default-features --example audio_check -- --batch testdata/audio_check.json
status=0
cargo run --locked -p kokoro --no-default-features --example audio_check -- --batch testdata/audio_check_invalid.json || status=$?
test "$status" -eq 1
cargo run --locked -p kokoro --no-default-features --example footstep_trace -- mute
```

离线导出应为 48 kHz、立体声、16 位、240,000 帧，峰值约 0.95，命令丢弃数为零。`testdata` 含 44.1 kHz 单声道 WAV、FLAC 以及 48 kHz 立体声 WAV、Vorbis。替换编码器或样本时保留采样率、声道和循环边界的覆盖。

合法清单应退出 0。坏清单应退出 1，报告 14 个错误和 1 个警告，包含失效引用和越过 48,000 帧素材末端的循环。编译失败也会返回非零，所以要断言确切退出码。`footstep_trace` 用两次同帧触发核对拒绝条件、并发、虚拟化、预读与静音五种原因。帧 37 之前应静音，之后左右只含一份振幅 0.25 的信号，通知的对象、实例与素材身份要能对应到输出。

`crates/kokoro/tests/spatial_mix.rs` 是跨层回归。干声和区域返回的共同父级静音，只有区域发送绕行到输出。帧 300 撤销发送后应虚拟化，帧 337 恢复快照后出声，遮挡一侧视角应使功率减半，帧 818 再次静音。按 1、64、257、512 帧分块的输出应逐样本一致。

## 实时安全与资源交接

音频回调不能申请、扩容或释放堆内存，不能等待锁或阻塞通道，不能访问文件、日志及宿主对象。自定义效果处理只允许触及本次有效帧。最后一个引用的释放也会触发析构，需在控制侧完成。`realtime.rs` 用线程局部分配器计数覆盖渲染、切图、换档和回收堵塞。锁等待、I/O、工作量上界还需审查调用路径。

```sh
cargo test --locked --release -p kokoro-engine --test latency --test resampling --test realtime
cargo test --locked --release -p kokoro-dsp --test true_peak
cargo test --locked -p kokoro-engine -p kokoro-spatial --test motion --test spatial_audio --test scene
cargo test --locked -p kokoro-dsp -p kokoro-engine -p kokoro-ffi --test convolution
```

资源交接至少覆盖三条失败路径。

- **真实槽不足。** 两个逻辑声部共用一个槽。低优先级循环让位后恢复，句柄不变，起播总数为 2，抢占终止数为 0。让位期间主动停止则永不恢复。48 kHz 下从帧 4800 起让槽 2400 帧，关闭过渡后，从头、冻结、追赶三种恢复策略分别读源帧 0、4800、7200。
- **流许可不足。** 只留一个会话，反复定位、停止、降级和恢复，插入过期就绪回复。旧回复不得回绑新声部。填满请求、回复和回收队列并暂停通知消费，音频仍应推进，恢复维护后许可与缓冲应全部归还。
- **路由与组预算不足。** 同名替换后虚拟循环仍占实例上限。未来预约不得提前抢占。半径筛选对照重叠邻域、组隔离、密集桶溢出与全对比较结果。队列或延迟线预算失败时，核对原图、镜像和旧输出都保持一致。

## C ABI 与宿主边界

头文件、动态库和 `crates/kokoro-ffi/tests/header.c` 必须来自同一版本。以下路径假设默认 Cargo 目标目录。核心与头文件结构变化后，宿主要重新编译。分别在默认构建和 `--features builtin-hrtf` 构建下链接并运行，三步均须退出 0。

macOS 与 Linux 使用以下检查。

```sh
cargo build --locked -p kokoro-ffi
cc -Wall -Wextra -Werror crates/kokoro-ffi/tests/header.c -Icrates/kokoro-ffi/include -Ltarget/debug -lkokoro_ffi -Wl,-rpath,"$PWD/target/debug" -o target/debug/ffi-header
target/debug/ffi-header
```

Windows 在与 Rust 架构匹配的 MSVC 开发者命令提示符中检查。

```bat
cargo build --locked -p kokoro-ffi
cl /W4 /WX crates\kokoro-ffi\tests\header.c /Icrates\kokoro-ffi\include target\debug\kokoro_ffi.dll.lib /Fo:target\debug\ffi-header.obj /Fe:target\debug\ffi-header.exe
target\debug\ffi-header.exe
```

C 回归同时检查缓冲区长度、必填空指针、非法 UTF-8、控制端并发、独占渲染、策略拒绝与队列满。`ffi.rs` 的 WAV 字节回归要求峰值超过 0.4、结束后剩余帧静音，并核对完成数和采样位置。这些运行时条件都需要实际调用动态库才能验证。

## 负载与统计口径

`stress-test` 无需声卡。`steady` 隔离基础开销，`matrix` 扫描声部数、采样率和块长，`churn` 与 `long` 分别检查频繁替换和长时间资源增长。`logic` 测对象更新和预约，`managed` 测真实槽分配、半径限制和批量恢复，`stream` 与 `virtual` 测带宽、欠载及重新开流。`long` 按渲染音频时长计算，`virtual` 按实际经过时间推进。

```sh
cargo run --release --locked -p stress-test -- --mode steady --voices 32 --block-size 256 --sample-rate 48000 --seconds 5
cargo run --release --locked -p stress-test -- --mode steady --voices 32 --block-size 256 --sample-rate 48000 --seconds 5 --binaural --pitch 1.25 --quality balanced
cargo run --release --locked -p stress-test -- --mode matrix --markdown
cargo run --release --locked -p stress-test -- --mode managed --voices 1024 --real-voices 128 --seconds 5 --features --schedule-burst 256
cargo run --release --locked -p stress-test -- --mode virtual --voices 32 --real-voices 8 --seconds 600
```

前两项分别测基础成本和双耳加变速的联合负载。要归因到单项，必须固定其他条件再改变一个开关。`--binaural` 同时启用空间化，`managed` 命令中分隔符后的 `--features` 属于压力工具。

预算等于帧数除以采样率。48 kHz 下，256 帧渲染块是 5.333 ms，512 帧设备回调是 10.667 ms。分开报告线程 CPU、经过时间和驱动欠载。新旧实现交错运行，保留每轮 p50、p95、p99、最大值、超目标与超周期的次数和总数。单次回调内两块之和必须取自同一回调。

压力工具超过 1% 超时率即失败，另检查驻留内存增长。非 Windows 平台用 `ps` 采样自身 RSS。缺少起始、中间或结束任一次读数就无法判断内存增长，工具会以 `RSS measurement incomplete` 失败。不得把缺失读数记为零或只根据渲染耗时判通过。收尾时还要核对活动数、完成与抢占计数、时钟、流许可和效果驻留。

## 双耳与实际设备

Python 验证在装有 `tools/hrtf/requirements.txt` 依赖的环境中运行 `python -m unittest discover -s tools/hrtf -v`。分列合成输入和依赖外部测量的用例。原始 SOFA、个人数据与听评包不入库。分发 Viking T 时核对数据哈希、署名、许可与转换说明。

方向验证先检查已有测点的逐样本一致，再用留出方向评估未知位置。初始工程目标为耳间时差 p95 不超过 20 µs，0.5–8 kHz 倍频程带的耳间电平差 p95 不超过 1 dB。报告静音剔除数、单频带、最坏方向和跨受试者退化。前后定位、仰角、外化感和音色需另外盲听。

主负载为 48 kHz、256 帧、32 路运动实测响应，记录视角数、核长和方向数。初始目标是回调 p99 不超过周期的 70%，连续 30 分钟无欠载。44.1 kHz 需独立设备记录。96 / 192 kHz 离线参数模型不能算实测库的设备覆盖。自适应预算另按静止、起动首秒、完整运动、轻载和恢复统计，保留实际双耳路数、档位、切换次数及跨块差。固定最低档只能作为对照。

设备探针写出静音，可检查实际回调调度和内部 PCM。独立播放器会经默认设备发声。`cargo run --release --locked -p standalone-player -- --soak-seconds 600` 每十秒输出进度，要求一次起播、无意外终止、解码错误、欠载、丢弃或后端错误。连续一秒以上无测试信号会失败。设备时钟至少推进请求时长的 95%，停止两秒内活动数、许可与环负载应归零。

## 交付条件

Linux CI 用 `cargo package --workspace --exclude offline-render --exclude standalone-player --exclude stress-test --locked --no-verify` 联合打包 11 个库。该命令不验证解包后的构建。内部依赖未发布时，保留整组包和对应锁文件，完整验证另去掉 `--no-verify`。

Godot 适配器单独锁定核心的 10 个库，不经过 C ABI。候选包需核对实际锁定提交、动态库、PCK 原文件和署名，记录八场景、回收、首轮失败及复测。无头 Dummy、真实驱动和人工听感分别验收。旧平台的历史成功与交叉编译均不能替代当前版本原生运行。

## 实测记录

[历史负载矩阵](archive/benchmarks.md) · [DSP 与房间测量](reports/dsp.md) · [变速对照](reports/resampling.md) · [双耳运动与盲听材料](reports/hrtf/motion.md) · [真实设备回调](reports/hrtf/devices.md)
