# 双耳方向精度与测量数据

实测方向的逐样本核对检查加载和渲染有没有改变已有响应。方向留出先移除测点，再用保留方向推算，检查未知方位的误差。第三个问题是转换 SOFA 时的重采样和裁剪损失。三类结果分开报告。

- [内置 Viking T](#内置-viking-t)覆盖库内全部方向与水平、两种垂直留出。
- [普通耳廓 MIT KEMAR](#实测基线)可复跑基础测量。[校准包](calibration.md)使用额外数据，单列统计。
- [CIPIC](#cipic-五折留出)验证不规则球面网格。[ARI](ari.md)和[极区与高频诊断](high-band.md)保留跨组、单带、最坏方向与未采纳方案。
- [运动与耳机盲听](motion.md)另测动态响应。设备调度见[真实设备验收](devices.md)。静态分数无法说明个人定位听感。

所有命令在核心仓库根目录运行。Python 环境和本地 SOFA 输入见[快速验证](#快速验证)。按文件许可使用外部测量，保留本文列出的引用、许可与变更说明。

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

## 输入约束和处理

- 支持 [SimpleFreeFieldHRIR](https://sofacoustics.org/mediawiki/index.php/SimpleFreeFieldHRIR) 1.0、1.1、1.2 的下列子集。限单发射器、双耳、自由场、固定默认监听姿态、单半径。输入 `Data.IR[M,R,N]` 最多 2048 个方向、每耳 4096 个采样点。拒绝重复方向、缺失值、非有限值、模糊耳序和无法表示的几何。编译器只核对用到的约定字段。
- `SourcePosition[M,C]` 支持球坐标（度、度、米）与直角坐标（米）。SOFA 正方位角朝左。转成直角坐标后，按 `[-y,z,-x]` 映射为 Kokoro 的右、上、前负 Z。`ReceiverPosition[R,C,I]` 的正 Y 是左耳，耳序交换时同时交换脉冲和延时。
- `Data.SamplingRate` 必须为恒定整数 Hz，输入与输出上限 384 kHz，倍率 1/8–8。`Data.Delay[I,R]` 或 `[M,R]` 以输入采样点为单位，支持非负分数。保留脉冲自身的前导零，不会把附加延迟再应用一次。
- 同采样率、整数延时直接补零。其他情况将每个输入抽头按新时间位置分配到 Blackman 窗 sinc 核，降采样限制带宽，各核系数和归一为 1 以保持直流增益。所有方向和双耳共用 `ceil(24 × max(1, 输出率 / 输入率))` 帧的额外延时，已经计入脉冲。引擎不会自动对齐未走双耳路径的声音。
- **默认不丢弃尾部能量**。输出核长上限 256。超限时按每方向每耳计算第 257 点起的平方和占该耳完整输出平方和的比例，最差值超过 `--max-tail-loss` 就拒绝。允许范围为 `[0, 1)`，纯零填充可移除。阈值只控制末端截断，不能反映所有频谱或听感变化。
- 默认增益为 1，保留耳间和方向间相对电平。可用 `--normalize-l1 12` 将全库最大的单耳系数绝对值之和缩放到 12。所有脉冲共用一个增益，最终 f32 仍须通过 `HrirBank` 的每耳上限 16 和非静音检查。

### KHRF v1 文件

全部数值使用小端序。20 字节头依次为 ASCII `KHRF`、版本 `u16=1`、保留位 `u16=0`、方向数 `u32`、每耳抽头数 `u32` 和 JSON 字节数 `u32`。随后为最多 16 KiB 的 UTF-8 [元数据](../../../crates/kokoro-hrtf/src/lib.rs)，再按测量顺序写入每行的三个方向分量、左耳全部抽头、右耳全部抽头，均为 f32。末尾为前面所有字节的 CRC-32，用于检测意外损坏。加载器限制总长度，拒绝未知版本、尾随字节和无效数据。许可缺失时记录 `License unspecified`，分发前应自行确认权限。

`HrirBank::new` 在控制侧验证并复制借用切片。`direction` 从头部指向声源，使用相机局部坐标（+X 右、+Y 上、−Z 前），可用 `Listener::local_direction` 查看。方向需有限、可归一化且不重复（单位向量点积 ≥ `1 - 1e-6` 视为重复）。支持 1–2048 个方向（`MAX_HRIR_DIRECTIONS`），每个方向左右等长、各 1–256 抽头（`MAX_HRIR_TAPS`），不同方向允许不同长度。每耳系数绝对值之和至多 16，两耳不能同时全零。保留负系数和前导零。采样率必须与引擎匹配。超长、非有限、错误采样率或超预算的输入会被拒绝。`sample_rate()`、`max_taps()`、`directions()`、`resident_bytes()` 和 `nearest(direction)` 可供宿主自检。

## 垂直定位与外部库选择

| 方案 | 方向数 | 垂直留出 ILD p95 | 交付 |
|---|---:|---:|---|
| [内置 Viking T](#内置-viking-t) | 1,513 实测 | 0.897–0.923 dB | Godot 默认构建已包含，保留 [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) 署名、许可和变更说明 |
| [MIT KEMAR 对照库](#实测基线) | 710 实测 | 1.397–1.517 dB | 仅用于回归与离线制备，使用时保留 MIT 引用 |
| [离线校准的 MIT KEMAR](calibration.md) | 710 实测 + 725 插值 | 0.944–0.983 dB | 制备时提供 CIPIC 165，运行时只需对应采样率的外部库，分发时保留合并署名 |

表内为 44.1 / 48 kHz 两组交替整圈留出、四个倍频程带的汇总范围。均使用时间对齐双线性插值。Viking T 的实测圈距只有 MIT 的一半，不能把两者的分数直接当作算法对照。校准包另测了逐圈留出、同增益最小相位对照和 128 路运动负载。外部库入口默认仍为最近邻。

T 使用 KEMAR 假人和一对大号标准耳廓复制品，在消声室测量并做自由场补偿。[数据作者的发布记录](https://zenodo.org/records/4160401)列出了各耳廓及测量方法。T 的原始文件有 1,513 个方向、28 个仰角圈，覆盖 −45° 至 +90°，每隔 5° 一圈。低于 −45° 的方向沿用边界圈。[MIT KEMAR 对照库](#实测基线) 使用普通耳廓，710 个方向，圈距 10°。移除交替仰角圈后，两者通常分别相隔 10° 和 20°。换库会同时改变测量条件、耳廓和密度，不能把这里的分数算作 MIT KEMAR 插值改善。

## 重新制备 Viking T

仅在重新生成内置文件或分发外部库时需要这一步。已使用内置版本可直接核对[分发与署名](#分发与署名)。

从 [SOFA 数据目录](https://sofacoustics.org/data/database/viking/) 获取 `subj_T.sofa`，放在仓库外。源文件 SHA-256 为 `e530753ca4789812e413ee0af37f81913d71891a6d9b863b4a8df42a3b3af656`。使用 [SOFA 编译器的 Python 环境](#快速验证)，在仓库根目录执行以下命令，替换输入目录。输出目录必须尚不存在。

```sh
V=/path/to/viking
python tools/hrtf/package_viking.py "$V/subj_T.sofa" "$V/bundle"
```

[打包脚本](../../../tools/hrtf/package_viking.py)只读取本地文件，在解析前核对 SHA-256。改名不影响校验。脚本用同一份已验证的内容调用两次 [compile_sofa.py](../../../tools/hrtf/compile_sofa.py)，每库用一个统一增益将单耳最大 L1 归一化为 12，保留全部方向和尾部。两档均成功后才发布目录。标准输出为 JSON，包含源文件和各库的 SHA-256、增益、核长及相对原始 SOFA 的转换误差。无需将数据加入仓库。

| 交付文件 | 用途 | 每耳抽头 | 额外公共延迟 | 转换 ILD p95 / 最大 dB |
|---|---|---:|---:|---:|
| `viking-t-44100.khrtf` | 44.1 kHz，重采样 | 166 | 24 帧 | 0.000107 / 0.000193 |
| `viking-t-48000.khrtf` | 原生 48 kHz | 128 | 0 帧 | 0.00000056 / 0.00000154 |
| `VIKING_NOTICE.txt` | 随数据分发的署名和变更说明 | — | — | — |

两档转换的 ITD 最大误差均为 0 µs，测量步长为 2 µs。控制线程只加载与实际采样率匹配的文件。外部库默认最近邻，复现表中插值结果时使用双线性。内置与外部制备的 Viking T 使用相同的 KHRF 文件。音频回调不读取文件或执行格式转换。

## 分发与署名

数据许可独立于代码许可。内置包只含转换后的 Viking T 测量，原始 SOFA、MIT KEMAR、ARI、CIPIC 和 HUTUBS 均未嵌入。MIT 参考数据保存在[离线工具目录](../../../tools/hrtf/fixtures/mit)。

[作者发布页](https://zenodo.org/records/4160401)和源文件的 License 字段均标注 [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)。该许可允许商业分发和改编。分发任一档数据时，将 [第三方声明](../../../crates/kokoro-hrtf/THIRD_PARTY_NOTICES.txt)（外部包中的 `VIKING_NOTICE.txt`）随产品提供，或把内容并入用户可访问的第三方声明。它包括作者要求引用的 2019 年论文、2020 年数据集、来源、许可链接和 Kokoro 的变更。后续加工需补充变更记录。不要暗示作者背书，或对数据增加妨碍行使许可权利的法律或技术限制。详见[许可正文](https://creativecommons.org/licenses/by/4.0/legalcode.en)。产品若同时分发 MIT 数据，也要保留 [MIT 的独立署名](../../../tools/hrtf/fixtures/mit/THIRD_PARTY_NOTICES.txt)。

## 内置 Viking T

启用内置 HRTF 后使用 Viking v2 的 T 号测量库。Godot 的默认构建已嵌入两档数据。只有重新制备或需要外部文件时才需[离线制备脚本](#重新制备-viking-t)。两档采样率启用时间对齐双线性插值后，两种整圈留出的 ITD p95 均不超过 14 µs，四带汇总 ILD p95 均不超过 0.924 dB。4–8 kHz 单带的 p95 仍高于 1 dB。这些是静态留出结果，不能据此保证个人的垂直听感。

本轮两档采样率的最近邻和双线性均跑过 Auto、HrtfHigh、HrtfMedium、HrtfLow 四个配置。每次核对 1,513 个方向，最大绝对误差为零。[署名与制备](#分发与署名)适用于两档。

```sh
cargo build --release --locked -p kokoro-hrtf --example check_hrtf
for hz in 44100 48000; do
  bank="crates/kokoro-hrtf/assets/viking-t-$hz.khrtf"
  target/release/examples/check_hrtf "$bank" --profiles
  target/release/examples/check_hrtf "$bank" --bilinear --profiles
done
```

按[方向留出实验](#方向留出实验)移除测点。每格是 p95 / 最大绝对误差。ITD 每方向一次，ILD 汇总 0.5–1、1–2、2–4、4–8 kHz 四带，没有剔除样本。参考值来自被移除的编译后响应，不重复计入转换误差。

| 采样率与划分 | 方向数 | 最近邻 ITD µs | 插值 ITD µs | 最近邻 ILD dB | 插值 ILD dB | 插值 4–8 kHz p95 dB |
|---|---:|---:|---:|---:|---:|---:|
| 44.1 kHz 水平 | 756 | 60 / 88 | 6.5 / 24 | 2.480 / 5.938 | 0.778 / 4.798 | 1.482 |
| 48 kHz 水平 | 756 | 60 / 88 | 8 / 24 | 2.480 / 5.938 | 0.761 / 4.759 | 1.428 |
| 44.1 kHz 常规垂直 | 728 | 48 / 60 | 13.3 / 20 | 1.938 / 6.452 | 0.897 / 3.001 | 1.395 |
| 48 kHz 常规垂直 | 728 | 48 / 60 | 13.3 / 20 | 1.938 / 6.452 | 0.899 / 3.659 | 1.405 |
| 44.1 kHz 互补垂直 | 712 | 50.9 / 60 | 14 / 34 | 1.776 / 5.213 | 0.923 / 3.881 | 1.435 |
| 48 kHz 互补垂直 | 712 | 50.9 / 60 | 14 / 34 | 1.776 / 5.213 | 0.901 / 3.739 | 1.439 |

[回归测试](../../../tools/hrtf/test_viking.py)默认检查打包失败保护、署名、内置文件的完整方向和三种划分。指定 `KOKORO_VIKING_DIR` 后，另从该目录的 `subj_T.sofa` 或 `T.sofa` 重新编译，逐字节比对内置数据。两组垂直留出不重叠，共覆盖 1,440 个内部测点。下面的命令还可打印每个频带的详细统计。

下列命令沿用[制备 Viking T](#重新制备-viking-t)时的 V 和 bundle 目录。没有 SOFA 时，可改用仓库内的 `crates/kokoro-hrtf/assets` 目录并省略 KOKORO_VIKING_DIR。

```sh
cargo build --release --locked -p kokoro-hrtf --examples
KOKORO_VIKING_DIR="$V" python -m unittest discover -s tools/hrtf -p test_viking.py -v
for rate in 44100 48000; do
  bank="$V/bundle/viking-t-$rate.khrtf"
  for flag in '' --elevation --elevation-even; do
    target/release/examples/hrtf_holdout "$bank" $flag | python tools/hrtf/metrics.py --bands
  done
done
```

### 内置库的最坏方向

在同一份编译库上复测六组留出，原行号从零开始。角度依次为方位和仰角，单位度。每组最大 ILD 均出现在 4–8 kHz，计数为该频带绝对误差超过 1 dB 的方向数。并列最大 ITD 时列出测量顺序中的首行。使用上方的 `metrics.py --bands` 核对 `worst_row` 和 `above_1_db`。

| kHz 与拆分 | 最大 ITD 行与角度 | 最大 ILD 行与角度 | 超 1 dB |
|---|---|---|---:|
|44.1 水平|1489 (45, 75)|879 (75, 15)|73 / 756|
|48 水平|1489 (45, 75)|879 (75, 15)|74 / 756|
|44.1 常规垂直|119 (−125, −40)|701 (−95, 0)|86 / 728|
|48 常规垂直|119 (−125, −40)|812 (100, 10)|88 / 728|
|44.1 互补垂直|1510 (−90, 85)|916 (−100, 15)|87 / 712|
|48 互补垂直|1510 (−90, 85)|485 (−95, −15)|87 / 712|

## 实测基线

### MIT KEMAR 的来源与转换

使用 [MIT KEMAR 原始测量说明](https://sound.media.mit.edu/resources/KEMAR.html)对应的 [SOFA 数据目录](https://sofacoustics.org/data/database/mit/)中 `mit_kemar_normal_pinna.sofa`。作者为 W. G. Gardner、K. D. Martin，论文为 *HRTF measurements of a KEMAR*，JASA 97，3907–3908（1995）。该文件的 License 字段说明使用不受限制，并请求引用上述论文。MIT 参考库使用以下命令生成，原始 SOFA 留在仓库外。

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

[测量脚本](../../../tools/hrtf/metrics.py)在 100 ms 长度上补零，取 10 Hz 频率网格。ITD 以 10–1500 Hz 互相关峰值计算，在 ±1 ms 内按 2 µs 步进搜索，排除窗口边界峰值。ILD 按 0.5–1、1–2、2–4、4–8 kHz 各带左右耳能量比计算，汇总所有方向与频带。任一耳带能量低于或等于该组同频带最大值的 −100 dB 时剔除。两组各有 710 个 ITD、2840 个 ILD 比较，无剔除。使用 `--measure` 要求两采样率均为 10 的倍数且至少为 16 kHz，核长不超过 100 ms。

### 方向留出实验

使用上面两份已编译的 KEMAR 文件。先用完整库逐样本验证 710 个测量点，启用插值后两组最大绝对误差仍为 0。再用 [hrtf_holdout](../../../crates/kokoro-hrtf/examples/hrtf_holdout.rs) 移除部分方向，比较同一训练库的最近邻和插值结果。参考值来自被移除的已编译脉冲，统计不包含 SOFA 转换损失。

```sh
for rate in 44100 48000; do
  cargo run --quiet --locked -p kokoro-hrtf --example check_hrtf -- "kemar-$rate.khrtf" --bilinear
  cargo run --quiet --locked -p kokoro-hrtf --example hrtf_holdout -- "kemar-$rate.khrtf" | python tools/hrtf/metrics.py
  cargo run --quiet --locked -p kokoro-hrtf --example hrtf_holdout -- "kemar-$rate.khrtf" --elevation | python tools/hrtf/metrics.py --row 353
done
```

水平实验对至少六个方向的圈按方位排序，隔一个留出一个，共 354 个方向。垂直实验移除交替的内部仰角圈，保留上下边界，共 333 个方向，相邻保留圈通常相隔 20°。每个方向比较一次 ITD 和四个频带的 ILD，均无剔除。互补留出再移除其余 320 个内部方向。两种垂直划分没有重叠。

下表汇总未校准双线性插值的结果。每列为 p95 / 最大绝对误差。分带、最坏行与不同版本的对照见[历史实验](../../archive/hrtf.md#垂直留出快速转头与声部上限)。

| 划分 | 方向数 | 44.1 kHz ITD µs | 48 kHz ITD µs | 44.1 kHz ILD dB | 48 kHz ILD dB |
|---|---:|---:|---:|---:|---:|
| 水平 | 354 | 8 / 20 | 8 / 18 | 0.711 / 2.898 | 0.677 / 2.845 |
| 常规垂直 | 333 | 16 / 30 | 16 / 30 | 1.397 / 3.754 | 1.447 / 3.860 |
| 互补垂直 | 320 | 18.1 / 28 | 20 / 30 | 1.517 / 6.467 | 1.438 / 6.051 |

用 `--elevation-even` 替换 `--elevation` 复跑互补划分。`metrics.py --bands` 会分列各频带。方向和传递函数的定义见[双耳渲染原理](../../HRTF.md)。

## 高频与时间对齐

`metrics.py --high-band` 在 4–16 kHz（不含上界）按耳计算对数幅度谱差的均方根，幅度下限为该耳参考峰值的 −80 dB。另在 ±1 ms 内以 1/8 帧为步长搜索使复频谱残差最小的延时，报告残差范数占参考范数的百分比。两者仅对高频带能量高于各组峰值 −100 dB 的耳计算。延时搜索仅供离线诊断，不改变 ITD 或渲染结果。

## 非规则方向与球面模式

采用 [CIPIC subject_003.sofa](https://sofacoustics.org/data/database/cipic/)（SHA-256 `a9db5f938ed1113b118dcbeb43f5fe1b27b9e191d1bbdb63fbc4803b6959b220`）。引用 Algazi, Duda, Thompson & Avendano, *The CIPIC HRTF Database*, IEEE WASPAA 2001, 99–102。输入文件及编译数据不入库，使用时查阅文件内加州大学的许可与署名要求。原始 44.1 kHz、1250 个方向、每耳 200 点，不满足本项目的全方位圈条件。48 kHz 编译后 256 点、公共延时 27 帧，最大单耳尾损比例约 1.63 × 10⁻⁹。

`--scattered` 将原行号乘以 `0x9e3779b9` 取低 32 位，再按升序留出前 20%，两档共用同一组 250 个方向。

### CIPIC 五折留出

以下结果与 `170ced5` 对照，更早的固定第 0 折记录见[历史对照](../../archive/hrtf.md#球面初版与固定散点留出)。KEMAR、ARI nh2、nh4、CIPIC 003、008 五套库在 44.1 和 48 kHz 的球面模式均逐样本复现全部测量点，三个分圈库的双线性模式也全部复现。未改变最近邻默认值。以下每格为 p95 / 最大绝对误差，均无剔除。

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

以下回归命令的最后一行还要求 data 目录包含 MIT 与 ARI 的编译库。只复跑 CIPIC 时，去掉最后一行的 KOKORO_KEMAR_DIR 与 KOKORO_ARI_DIR 设置。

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

## ARI 交叉验证

[ARI 数据目录](https://sofacoustics.org/data/database/ari/)的 `hrtf_nh2.sofa` 和 `hrtf_nh4.sofa`，来源为奥地利科学院声学研究所，文件标注 CC BY-SA 3.0。引用 Majdak, Goupell & Laback (2010), *3-D localization of virtual sound sources: effects of visual environment, pointing method, and training*, Atten Percept Psychophys 72, 454–469。原始文件 SHA-256 分别为 `809446dbf3258290b4246a4f77b25a90a0493267b92608625d16666b986e5512` 和 `3d9503cb00fed1b96d344cef5e58e52fd53541fdcbc3d0200dd39bcaca9b30ff`。数据和编译产物均不入库。

两人均为 48 kHz、1550 个方向、每耳 256 点，未归一化。48 kHz 无裁剪损失，44.1 kHz 增加 24 帧公共延时，最差尾损分别为 0.000655% 和 0.000640%。每库两档实测方向误差均为零。水平留出 775 个方向，垂直留出 738 个方向，保留圈通常相隔 10°，无剔除。

在早期的分频实验中，先用 KEMAR、nh2、nh4 比较并固定方法，使用 [ARI 的 nh5 和 nh8](https://sofacoustics.org/data/database/ari/) 验证，未按这两人的结果调整参数。两人来自同一数据库，不能据此判断不同采集系统之间的泛化能力。两个文件均标注 CC BY-SA 3.0，引用 Majdak、Goupell 和 Laback (2010)，论文信息见本节首段。原始 48 kHz、1550 个方向、每耳 256 点。44.1 kHz 转换时附加 24 帧延时，最大尾损比例分别为 5.76 × 10⁻⁶ 和 7.01 × 10⁻⁶。原始文件 SHA-256 如下，测量文件与编译库均留在仓库外。

- `hrtf_nh5.sofa` 为 `b5654f75ba46532674cceeb8e1e550789da038230fd5506d91a4ea1598625be4`。
- `hrtf_nh8.sofa` 为 `cc4b7ff324681919c1bf757121c1123904351da0ff946014b597efed1741f1f1`。

另见[按采集组核对](ari.md)、[早期交叉验证与制备命令](../../archive/hrtf.md#ari-交叉验证)和[nh5、nh8 的分频实验](../../archive/hrtf.md#分频重建与独立受试者验证)。

## HUTUBS 的来源与复测

早期 pp1–5 组与新增 pp6–15 组分别报告。请以[迟到峰值修正与独立验证](high-band.md#新增十组独立受试者验证)核对最新数据。早期选型和失败记录见[历史复测](../../archive/hrtf.md#hutubs-独立复测)。

[HUTUBS 文档](https://sofacoustics.org/data/database/hutubs/Documentation.pdf)标注 [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)。引用 Fabian Brinkmann 等（2019），*A Cross-validated database of measured and simulated HRTFs including 3D head meshes and anthropometric features*，J. Audio Eng. Soc.，以及 [The HUTUBS HRTF database](https://doi.org/10.14279/depositonce-8487)。本地复测仅使用测量版，统一增益、重采样和裁剪后供评测。以下命令假设原文件已放在 `$H`，Python 依赖已安装。

```sh
cargo build --release --locked -p kokoro-hrtf --examples
for id in pp1 pp2 pp3 pp4 pp5; do
  for rate in 44100 48000; do
    bank="$H/$id-$rate.khrtf"
    python tools/hrtf/compile_sofa.py "$H/${id}_HRIRs_measured.sofa" "$bank" \
      --rate "$rate" --normalize-l1 12 --max-tail-loss 0.08 --measure
    target/release/examples/check_hrtf "$bank" --bilinear
    for flag in '' --elevation --elevation-even; do
      target/release/examples/hrtf_holdout "$bank" $flag | python tools/hrtf/metrics.py --bands
    done
  done
done
KOKORO_HUTUBS_DIR="$H" python -m unittest discover -s tools/hrtf -p test_spherical.py
```

## 插值对照的计算条件

以下记录生成预测时的搜索窗口、阈值与经验修正，便于解释不同实现间的逐方向差异。

### 双线性网格

1. 控制线程按仰角分圈，容差为 0.00001 弧度。各非极点圈至少有三个方向，含首尾接缝的最大间隔不超过 180°。允许各圈采样数不同和方位错开。极点只需一个方向。缺失的仰角范围按最近边界圈处理，缺少极点时不保证该极点附近的连续性。无法建立索引时返回错误，原库保持不变。
2. 逐耳检测首次到达峰值 10% 的分数采样位置。对每圈相邻方向，在估计时差附近约 ±0.1 ms（1–16 个采样点）做互相关和峰值抛物线拟合，预存修正量。左右耳独立处理，静音耳不参与到达时间估计。若两条脉冲的绝对峰值时差或零时差落在当前搜索窗外，依次检查对应候选窗。只有原始互相关峰高于当前窗口且按整耳能量归一化后大于 0.6，才移动搜索中心。这样可处理前导脉冲刚好跨过检测阈值、两个峰交换强弱的情况。
3. 在下圈每个方位，分别与上圈包围该方位的相邻脉冲做逐耳互相关，按方位权重合成跨圈修正量。基本搜索半径为 0.1 ms 向上取整。先在双倍半径（最多 16 点）内查找原始相关峰，以两条完整波形的能量几何平均值归一化。峰值超过 0.8 时启用扩大范围，减少弱前导脉冲导致的错位。峰值在 (0.8, 0.98) 内时，比较两条波形各自间隔 w 点的一阶差分，突出高频。其他情况保留三角窗平滑相关。w 为采样率除以 16000 后四舍五入，限制在 1–8 点。两个阈值是经验值。控制线程只用这些滤波结果估计延迟，保留原 FIR。
4. 对有两侧外圈的区间，用四圈同方位的左右耳起始时间差估计中点修正。设中间两圈的平均时间差为 D，外圈时间差对仰角的割线斜率为 S，中点仰角为 m，半间距为 h（弧度，最高 15°）。经验修正为 `h² × (D/2 − 2 tan(m/2) × S)`，幅度限制为四圈时间差极差的 1/4。缺外圈或所需耳静音时跳过。运行时按仰角比例 t 乘以 `4t(1−t)`，双耳各承担一半、符号相反。实测圈上修正为零。固定核的可移动范围仍会限制实际平移。
5. 对有两侧外圈且间隔不超过 30° 的区间，预存纬圈半径差 s = cos(下圈仰角) − cos(上圈仰角)。下圈、上圈的增益权重分别为 `(1−t)(1+ts)` 和 `t(1−(1−t)s)`，略偏向半径较大的圈。二者非负且和为 1，到达时间仍用原线性权重。其他区间 s = 0。
6. 方向变化时二分查找相邻圈和方位，最多取四个方向。将各耳波形平移到加权到达时间，按方位和仰角修正相对延迟，分数部分按下文的线性与三次插值混合。固定核长容纳不了平移的前后片段保留在原位置。当互相关修正要求最早到达的脉冲继续前移或最晚到达的脉冲继续后移，且相应边界没有移动空间时，若该端抽头绝对值低于本耳峰值的 10%，将它保留在原位置，给主段留出一个采样点的移动空间。控制侧预先标记两端，回调按实际移动方向选用。单个实测方向仍使用原始系数。已有的 5 ms 动态过渡继续生效。
7. 索引内存计入 `resident_bytes()` 和引擎效果内存预算。插值不增加每帧卷积次数，更新方向时会增加核计算。移动声源的分配跟踪见 [realtime.rs](../../../crates/kokoro-engine/tests/realtime.rs)。高频响应、快速运动下的音色及 CPU 峰值仍需单独验证。

### 大间距仰角圈的高频修正

双线性模式在连续四圈等间距、圈距 15°–30° 时估计高频修正。要求采样率至少 32 kHz，所有核长至少为 8g，g 为采样率除以 12000 后四舍五入的采样点数。完整的 10° KEMAR 库不会触发此修正，整圈留出后形成的 20° 间隔才会触发。

控制线程在下圈每个方位，计算从低到高四圈的宽带 ILD（左右耳总能量比取 10 倍常用对数），得到 A、B、C、D。其他圈先按方位线性插值 dB 值。有静音耳或 B、C 任一绝对值超过 15 dB 时跳过，避免扩大深头影区误差。二次曲线相对线性插值的中点偏差为 `(B+C−A−D)/16`。考虑到滤波只在部分频段达到最大衰减，取两倍偏差作为四圈修正量。当两侧外圈均显示更深的同侧头影时，按[垂直留出实验](../../archive/hrtf.md#垂直留出快速转头与声部上限)调整倍率。倍率、间距和阈值是经验选择。

当四圈等间距、间隔 15°–30° 且最外一圈是单个极点时，所有方位在该极点共用同一条脉冲。此时跳过前述第 4、5 步的中点时差和纬圈增益偏置，仍保留逐耳相关对齐。四圈间距不等时沿用原规则。

在上述单极点四圈上，按下圈方位遍历有效的 A–D，求 `I = Σ(B−C)²`，极点在上方时取 `E = Σ(C−D)²`，在下方时取 `E = Σ(A−B)²`。整圈共用系数 `q = clamp(3−2E/I,0,1)`，I 为零时 q 为零。仅向四圈高频修正量加入 `q × (cos(下圈仰角)−cos(上圈仰角)) × (C−B)`。极点方向的均方变化达到中间两圈的 1.5 倍时，完全关闭该项。

对符合上述核长和采样率要求的 15°–30° 间隔，另在控制线程估计两圈相干混合造成的高频抵消。这项估计只需要相邻两圈。按下圈测点与上圈相邻点逐耳计算，在 2–4 kHz 和 4–8 kHz 以 250 Hz 分箱，取中心频率处的复数响应。两带的有符号端点能量差分别记作 M、H（下圈相对上圈，dB）。M 的绝对值不超过 3 dB 时直接跳过。将上圈响应按互相关估计的相对延迟对齐，计算等权混合后的高频能量相对于两端能量几何平均值的损失 L（dB）。单耳基础量为 `clamp((abs(M)−max(abs(H),6))/2,0,1) × clamp(0.75×(L−1),0,3)`。若 M 与 H 异号，说明两倍频程变化相反。此时另算 `clamp((L−0.5) × clamp(abs(M−H)−9,0,1),0,3)`，取两者中较大者。静音或频带能量可忽略时跳过。按方位混合左耳减右耳的补偿量，加上四圈修正后再将总量 d 限在 ±3 dB。该方法通过衰减对侧高频改善耳间差，不能重建缺失的单耳频谱。阈值来自本轮比较。

预存带符号权重 `sign(d) × (1−10^(−|d|/20))/4`。更新方向时按方位插值，再乘 `4t(1−t)`，实测圈上为零。正值处理右耳，负值处理左耳。对当前混合核中每对相距 g 点的抽头，按权重绝对值交换等量差值。内部相当于对称三点滤波，第一处最大衰减在约 6 kHz。边缘只交换存在的配对，保留直流增益，绝对值之和不增加。使用固定 2 KiB 栈缓冲，其他声源已累加的贡献不参与滤波。每帧卷积次数不变。

### 迟到峰值的极区插值

新规则只对距离极点的前两段等宽、每段 15°–30°、极点双耳的较早主峰仍比最晚起点迟 1 ms 以上的网格启用，同时沿用原有的采样率与滤波器长度检查。正负极对称，未引入受试者或测量编号条件。

1. 极点两耳起点相差超过 200 µs 时，用较晚起点作共同对齐参考。两耳都有信号的邻圈到极点间，极点到达时间的权重变为原权重的平方，混音振幅仍线性插值。
2. 在再往外一段，若相邻两圈的水平时移修正反号、各自至少达到 6 kHz 周期的约四分之一、差值超过约四分之三周期，则减小两圈的额外水平时移。衰减量为三个归一化插值坐标各自 4u(1−u) 的乘积，任一坐标到边界时回到原处理。
3. 检测在建库时完成，渲染仍只用四个方向、固定大小的局部数组，不分配或加锁。合成测试覆盖两极、跨 ±180°、跨圈和实测结点。

判断依据、校正前后数据与独立受试者的退化方向见[高频诊断](high-band.md#迟到峰值的极区插值)。

### 分数延时

双线性和球面模式共用逐耳分数延时。对有足够边界空间的可移动片段，在两点线性与四点拉格朗日插值之间混合。两者保持直流增益与一阶矩。核心片段短于 8 点、缺少前后延伸位置或偏移是整数时，走原两点路径。

四点核的系数绝对值之和最高为 1.25。设单耳原始系数绝对值之和为 L，测量方向的单位横坐标为 x，三次项权重取 `min(clamp(4 × (16/L − 1), 0, 1), 2 × (1 − |x|))`。前一项限制增益，后一项在侧方逐步回退，避免高频补偿过度放大头影区的 ILD。该方向权重是经验选择。单独使用全量三次插值时，KEMAR 48 kHz 垂直第 353 行 4–8 kHz 偏差从 0.713 升至 1.338 dB，加入侧向衰减后为 0.792 dB。所有额外搜索与权重制备都在控制线程完成，渲染线程只在更新核时增加固定次数的乘加。

### 可选的球面三角插值

至少需要四个非共面方向，且凸包严格包围原点。构建失败保留原模式。没有测量的球冠会被三角面跨过，需[单独验证边缘与空缺](#cipic-五折留出)。

[球面索引](../../../crates/kokoro-spatial/src/binaural/grid/sphere.rs)在控制线程构建单位方向的凸包，预计算每条边的双耳互相关校正。共享边在相反方向使用相反符号，离开三角形时第三个顶点的贡献连续趋零。六个立方体面各分 8×8 格，保守筛选可能相交的三角形。运行时将射线投向凸包面，以交点的平面重心坐标混合三条逐耳对齐的脉冲。索引计入内存预算，回调不构造网格、不分配内存。实测点直接保留原系数。球面模式不使用仰角圈的中点与增益经验修正。

在未测球冠的边缘，如果某耳的起始时差与互相关估计相差超过 0.1 ms，控制线程会检查边内侧是否有更近的测点。设边的弦长为 L，面法线指向的空球冠弦半径为 R。仅考虑单位球上 R² ≥ 0.2 且 R² ≥ 2L² 的面。取到弦中点距离平方不超过 0.2L² 的内侧测点，沿包含该边和原点的平面做镜像。镜像必须进入空球冠，且距已有顶点至少 0.2L。每个实测点最多生成一个镜像，沿用原双耳脉冲。以上为经验条件。只有补点时才重建凸包，构造失败就保留原凸包。运行时仍只混合三个顶点，补点不能恢复球冠内部缺失的测量。
