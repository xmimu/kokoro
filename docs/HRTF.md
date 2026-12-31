# 从 SOFA 到双耳渲染

[深化计划](PLAN_05_06.md)的第一阶段提供离线 SOFA 编译器、独立 Rust 加载库和 C 字节接口。Python、NumPy 和 NetCDF 只用于制备文件。已有 `HrirBank::new`、C 数组接口以及参数化双耳仍可单独使用。当前渲染器按最近方向选取 FIR，[方向切换、内存和抽头预算](SPATIAL_AUDIO.md)保持原有规则。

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

Godot 的现有数组入口可以继续使用。独立仓库的 `.khrtf` 读取入口和联调尚待完成。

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

这组数据只验证已测方向的静态导入和渲染。后续要比较留出方向插值、时间对齐后的频谱、高频耳廓线索、动态转头、耳机听评与多声源设备负载。高采样率下 256 点覆盖的时间更短，需要单独评估允许的损失和卷积预算。
