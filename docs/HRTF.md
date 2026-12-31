# 从 SOFA 到双耳渲染

[深化计划](PLAN_05_06.md)的第一阶段提供离线 SOFA 编译器、独立 Rust 加载库和 C 字节接口。Python、NumPy 和 NetCDF 用于制备文件和离线测量。已有 `HrirBank::new`、C 数组接口以及参数化双耳仍可单独使用。默认按最近方向选取 FIR，可对按仰角分圈的数据启用时间对齐的双线性插值。[方向切换、内存和抽头预算](SPATIAL_AUDIO.md)保持原有规则。

## 快速验证

在仓库根目录执行。前两条命令只依赖 Rust，使用仓库内的合成脉冲。Python 测试在临时目录生成小型 NetCDF 文件，并逐字节核对 Rust 读取的同一份样本。

```sh
cargo test --locked -p kokoro-hrtf -p kokoro-ffi
cargo run --locked -p kokoro-hrtf --example check_hrtf -- crates/kokoro-hrtf/tests/impulses.khrtf
python3 -m venv tools/hrtf/.venv
. tools/hrtf/.venv/bin/activate
python -m pip install -r tools/hrtf/requirements.txt
python -m unittest discover -s tools/hrtf -v
```

准备有权使用的本地测量文件。首轮建议不给裁剪预算，先确认文件能否完整保留。省略 `--rate` 时沿用源采样率。

```sh
python tools/hrtf/compile_sofa.py input.sofa output.khrtf --rate 48000 --measure
cargo run --locked -p kokoro-hrtf --example check_hrtf -- output.khrtf
```

编译失败时保留已有输出。成功时打印 JSON，列出采样率、来源、许可、额外公共延迟、统一增益、方向数、实际核长和最差单耳尾部损失。启用 `--measure` 还会比较原始和编译后的定位线索。`check_hrtf` 用单声道脉冲逐一激励所有测量方向，比较两耳完整输出和尾音结束后的零样本。最大绝对误差超过 `1e-5` 或输出非有限值即失败。

## 接入

Rust 应用单独依赖 `kokoro-hrtf`。在控制侧读取，检查来源及许可后再切换。内嵌资源可直接用 `CompiledHrtf::from_bytes`。完整示例见 [check_hrtf.rs](../crates/kokoro-hrtf/examples/check_hrtf.rs)。

```rust
use kokoro_engine::EngineControl;
use kokoro_hrtf::CompiledHrtf;
use kokoro_spatial::BinauralMode;

fn install(control: &EngineControl, path: &std::path::Path)
    -> Result<(), Box<dyn std::error::Error>>
{
    let compiled = CompiledHrtf::load(path)?;
    control.set_binaural(BinauralMode::Hrir(compiled.bank))?;
    Ok(())
}
```

C 宿主把完整文件读入内存，在控制线程调用[头文件](../crates/kokoro-ffi/include/kokoro.h)中的新接口。返回后可立即释放字节。采样率不匹配、长度或校验错误返回 `KOKORO_ERR_INVALID`，抽头或效果内存预算不足返回 `KOKORO_ERR_CAPACITY`。安装失败时原设置继续工作。

```c
int install(KokoroEngine *engine, const uint8_t *bytes, size_t len) {
    return kokoro_engine_set_hrtf_bank(engine, bytes, len,
                                      KOKORO_DEFAULT_BINAURAL_TAP_BUDGET);
}
```

Godot 集成分支从 `320472e` 起支持 `AudioManager.load_hrtf_bank(path, 32768)` 和 `AudioManager.set_hrtf_bank(bytes, 32768)`。导出预设需包含 `*.khrtf`。Demo 按 B 加载对应采样率的六方向合成数据，按 H 可关闭双耳。

## 可选的方向插值

Rust 在发布给引擎之前调用 `compiled.bank.enable_bilinear_interpolation()?`，需把上例的绑定改为 `let mut compiled`。C 使用 `kokoro_engine_set_hrtf_bank_ex(engine, bytes, len, budget, KOKORO_HRTF_BILINEAR)`。原入口和 `KOKORO_HRTF_NEAREST` 均保留最近邻行为。`HrirBank::nearest` 始终返回原始测量值，可用作对照。

1. 控制线程按仰角分圈，容差为 0.00001 弧度。各非极点圈至少有三个方向，含首尾接缝的最大间隔不超过 180°。允许各圈采样数不同和方位错开。极点只需一个方向。缺失的仰角范围按最近边界圈处理，缺少极点时不保证该极点附近的连续性。无法建立索引时返回错误，原库保持不变。
2. 逐耳检测首次到达峰值 10% 的分数采样位置。对每圈相邻方向，在估计时差附近约 ±0.1 ms（1–16 个采样点）做互相关和峰值抛物线拟合，预存修正量。左右耳独立处理，静音耳不参与到达时间估计。
3. 方向变化时二分查找相邻圈和方位，最多取四个方向。将各耳波形平移到加权到达时间，按方位修正相对延迟，分数部分分配给相邻两个抽头。固定核长容纳不了平移的前后片段保留在原位置。单个实测方向仍使用原始系数。已有的 5 ms 动态过渡继续生效。
4. 索引内存计入 `resident_bytes()` 和引擎效果内存预算。插值不增加每帧卷积次数，更新方向时会增加核计算。移动声源的分配跟踪见 [realtime.rs](../crates/kokoro-engine/tests/realtime.rs)。高频响应、快速运动下的音色及 CPU 峰值仍需单独验证。

## 输入约束和处理

- 支持 [SimpleFreeFieldHRIR](https://sofacoustics.org/mediawiki/index.php/SimpleFreeFieldHRIR) 1.0、1.1、1.2 的下列子集。限单发射器、双耳、自由场、固定默认监听姿态、单半径。输入 `Data.IR[M,R,N]` 最多 2048 个方向、每耳 4096 个采样点。拒绝重复方向、缺失值、非有限值、模糊耳序和无法表示的几何。编译器只核对用到的约定字段。
- `SourcePosition[M,C]` 支持球坐标（度、度、米）与直角坐标（米）。SOFA 正方位角朝左。转成直角坐标后，按 `[-y,z,-x]` 映射为 Kokoro 的右、上、前负 Z。`ReceiverPosition[R,C,I]` 的正 Y 是左耳，耳序交换时同时交换脉冲和延时。
- `Data.SamplingRate` 必须为恒定整数 Hz，输入与输出上限 384 kHz，倍率 1/8–8。`Data.Delay[I,R]` 或 `[M,R]` 以输入采样点为单位，支持非负分数。保留脉冲自身的前导零，不会把附加延迟再应用一次。
- 同采样率、整数延时直接补零。其他情况将每个输入抽头按新时间位置分配到 Blackman 窗 sinc 核，降采样限制带宽，各核系数和归一为 1 以保持直流增益。所有方向和双耳共用 `ceil(24 × max(1, 输出率 / 输入率))` 帧的额外延时，已经计入脉冲。引擎不会自动对齐未走双耳路径的声音。
- **默认不丢弃尾部能量**。输出核长上限 256。超限时按每方向每耳计算第 257 点起的平方和占该耳完整输出平方和的比例，最差值超过 `--max-tail-loss` 就拒绝。允许范围为 `[0, 1)`，纯零填充可移除。阈值只控制末端截断，不能反映所有频谱或听感变化。
- 默认增益为 1，保留耳间和方向间相对电平。可用 `--normalize-l1 12` 将全库最大的单耳系数绝对值之和缩放到 12。所有脉冲共用一个增益，最终 f32 仍须通过 `HrirBank` 的每耳上限 16 和非静音检查。

### KHRF v1 文件

全部数值使用小端序。20 字节头依次为 ASCII `KHRF`、版本 `u16=1`、保留位 `u16=0`、方向数 `u32`、每耳抽头数 `u32` 和 JSON 字节数 `u32`。随后为最多 16 KiB 的 UTF-8 [元数据](../crates/kokoro-hrtf/src/lib.rs)，再按测量顺序写入每行的三个方向分量、左耳全部抽头、右耳全部抽头，均为 f32。末尾为前面所有字节的 CRC-32，用于检测意外损坏。加载器限制总长度，拒绝未知版本、尾随字节和无效数据。许可缺失时记录 `License unspecified`，分发前应自行确认权限。

## 实测基线

使用 [MIT KEMAR 原始测量说明](https://sound.media.mit.edu/resources/KEMAR.html)对应的 [SOFA 数据目录](https://sofacoustics.org/data/database/mit/)中 `mit_kemar_normal_pinna.sofa`。作者为 W. G. Gardner、K. D. Martin，论文为 *HRTF measurements of a KEMAR*，JASA 97，3907–3908（1995）。该文件的 License 字段说明使用不受限制，并请求引用上述论文。仓库只包含合成测试脉冲。

输入文件 SHA-256 为 `e7035994f5fd754058424c061380ee92b1d5ed58fccef2887a4266916616acdf`。输入 44.1 kHz、710 个方向、每耳 512 点。以下命令为比较两个采样率显式允许最高 8% 的单耳尾部损失，项目默认值仍为 0。

```sh
for rate in 44100 48000; do
  python tools/hrtf/compile_sofa.py mit_kemar_normal_pinna.sofa "kemar-$rate.khrtf" \
    --rate "$rate" --max-tail-loss 0.08 --measure &&
  cargo run --locked -p kokoro-hrtf --example check_hrtf -- "kemar-$rate.khrtf"
done
```

本地 macOS arm64，Rust 1.98.0，Python 3.14，netCDF4 1.7.6，NumPy 2.6.0。两组均未归一化，输出核长 256。两耳渲染与对应编译系数最大绝对误差均为 0。

| 输出 | 额外公共延迟 | 最差单耳尾部损失 | ITD 绝对误差中位 / p95 / 最大 | ILD 绝对误差中位 / p95 / 最大 |
| --- | --- | --- | --- | --- |
| 44.1 kHz | 0 帧 | 5.557% | 0 / 2 / 4 µs | 0.027 / 0.188 / 0.971 dB |
| 48 kHz | 27 帧 | 7.848% | 0 / 2 / 4 µs | 0.037 / 0.212 / 0.760 dB |

[测量脚本](../tools/hrtf/metrics.py)在 100 ms 长度上补零，取 10 Hz 频率网格。ITD 以 10–1500 Hz 互相关峰值计算，在 ±1 ms 内按 2 µs 步进搜索，排除窗口边界峰值。ILD 按 0.5–1、1–2、2–4、4–8 kHz 各带左右耳能量比计算，汇总所有方向与频带。任一耳带能量低于或等于该组同频带最大值的 −100 dB 时剔除。两组各有 710 个 ITD、2840 个 ILD 比较，无剔除。使用 `--measure` 要求两采样率均为 10 的倍数且至少为 16 kHz，核长不超过 100 ms。

### 方向留出实验

使用上面两份已编译的 KEMAR 文件。先用完整库逐样本验证 710 个测量点，启用插值后两组最大绝对误差仍为 0。再用 [hrtf_holdout](../crates/kokoro-hrtf/examples/hrtf_holdout.rs) 移除部分方向，比较同一训练库的最近邻和插值结果。参考值来自被移除的已编译脉冲，统计不包含 SOFA 转换损失。

```sh
for rate in 44100 48000; do
  cargo run --quiet --locked -p kokoro-hrtf --example check_hrtf -- "kemar-$rate.khrtf" --bilinear
  cargo run --quiet --locked -p kokoro-hrtf --example hrtf_holdout -- "kemar-$rate.khrtf" | python tools/hrtf/metrics.py
  cargo run --quiet --locked -p kokoro-hrtf --example hrtf_holdout -- "kemar-$rate.khrtf" --elevation | python tools/hrtf/metrics.py
done
```

水平实验对至少六个方向的圈按方位排序，隔一个留出一个，共 354 个方向。垂直实验移除交替的内部仰角圈，保留上下边界，共 333 个方向，相邻保留圈通常相隔 20°。每个方向比较一次 ITD 和四个频带的 ILD，均无剔除。表内每格为 p95 / 最大绝对误差。

| 采样率与留出方式 | 最近邻 ITD (µs) | 插值 ITD (µs) | 最近邻 ILD (dB) | 插值 ILD (dB) |
| --- | --- | --- | --- | --- |
| 44.1 kHz 水平 | 62 / 74 | 8 / 20 | 2.209 / 8.313 | 0.838 / 2.924 |
| 48 kHz 水平 | 62 / 72 | 8 / 18 | 2.217 / 8.249 | 0.740 / 2.867 |
| 44.1 kHz 垂直 | 88 / 138 | 28 / 32 | 3.013 / 6.105 | 2.173 / 7.795 |
| 48 kHz 垂直 | 88 / 140 | 30 / 32 | 3.076 / 5.852 | 2.156 / 7.849 |

**垂直方向未达到项目目标**。48 kHz 时第 353 行的最差 ILD 误差大于最近邻。水平实验满足当前 p95 目标，但同一数据集参与过算法选择，还需要独立数据集验证。下一步对比跨仰角时间对齐、最小相位重建、频谱和高频耳廓线索，补动态转头、耳机听评与多声源设备负载。高采样率下 256 点覆盖的时间更短，需要单独评估允许的损失和卷积预算。
