# 从 SOFA 到双耳渲染

[深化计划](PLAN_05_06.md)的第一阶段提供离线 SOFA 编译器、独立 Rust 加载库和 C 字节接口。Python、NumPy 和 NetCDF 用于制备文件和离线测量。已有 `HrirBank::new`、C 数组接口以及参数化双耳仍可单独使用。默认按最近方向选取 FIR，按仰角分圈的数据可启用双线性插值，非规则方向可启用球面三角插值。[方向切换、内存和抽头预算](SPATIAL_AUDIO.md)保持原有规则。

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
2. 逐耳检测首次到达峰值 10% 的分数采样位置。对每圈相邻方向，在估计时差附近约 ±0.1 ms（1–16 个采样点）做互相关和峰值抛物线拟合，预存修正量。左右耳独立处理，静音耳不参与到达时间估计。若两条脉冲的绝对峰值时差或零时差落在当前搜索窗外，依次检查对应候选窗。只有原始互相关峰高于当前窗口且按整耳能量归一化后大于 0.6，才移动搜索中心。这样可处理前导脉冲刚好跨过检测阈值、两个峰交换强弱的情况。
3. 在下圈每个方位，分别与上圈包围该方位的相邻脉冲做逐耳互相关，按方位权重合成跨圈修正量。基本搜索半径为 0.1 ms 向上取整。先在双倍半径（最多 16 点）内查找原始相关峰，以两条完整波形的能量几何平均值归一化。峰值超过 0.8 时启用扩大范围，减少弱前导脉冲导致的错位。峰值在 (0.8, 0.98) 内时，比较两条波形各自间隔 w 点的一阶差分，突出高频。其他情况保留三角窗平滑相关。w 为采样率除以 16000 后四舍五入，限制在 1–8 点。两个阈值是经验值。控制线程只用这些滤波结果估计延迟，保留原 FIR。
4. 对有两侧外圈的区间，用四圈同方位的左右耳起始时间差估计中点修正。设中间两圈的平均时间差为 D，外圈时间差对仰角的割线斜率为 S，中点仰角为 m，半间距为 h（弧度，最高 15°）。经验修正为 `h² × (D/2 − 2 tan(m/2) × S)`，幅度限制为四圈时间差极差的 1/4。缺外圈或所需耳静音时跳过。运行时按仰角比例 t 乘以 `4t(1−t)`，双耳各承担一半、符号相反。实测圈上修正为零。固定核的可移动范围仍会限制实际平移。
5. 对有两侧外圈且间隔不超过 30° 的区间，预存纬圈半径差 s = cos(下圈仰角) − cos(上圈仰角)。下圈、上圈的增益权重分别为 `(1−t)(1+ts)` 和 `t(1−(1−t)s)`，略偏向半径较大的圈。二者非负且和为 1，到达时间仍用原线性权重。其他区间 s = 0。
6. 方向变化时二分查找相邻圈和方位，最多取四个方向。将各耳波形平移到加权到达时间，按方位和仰角修正相对延迟，分数部分按下文的线性与三次插值混合。固定核长容纳不了平移的前后片段保留在原位置。当互相关修正要求最早到达的脉冲继续前移或最晚到达的脉冲继续后移，且相应边界没有移动空间时，若该端抽头绝对值低于本耳峰值的 10%，将它保留在原位置，给主段留出一个采样点的移动空间。控制侧预先标记两端，回调按实际移动方向选用。单个实测方向仍使用原始系数。已有的 5 ms 动态过渡继续生效。
7. 索引内存计入 `resident_bytes()` 和引擎效果内存预算。插值不增加每帧卷积次数，更新方向时会增加核计算。移动声源的分配跟踪见 [realtime.rs](../crates/kokoro-engine/tests/realtime.rs)。高频响应、快速运动下的音色及 CPU 峰值仍需单独验证。

### 大间距仰角圈的高频修正

双线性模式在连续四圈等间距、圈距 15°–30° 时估计高频修正。要求采样率至少 32 kHz，所有核长至少为 8g，g 为采样率除以 12000 后四舍五入的采样点数。完整的 10° KEMAR 库不会触发此修正，整圈留出后形成的 20° 间隔才会触发。

控制线程在下圈每个方位，计算从低到高四圈的宽带 ILD（左右耳总能量比取 10 倍常用对数），得到 A、B、C、D。其他圈先按方位线性插值 dB 值。有静音耳或 B、C 任一绝对值超过 15 dB 时跳过，避免扩大深头影区误差。二次曲线相对线性插值的中点偏差为 `(B+C−A−D)/16`。考虑到滤波只在部分频段达到最大衰减，取两倍偏差并限于 ±3 dB，记为 d。倍率、间距和阈值是经验选择。

预存带符号权重 `sign(d) × (1−10^(−|d|/20))/4`。更新方向时按方位插值，再乘 `4t(1−t)`，实测圈上为零。正值处理右耳，负值处理左耳。对当前混合核中每对相距 g 点的抽头，按权重绝对值交换等量差值。内部相当于对称三点滤波，第一处最大衰减在约 6 kHz。边缘只交换存在的配对，保留直流增益，绝对值之和不增加。使用固定 2 KiB 栈缓冲，其他声源已累加的贡献不参与滤波。每帧卷积次数不变。

### 分数延时

双线性和球面模式共用逐耳分数延时。对有足够边界空间的可移动片段，在两点线性与四点拉格朗日插值之间混合。两者保持直流增益与一阶矩。核心片段短于 8 点、缺少前后延伸位置或偏移是整数时，走原两点路径。

四点核的系数绝对值之和最高为 1.25。设单耳原始系数绝对值之和为 L，测量方向的单位横坐标为 x，三次项权重取 `min(clamp(4 × (16/L − 1), 0, 1), 2 × (1 − |x|))`。前一项限制增益，后一项在侧方逐步回退，避免高频补偿过度放大头影区的 ILD。该方向权重是经验选择。单独使用全量三次插值时，KEMAR 48 kHz 垂直第 353 行 4–8 kHz 偏差从 0.713 升至 1.338 dB，加入侧向衰减后为 0.792 dB。所有额外搜索与权重制备都在控制线程完成，渲染线程只在更新核时增加固定次数的乘加。

### 可选的球面三角插值

Rust 使用 `bank.enable_spherical_interpolation()?`，C 的 `kokoro_engine_set_hrtf_bank_ex` 最后一个参数传 `KOKORO_HRTF_SPHERICAL`（2）。原默认值 0 和双线性模式 1 保持不变。要求至少四个非共面方向，且三维凸包严格包围原点。单侧采样或所有方向落在同一平面时拒绝启用，原模式保持有效。**没有测量的球冠会被三角面跨过**，大角度空缺处的声学可信度需要单独检查。

[球面索引](../crates/kokoro-spatial/src/binaural/grid/sphere.rs)在控制线程构建单位方向的凸包，预计算每条边的双耳互相关校正。共享边在相反方向使用相反符号，离开三角形时第三个顶点的贡献连续趋零。六个立方体面各分 8×8 格，保守筛选可能相交的三角形。运行时将射线投向凸包面，以交点的平面重心坐标混合三条逐耳对齐的脉冲。索引计入内存预算，回调不构造网格、不分配内存。实测点直接保留原系数。球面模式不使用仰角圈的中点与增益经验修正。

在未测球冠的边缘，如果某耳的起始时差与互相关估计相差超过 0.1 ms，控制线程会检查边内侧是否有更近的测点。设边的弦长为 L，面法线指向的空球冠弦半径为 R。仅考虑单位球上 R² ≥ 0.2 且 R² ≥ 2L² 的面。取到弦中点距离平方不超过 0.2L² 的内侧测点，沿包含该边和原点的平面做镜像。镜像必须进入空球冠，且距已有顶点至少 0.2L。每个实测点最多生成一个镜像，沿用原双耳脉冲。以上为经验条件。只有补点时才重建凸包，构造失败就保留原凸包。运行时仍只混合三个顶点，补点不能恢复球冠内部缺失的测量。

## 输入约束和处理

- 支持 [SimpleFreeFieldHRIR](https://sofacoustics.org/mediawiki/index.php/SimpleFreeFieldHRIR) 1.0、1.1、1.2 的下列子集。限单发射器、双耳、自由场、固定默认监听姿态、单半径。输入 `Data.IR[M,R,N]` 最多 2048 个方向、每耳 4096 个采样点。拒绝重复方向、缺失值、非有限值、模糊耳序和无法表示的几何。编译器只核对用到的约定字段。
- `SourcePosition[M,C]` 支持球坐标（度、度、米）与直角坐标（米）。SOFA 正方位角朝左。转成直角坐标后，按 `[-y,z,-x]` 映射为 Kokoro 的右、上、前负 Z。`ReceiverPosition[R,C,I]` 的正 Y 是左耳，耳序交换时同时交换脉冲和延时。
- `Data.SamplingRate` 必须为恒定整数 Hz，输入与输出上限 384 kHz，倍率 1/8–8。`Data.Delay[I,R]` 或 `[M,R]` 以输入采样点为单位，支持非负分数。保留脉冲自身的前导零，不会把附加延迟再应用一次。
- 同采样率、整数延时直接补零。其他情况将每个输入抽头按新时间位置分配到 Blackman 窗 sinc 核，降采样限制带宽，各核系数和归一为 1 以保持直流增益。所有方向和双耳共用 `ceil(24 × max(1, 输出率 / 输入率))` 帧的额外延时，已经计入脉冲。引擎不会自动对齐未走双耳路径的声音。
- **默认不丢弃尾部能量**。输出核长上限 256。超限时按每方向每耳计算第 257 点起的平方和占该耳完整输出平方和的比例，最差值超过 `--max-tail-loss` 就拒绝。允许范围为 `[0, 1)`，纯零填充可移除。阈值只控制末端截断，不能反映所有频谱或听感变化。
- 默认增益为 1，保留耳间和方向间相对电平。可用 `--normalize-l1 12` 将全库最大的单耳系数绝对值之和缩放到 12。所有脉冲共用一个增益，最终 f32 仍须通过 `HrirBank` 的每耳上限 16 和非静音检查。

### KHRF v1 文件

全部数值使用小端序。20 字节头依次为 ASCII `KHRF`、版本 `u16=1`、保留位 `u16=0`、方向数 `u32`、每耳抽头数 `u32` 和 JSON 字节数 `u32`。随后为最多 16 KiB 的 UTF-8 [元数据](../crates/kokoro-hrtf/src/lib.rs)，再按测量顺序写入每行的三个方向分量、左耳全部抽头、右耳全部抽头，均为 f32。末尾为前面所有字节的 CRC-32，用于检测意外损坏。加载器限制总长度，拒绝未知版本、尾随字节和无效数据。许可缺失时记录 `License unspecified`，分发前应自行确认权限。

## 当前插值复测

以下结果与 `170ced5` 对照，原实验与数据来源见[实测基线](#实测基线)。KEMAR、ARI nh2、nh4、CIPIC 003、008 五套库在 44.1 和 48 kHz 的球面模式均逐样本复现全部测量点，三个分圈库的双线性模式也全部复现。未改变最近邻默认值。以下每格为 p95 / 最大绝对误差，均无剔除。

### CIPIC 五折留出

`hrtf_holdout --scattered=0` 与原 `--scattered` 完全等价。使用同一确定性行号排序，依次取五个不重叠的区段。每折训练 1000 个方向、留出 250 个，把五折结果拼接后统一计算 1250 个 ITD 和 5000 个 ILD，避免平均各折的百分位数。基线只替换评测工具，渲染器来自 `170ced5`。

| 受试者与 kHz | 原 ITD (µs) | 当前 ITD (µs) | 原 ILD (dB) | 当前 ILD (dB) | 当前最差行 ITD / ILD |
| --- | --- | --- | --- | --- | --- |
| 003 44.1 | 8 / 66 | 7.1 / 32 | 0.570 / 6.916 | 0.506 / 2.827 | 149 / 704 |
| 003 48 | 8 / 32 | 7.1 / 32 | 0.545 / 6.921 | 0.503 / 2.881 | 149 / 804 |
| 008 44.1 | 12 / 72 | 10 / 50 | 1.425 / 8.986 | 0.779 / 4.409 | 1149 / 900 |
| 008 48 | 12 / 84 | 10 / 50 | 1.686 / 9.762 | 0.771 / 4.411 | 1149 / 900 |

按表中顺序，当前 ITD 中位数均为 2 µs，ILD 中位数为 0.086、0.085、0.104、0.103 dB。4–16 kHz 时间对齐残差 p95 从 26.19%、25.04%、45.09%、47.19% 降到 23.68%、23.10%、39.78%、39.95%。008 的最坏残差仍超过 100%，最大 ILD 已低于最近邻的 5.982 dB。

008 第 0 折同时留出第 950 和 1000 行。原凸包沿第 900、1050 行之间的 15° 边插值，跳过了距第 950 行约 4.6° 的第 951 行。相对 `7a24d8e`，边界镜像使第 950 行在 44.1 / 48 kHz 的 4–8 kHz ILD 绝对误差从 6.215 / 6.169 降到 1.542 / 1.540 dB，ITD 绝对误差均从 40 降到 4 µs。两档的五折 ILD p95 原为 0.788 / 0.785 dB。该行 48 kHz 第二频带误差从 0.662 增至 0.935 dB，4–16 kHz 对齐残差仍有 104.59%。003 两档的五折 ITD、ILD p95 和最大值均保持不变。仅按几何条件镜像单个对顶点时，003 在 48 kHz 的最大 ILD 上升至 3.600 dB，因此没有采用。

003 原固定第 0 折中，第 353、403 行附近的右耳主峰接近重合，前导脉冲使首次到达时间相差约 10 点。只加候选窗口，44.1 / 48 kHz 的最大 ILD 从 5.393 / 4.062 降至 2.873 / 2.855 dB，加分数延时后为 2.827 / 2.830 dB。当前第 0 折 p95 为 6 µs 和 0.474 / 0.467 dB。

008 在主峰与零时差方案固定后加入，本次参与了边界策略的选择，来自[同一 CIPIC 数据库](https://sofacoustics.org/data/database/cipic/)的 `subject_008.sofa`，SHA-256 为 `34a75d2434c4177fc55edce90b9b6bd336b2c6d49811e3d3ffa058fe685f90b6`，引用和许可见[非规则方向与球面模式](#非规则方向与球面模式)。原始 44.1 kHz、200 点，48 kHz 编译后 256 点、公共延时 27 帧，最大尾损比例 5.71 × 10⁻¹⁰。数据留在仓库外。

```sh
data=/path/to/measurements
for rate in 44100 48000; do
  for id in 003 008; do
    name=cipic
    if [ "$id" = 008 ]; then name=cip8; fi
    file="$data/$name-$rate.khrtf"
    python tools/hrtf/compile_sofa.py "$data/subject_$id.sofa" "$file" --rate "$rate" --max-tail-loss 0.08 --measure
    cargo run --quiet --locked -p kokoro-hrtf --example check_hrtf -- "$file" --spherical
    for fold in 0 1 2 3 4; do
      cargo run --quiet --locked -p kokoro-hrtf --example hrtf_holdout -- "$file" --spherical "--scattered=$fold"
    done | python tools/hrtf/metrics.py --high-band
  done
done
KOKORO_CIPIC_DIR="$data" KOKORO_CIPIC_008_DIR="$data" KOKORO_KEMAR_DIR="$data" KOKORO_ARI_DIR="$data" python -m unittest discover -s tools/hrtf
```

### 分圈库与运动复测

沿用[方向留出实验](#方向留出实验)的水平和整圈仰角划分。双线性 ITD 的 p95 和最大值与原版相同。

| 数据与 kHz | 水平 ITD (µs) | 水平 ILD (dB) | 垂直 ITD (µs) | 原垂直 ILD (dB) | 当前垂直 ILD (dB) |
| --- | --- | --- | --- | --- | --- |
| KEMAR 44.1 | 8 / 20 | 0.711 / 2.898 | 16 / 30 | 1.604 / 4.248 | 1.443 / 3.765 |
| KEMAR 48 | 8 / 18 | 0.677 / 2.845 | 16 / 30 | 1.627 / 4.199 | 1.495 / 3.860 |
| nh2 44.1 | 8 / 20 | 0.792 / 5.922 | 38 / 54 | 1.680 / 6.815 | 1.630 / 6.803 |
| nh2 48 | 8 / 20 | 0.779 / 6.061 | 38 / 54 | 1.625 / 6.651 | 1.607 / 6.650 |
| nh4 44.1 | 10 / 24 | 0.836 / 7.289 | 68 / 102 | 2.552 / 11.066 | 2.532 / 11.023 |
| nh4 48 | 10 / 24 | 0.823 / 7.363 | 68 / 102 | 2.546 / 10.968 | 2.536 / 10.962 |

**整圈垂直 ILD p95 仍高于 1 dB。** KEMAR 两档最坏方向分别为第 349、208 行，第 353 行 4–8 kHz 偏差为 0.448 / 0.792 dB。nh4 的 48 kHz 水平最大误差从 7.355 升到 7.363 dB。

在 `2b9a821` 的边界修正实验中，对照 `8fb0fe4`，KEMAR 第 350 行右耳在 48 kHz 上圈需要后移约 1.56 点，原先因该耳起始时间已经是全库最晚而被限制到零。给主段留出一点后，44.1 / 48 kHz 的 ITD 绝对误差从 20 / 20 降到 10 / 12 µs，4–8 kHz ILD 从 4.292 / 4.164 降到 2.952 / 2.954 dB。同一行 2–4 kHz 误差从 0.661 / 0.660 升到 0.851 / 0.849 dB。整圈 4–16 kHz 对齐残差 p95 从 66.26% / 67.81% 降至 65.83% / 66.84%。ARI 两库水平、垂直的 ITD 和 ILD p95、最大值不变。球面模式试用后 CIPIC 008 的五折 ILD p95 从 0.779 / 0.771 升到 0.786 / 0.776 dB，故仅在双线性模式启用。

相对 `2b9a821`，[大间距修正](#大间距仰角圈的高频修正)使 KEMAR 垂直 ILD p95 从 1.564 / 1.585 降到 1.443 / 1.495 dB，最大值从 4.215 / 4.237 降到 3.765 / 3.860 dB。超出 1 dB 的方向与频带组合从 182 / 178 减到 158 / 162。第 350 行 4–8 kHz 降到 2.306 / 2.240 dB，2–4 kHz 降到 0.500 / 0.540 dB。第 353 行、水平留出和两套 ARI 常规整圈留出均保持原结果。

ARI 常规留出训练圈距为 10°。另用[同组留出](#ari-通道分组与同方向对照)的 `--within-odd` 在 20° 圈距复测 320 个方向。试用差分信号能量估计 ILD 时，nh2 在 48 kHz 的最大误差从 10.043 增至 10.538 dB，最终选择宽带能量和头影限制。两名受试者均参与比较，不能当作未参与选型的盲测。

| 20° 同组留出 | 原 ILD p95 (dB) | 当前 ILD p95 (dB) | 两版最大 ILD (dB) | 两版 ITD p95 / 最大 (µs) |
| --- | --- | --- | --- | --- |
| nh2 44.1 kHz | 2.093 | 2.079 | 9.793 | 20.1 / 30 |
| nh2 48 kHz | 2.080 | 2.071 | 10.043 | 22 / 30 |
| nh4 44.1 kHz | 1.971 | 1.970 | 8.369 | 22 / 32 |
| nh4 48 kHz | 1.975 | 1.963 | 8.402 | 22 / 32 |

在[方向留出实验](#方向留出实验)的 `metrics.py` 命令后加 `--bands` 可输出各带 p95、最大值、原始最差行号和超过 1 dB 的有效方向数。可与 `--row 350 --high-band` 一起使用。下表是 KEMAR 整圈留出，每带 333 个方向。总 p95 仍按 1332 个有效误差合并计算。

| 频带 (kHz) | 44.1 kHz p95 (dB) | 超过 1 dB | 48 kHz p95 (dB) | 超过 1 dB | 两档最差行 |
| --- | --- | --- | --- | --- | --- |
| 0.5–1 | 0.449 | 0 | 0.408 | 0 | 209 |
| 1–2 | 0.883 | 8 | 0.879 | 10 | 354 |
| 2–4 | 1.563 | 56 | 1.600 | 58 | 208 |
| 4–8 | 2.109 | 94 | 2.163 | 94 | 349 |

用下文[32 路短时离线对照](#32-路短时离线对照)相同配置复测，48 kHz 运动 p99 / 最大耗时分别为 KEMAR 双线性 1.740 / 1.982 ms、KEMAR 球面 1.684 / 1.879 ms、CIPIC 003 球面 1.724 / 1.875 ms。本轮 CIPIC 008 球面模式 32 路运动时为 2.668 / 3.073 ms，1024 块中无超时。离线短测不能替代设备长测。

另将 48 kHz KEMAR 整圈留出的 377 个训练方向单独建库，使用相同 32 路、256 帧、1024 块配置测试大间距路径。首轮与其他构建任务重叠，移动 p99 / 最大值为 2.681 / 6.448 ms，有 1 块超过 5.333 ms。构建结束后独立复测三轮，移动 p99 为 1.722、1.988、1.821 ms，最大值为 2.033、2.965、2.115 ms，3072 块均未超时。首轮超时原因未确定。

## 实测基线

下文保留 `170ced5` 及之前版本的对照记录，其中“本版”指当时的实现。复跑命令会使用当前渲染器，最新结果见[当前插值复测](#当前插值复测)。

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
  cargo run --quiet --locked -p kokoro-hrtf --example hrtf_holdout -- "kemar-$rate.khrtf" --elevation | python tools/hrtf/metrics.py --row 353
done
```

水平实验对至少六个方向的圈按方位排序，隔一个留出一个，共 354 个方向。垂直实验移除交替的内部仰角圈，保留上下边界，共 333 个方向，相邻保留圈通常相隔 20°。每个方向比较一次 ITD 和四个频带的 ILD，均无剔除。表内每格为 p95 / 最大绝对误差。

| 采样率与留出方式 | 最近邻 ITD (µs) | 插值 ITD (µs) | 最近邻 ILD (dB) | 插值 ILD (dB) |
| --- | --- | --- | --- | --- |
| 44.1 kHz 水平 | 62 / 74 | 8 / 20 | 2.209 / 8.313 | 0.838 / 2.924 |
| 48 kHz 水平 | 62 / 72 | 8 / 18 | 2.217 / 8.249 | 0.740 / 2.867 |
| 44.1 kHz 垂直 | 88 / 138 | 16 / 30 | 3.013 / 6.105 | 1.604 / 4.248 |
| 48 kHz 垂直 | 88 / 140 | 16 / 30 | 3.076 / 5.852 | 1.627 / 4.199 |

插值误差中位数按表中顺序为 2 / 2 / 4 / 4 µs 和 0.107 / 0.084 / 0.248 / 0.233 dB。两个采样率的水平最差 ITD、ILD 分别在原始行 700、243，垂直最差 ITD 均在 76，最差 ILD 在 44.1 kHz 为 350，48 kHz 为 349。行号从 0 开始。加 `--row` 可查看指定留出行的分带 ILD 和有符号偏差，静音带返回 null。可用 `KOKORO_KEMAR_DIR="$PWD" python -m unittest discover -s tools/hrtf` 对当前目录下的两份编译文件运行回归测试。未设置目录时跳过实测数据测试。

#### 跨圈实验与剩余误差

基线 `f461009` 的两组水平留出输出与本版逐字节相同。垂直留出原先在 44.1 / 48 kHz 的 ITD p95 分别为 28 / 30 µs，最大均为 32 µs，ILD p95 分别为 2.173 / 2.156 dB，最大为 7.795 / 7.849 dB。

48 kHz 下，只加平滑的跨圈互相关，ITD 仍为 30 / 32 µs，ILD 降至 1.733 / 4.620 dB。加中点修正后 ITD 达标，ILD p95 继续下降，最大误差回升到 5.201 dB。保留中点修正、取消相关平滑时，ILD 为 1.702 / 5.315 dB，最差仍在第 353 行。另用离线 512 点 FFT 原型比较了线性幅度谱插值，配合延时对齐后的混合相位，第 353 行仍偏差约 8.8 dB，未采用。

第 353 行（方位 −105°，仰角 +10°）在 48 kHz 的 4–8 kHz 实测 ILD 为 22.923 dB，同方位 0° 和 20° 圈只有 17.07 和 11.01 dB。下表为预测减实测，单位 dB。

| 采样率与版本 | 0.5–1 kHz | 1–2 kHz | 2–4 kHz | 4–8 kHz |
| --- | --- | --- | --- | --- |
| 44.1 kHz 基线 | +0.232 | +1.586 | +2.173 | −7.795 |
| 44.1 kHz `fa850e0` | +0.276 | +0.917 | −0.417 | −0.047 |
| 44.1 kHz 本版 | +0.290 | +0.904 | −0.349 | +0.364 |
| 48 kHz 基线 | +0.086 | +1.581 | +2.201 | −7.849 |
| 48 kHz `fa850e0` | +0.107 | +0.899 | −0.452 | +0.274 |
| 48 kHz 本版 | +0.121 | +0.890 | −0.384 | +0.713 |

第 350 行（−90°，+10°）的主要问题是原插值在 48 kHz 将右耳 4–8 kHz 能量低估了 6.26 dB，左耳低估 1.05 dB。采用上面的差分相关和增益调整后，该带 ILD 绝对误差在 44.1 / 48 kHz 从 5.230 / 5.201 降至 4.248 / 4.128 dB。第 353 行同带略有退化，四带仍在 1 dB 内。两组垂直 ITD p95 从 18 降至 16 µs，最大仍为 30 µs。

#### 最小相位与频谱对照

[离线脚本](../tools/hrtf/spectral_holdout.py)运行相同的 Rust 整圈留出，用训练圈做 512 点 FFT。最小相位方案对线性插值的幅度谱取对数、实倒谱因果化，按渲染器预测的峰值和低频 ITD 加回分数延时。另一方案保留预测相位，将预测幅度的 25% 换成相邻方向均方根幅度。两者均截回原核长，不用留出脉冲拟合延时。下面为垂直 ILD 的 p95 / 最大绝对误差（dB）。

| 数据与采样率 | 原版 `fa850e0` | 本版 | 25% 均方根混合 | 最小相位 |
| --- | --- | --- | --- | --- |
| KEMAR 44.1 | 1.669 / 5.230 | 1.604 / 4.248 | 1.625 / 3.953 | 1.748 / 9.000 |
| KEMAR 48 | 1.695 / 5.201 | 1.627 / 4.199 | 1.647 / 3.946 | 1.760 / 8.781 |
| ARI nh2 44.1 | 1.713 / 10.940 | 1.680 / 6.815 | 1.653 / 8.528 | 1.544 / 11.376 |
| ARI nh2 48 | 1.659 / 12.534 | 1.625 / 6.651 | 1.611 / 8.410 | 1.542 / 11.378 |
| ARI nh4 44.1 | 2.539 / 11.038 | 2.552 / 11.066 | 2.500 / 11.322 | 2.447 / 11.784 |
| ARI nh4 48 | 2.537 / 11.053 | 2.546 / 10.968 | 2.493 / 11.345 | 2.449 / 11.785 |

48 kHz 的最小相位方案把第 350 行降至 2.700 dB，却把第 353 行扩大到 8.781 dB。两种频谱方案都降低了 ARI 的 p95，也都提高了 ARI 最坏误差。两个方案仅供离线比较，回调没有增加 FFT 或内存分配。

#### ARI 交叉验证

[ARI 数据目录](https://sofacoustics.org/data/database/ari/)的 `hrtf_nh2.sofa` 和 `hrtf_nh4.sofa`，来源为奥地利科学院声学研究所，文件标注 CC BY-SA 3.0。引用 Majdak, Goupell & Laback (2010), *3-D localization of virtual sound sources: effects of visual environment, pointing method, and training*, Atten Percept Psychophys 72, 454–469。原始文件 SHA-256 分别为 `809446dbf3258290b4246a4f77b25a90a0493267b92608625d16666b986e5512` 和 `3d9503cb00fed1b96d344cef5e58e52fd53541fdcbc3d0200dd39bcaca9b30ff`。数据和编译产物均不入库。

两人均为 48 kHz、1550 个方向、每耳 256 点，未归一化。48 kHz 无裁剪损失，44.1 kHz 增加 24 帧公共延时，最差尾损分别为 0.000655% 和 0.000640%。每库两档实测方向误差均为零。水平留出 775 个方向，垂直留出 738 个方向，保留圈通常相隔 10°，无剔除。三套数据的水平输出均与 `fa850e0` 逐字节一致。下表为本版中位数 / p95 / 最大值，括号内为最差行号。

| 数据与采样率 | 水平 ITD (µs) | 水平 ILD (dB) | 垂直 ITD (µs) | 垂直 ILD (dB) |
| --- | --- | --- | --- | --- |
| nh2 44.1 | 2 / 8 / 20 (1544) | 0.087 / 0.837 / 7.745 (350) | 14 / 38 / 54 (1027) | 0.409 / 1.680 / 6.815 (332) |
| nh2 48 | 2 / 8 / 20 (1544) | 0.084 / 0.798 / 6.205 (1254) | 14 / 38 / 54 (1027) | 0.406 / 1.625 / 6.651 (332) |
| nh4 44.1 | 2 / 10 / 24 (1527) | 0.073 / 0.849 / 7.303 (1266) | 36 / 68 / 102 (557) | 0.762 / 2.552 / 11.066 (1169) |
| nh4 48 | 2 / 10 / 24 (1527) | 0.073 / 0.824 / 7.355 (1266) | 36 / 68 / 102 (557) | 0.749 / 2.546 / 10.968 (1167) |

**垂直 ILD p95 均未达到 1 dB，ARI 垂直 ITD 也未达到 20 µs。** KEMAR 和 nh2 参与方案比较。固定算法后另测 nh4，垂直 ILD p95 反而上升 0.013 / 0.009 dB，两个 ARI 受试者的垂直 ITD p95 和最大值均未改善。单一受试者的收益不能外推到所有人。后续需检查跨圈角度与低频时差的系统偏差，补高频谱误差、听评与动态负载。

在仓库根目录执行，以下 `data` 指向仓库外的本地测量目录，包含上文生成的 KEMAR 文件。

```sh
data=/path/to/measurements
for rate in 44100 48000; do
  python tools/hrtf/spectral_holdout.py "$data/kemar-$rate.khrtf" --row 350
  for id in nh2 nh4; do
    file="$data/$id-$rate.khrtf"
    python tools/hrtf/compile_sofa.py "$data/hrtf_$id.sofa" "$file" --rate "$rate" --max-tail-loss 0.08 --measure
    cargo run --quiet --locked -p kokoro-hrtf --example check_hrtf -- "$file" --bilinear
    cargo run --quiet --locked -p kokoro-hrtf --example hrtf_holdout -- "$file" | python tools/hrtf/metrics.py
    python tools/hrtf/spectral_holdout.py "$file"
  done
done
KOKORO_KEMAR_DIR="$data" KOKORO_ARI_DIR="$data" python -m unittest discover -s tools/hrtf
```

### ARI 通道分组与同方向对照

nh2、nh4 的 SOFA 变量 `MeasurementSourceAudioChannel` 表明，−30° 起每 10° 至 80° 对应通道 1–12，−25° 起每 10° 至 65° 对应 13–22。原整圈留出恰好用第一组预测整组第二组。以 nh4 正前方为例，48 kHz 下 −10°、−5°、0°、5°、10° 的实测 ITD 依次为 −10、24、−20、20、−28 µs，交替偏差在参考测量中已经存在。直接线性插值邻圈的实测 ITD，nh2 / nh4 全部 738 行的 p95 也有 41.1 / 68 µs。现有证据无法区分通道校准、采集姿态或其他成因，没有对输入做通道补偿。

`--within-odd` 只保留奇数内部圈，在其中隔圈留出 −15°、5°、25°、45°。用 `--match-rows` 从原留出中选取完全相同的 320 个目标，核对行号、采样率和参考脉冲。组内训练间距从 10° 增至 20°，ITD 仍明显改善，但 nh2 的 ILD 变差。这个诊断不替换原验收基准。各格为双线性模式 p95 / 最大绝对误差。

| 数据与 kHz | 原分组 ITD (µs) | 组内 ITD (µs) | 原分组 ILD (dB) | 组内 ILD (dB) |
| --- | --- | --- | --- | --- |
| nh2 44.1 | 40 / 54 | 20.1 / 30 | 1.688 / 6.229 | 2.120 / 9.752 |
| nh2 48 | 40 / 54 | 22 / 30 | 1.638 / 4.664 | 2.086 / 10.235 |
| nh4 44.1 | 72 / 102 | 22 / 32 | 2.675 / 10.941 | 1.979 / 8.392 |
| nh4 48 | 72 / 102 | 22 / 32 | 2.604 / 10.968 | 2.000 / 8.350 |

```sh
file="$data/nh4-48000.khrtf"
cargo run --quiet --locked -p kokoro-hrtf --example hrtf_holdout -- "$file" --within-odd > "$data/odd.jsonl"
python tools/hrtf/metrics.py < "$data/odd.jsonl"
cargo run --quiet --locked -p kokoro-hrtf --example hrtf_holdout -- "$file" --elevation |
  python tools/hrtf/metrics.py --match-rows "$data/odd.jsonl"
```

### 非规则方向与球面模式

采用 [CIPIC subject_003.sofa](https://sofacoustics.org/data/database/cipic/)（SHA-256 `a9db5f938ed1113b118dcbeb43f5fe1b27b9e191d1bbdb63fbc4803b6959b220`）。引用 Algazi, Duda, Thompson & Avendano, *The CIPIC HRTF Database*, IEEE WASPAA 2001, 99–102。输入文件及编译数据不入库，使用时查阅文件内加州大学的许可与署名要求。原始 44.1 kHz、1250 个方向、每耳 200 点，不满足本项目的全方位圈条件。48 kHz 编译后 256 点、公共延时 27 帧，最大单耳尾损比例约 1.63 × 10⁻⁹。

`--scattered` 将原行号乘以 `0x9e3779b9` 取低 32 位，再按升序留出前 20%，两档共用同一组 250 个方向。各格为 p95 / 最大绝对误差。球面插值改善了 p95，**最大 ILD 误差反而增大**，44.1 和 48 kHz 的最差行分别为 403、353。散点留出与整圈留出的难度不同。

| kHz | 最近邻 ITD (µs) | 球面 ITD (µs) | 最近邻 ILD (dB) | 球面 ILD (dB) |
| --- | --- | --- | --- | --- |
| 44.1 | 64 / 74 | 6 / 32 | 1.945 / 3.292 | 0.549 / 5.393 |
| 48 | 64 / 74 | 6 / 32 | 1.945 / 3.292 | 0.517 / 4.062 |

```sh
for rate in 44100 48000; do
  file="$data/cipic-$rate.khrtf"
  python tools/hrtf/compile_sofa.py "$data/subject_003.sofa" "$file" --rate "$rate" --max-tail-loss 0.08 --measure
  cargo run --quiet --locked -p kokoro-hrtf --example check_hrtf -- "$file" --spherical
  cargo run --quiet --locked -p kokoro-hrtf --example hrtf_holdout -- "$file" --scattered --spherical |
    python tools/hrtf/metrics.py --high-band
done
KOKORO_KEMAR_DIR="$data" KOKORO_ARI_DIR="$data" KOKORO_CIPIC_DIR="$data" python -m unittest discover -s tools/hrtf
```

在原三套分圈库上也用同一水平和垂直留出运行 `--spherical`。四套完整库两档球面实测点均逐样本复现。原双线性水平与垂直输出和 `60bccb8` 逐字节一致。下表为球面模式 p95 / 最大误差，未剔除比较项。KEMAR 垂直 ITD p95 从双线性的 16 µs 增至 28 µs，仍建议分圈库优先使用双线性。

| 数据与 kHz | 水平 ITD (µs) | 水平 ILD (dB) | 垂直 ITD (µs) | 垂直 ILD (dB) |
| --- | --- | --- | --- | --- |
| KEMAR 44.1 | 6 / 16 | 0.814 / 2.893 | 28 / 30 | 1.815 / 3.751 |
| KEMAR 48 | 6 / 16 | 0.711 / 2.838 | 28 / 32 | 1.781 / 3.687 |
| nh2 44.1 | 12 / 40 | 0.871 / 8.225 | 40 / 52 | 1.663 / 9.440 |
| nh2 48 | 12 / 40 | 0.843 / 5.889 | 40 / 52 | 1.652 / 9.320 |
| nh4 44.1 | 18 / 54 | 0.986 / 7.800 | 66.3 / 100 | 2.532 / 11.090 |
| nh4 48 | 18 / 54 | 0.976 / 7.908 | 66.3 / 100 | 2.528 / 11.127 |

### 高频与时间对齐

`metrics.py --high-band` 在 4–16 kHz（不含上界）按耳计算对数幅度谱差的均方根，幅度下限为该耳参考峰值的 −80 dB。另在 ±1 ms 内以 1/8 帧为步长搜索使复频谱残差最小的延时，报告残差范数占参考范数的百分比。两者仅对高频带能量高于各组峰值 −100 dB 的耳计算。延时搜索仅供离线诊断，不改变 ITD 或渲染结果。

48 kHz 垂直留出 p95 按双线性 / 球面顺序，KEMAR 为 7.502 / 7.373 dB 和 67.71% / 67.80%，nh2 为 7.996 / 7.735 dB 和 61.67% / 61.65%，nh4 为 7.910 / 7.727 dB 和 64.49% / 64.13%。CIPIC 48 kHz 散点留出的对齐残差 p95 从最近邻的 33.06% 降到球面的 25.19%。

### 32 路短时离线对照

[hrtf_motion](../crates/kokoro-hrtf/examples/hrtf_motion.rs) 使用 32 路单声道循环信号，每块更新全部位置，方位每秒两圈，俯仰每秒一次正弦往复，幅度 1.2 弧度。静态与移动各预热 64 块、记录 1024 块，只计 `render_interleaved` 墙钟耗时。逐块核对真实声部数与输出有限性。Apple M5 Pro、macOS 27.2.1 arm64、Rust 1.98.0 Release，48 kHz、256 帧、256 抽头，块时长 5.333 ms。

| 库与模式 | 静态 p99 / 最大 (ms) | 运动 p99 / 最大 (ms) | 运动 p99 占比 |
| --- | --- | --- | --- |
| KEMAR 最近邻 | 1.369 / 1.701 | 1.602 / 2.193 | 30.0% |
| KEMAR 双线性 | 1.168 / 1.611 | 1.846 / 2.887 | 34.6% |
| KEMAR 球面 | 1.255 / 1.428 | 1.690 / 1.939 | 31.7% |
| CIPIC 球面 | 1.236 / 1.562 | 1.813 / 5.059 | 34.0% |

本次没有超出块时长。CIPIC 单块峰值接近时限，仍需真实设备连续 30 分钟验证，短测不证明设备无欠载。

```sh
for mode in nearest bilinear spherical; do
  cargo run --release --locked -p kokoro-hrtf --example hrtf_motion -- "$data/kemar-48000.khrtf" "--$mode"
done
cargo run --release --locked -p kokoro-hrtf --example hrtf_motion -- "$data/cipic-48000.khrtf" --spherical
```
