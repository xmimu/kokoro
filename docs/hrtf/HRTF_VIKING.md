# Viking T 内置 HRTF 与外部制备

启用 [内置 HRTF](../HRTF.md#内置-viking-t-与分发) 后使用 Viking v2 的 T 号测量库。Godot 的默认构建已嵌入两档数据。只有重新制备或需要外部文件时才需下方脚本。两档采样率启用时间对齐双线性插值后，两种整圈留出的 ITD p95 均不超过 14 µs，四带汇总 ILD p95 均不超过 0.924 dB。4–8 kHz 单带的 p95 仍高于 1 dB。这些是静态留出结果，不能据此保证个人的垂直听感。

T 使用 KEMAR 假人和一对大号标准耳廓复制品，在消声室测量并做自由场补偿。[数据作者的发布记录](https://zenodo.org/records/4160401)列出了各耳廓及测量方法。T 的原始文件有 1,513 个方向、28 个仰角圈，覆盖 −45° 至 +90°，每隔 5° 一圈。低于 −45° 的方向沿用边界圈。[MIT KEMAR 对照库](../HRTF.md#实测基线) 使用普通耳廓，710 个方向，圈距 10°。移除交替仰角圈后，两者通常分别相隔 10° 和 20°。换库会同时改变测量条件、耳廓和密度，不能把这里的分数算作 MIT KEMAR 插值改善。

## 运动与性能

[负载测试与复测命令](HRTF_RUNTIME.md#内置-viking-t-的运动与负载)覆盖同一测量库下的卷积耗时、转头、128 路动态降级和实际设备回调。

## 离线制备

从 [SOFA 数据目录](https://sofacoustics.org/data/database/viking/) 获取 `subj_T.sofa`，放在仓库外。源文件 SHA-256 为 `e530753ca4789812e413ee0af37f81913d71891a6d9b863b4a8df42a3b3af656`。使用 [SOFA 编译器的 Python 环境](../HRTF.md#快速验证)，在仓库根目录执行以下命令，替换输入目录。输出目录必须尚不存在。

```sh
V=/path/to/viking
python tools/hrtf/package_viking.py "$V/subj_T.sofa" "$V/bundle"
```

[打包脚本](../../tools/hrtf/package_viking.py)只读取本地文件，在解析前核对 SHA-256。改名不影响校验。脚本用同一份已验证的内容调用两次 [compile_sofa.py](../../tools/hrtf/compile_sofa.py)，每库用一个统一增益将单耳最大 L1 归一化为 12，保留全部方向和尾部。两档均成功后才发布目录。标准输出为 JSON，包含源文件和各库的 SHA-256、增益、核长及相对原始 SOFA 的转换误差。无需将数据加入仓库。

| 交付文件 | 用途 | 每耳抽头 | 额外公共延迟 | 转换 ILD p95 / 最大 dB |
|---|---|---:|---:|---:|
| `viking-t-44100.khrtf` | 44.1 kHz，重采样 | 166 | 24 帧 | 0.000107 / 0.000193 |
| `viking-t-48000.khrtf` | 原生 48 kHz | 128 | 0 帧 | 0.00000056 / 0.00000154 |
| `VIKING_NOTICE.txt` | 随数据分发的署名和变更说明 | — | — | — |

两档转换的 ITD 最大误差均为 0 µs，测量步长 2 µs。引擎只需读取与实际采样率匹配的 `.khrtf`。将文件作为外部资源发布，按[接入示例](../HRTF.md#接入)在控制线程加载。要复现下表的插值结果，Rust 在安装前调用 `compiled.bank.enable_bilinear_interpolation()?`，C 使用 `kokoro_engine_set_hrtf_bank_ex` 并指定 `KOKORO_HRTF_BILINEAR`。普通外部库入口默认最近邻。内置和外部制备的 Viking T 使用相同的 KHRF 文件。音频回调不读取文件，不执行转换。

## 分发与署名

[作者发布页](https://zenodo.org/records/4160401)和源文件的 License 字段均标注 [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)。该许可允许商业分发和改编。分发任一档数据时，将 [第三方声明](../../crates/kokoro-hrtf/THIRD_PARTY_NOTICES.txt)（外部包中的 `VIKING_NOTICE.txt`）随产品提供，或把内容并入用户可访问的第三方声明。它包括作者要求引用的 2019 年论文、2020 年数据集、来源、许可链接和 Kokoro 的变更。后续加工需补充变更记录。不要暗示作者背书，或对数据增加妨碍行使许可权利的法律或技术限制。详见[许可正文](https://creativecommons.org/licenses/by/4.0/legalcode.en)。产品若同时分发 MIT 数据，也要保留 [MIT 的独立署名](../../tools/hrtf/fixtures/mit/THIRD_PARTY_NOTICES.txt)。

## 实测与复现

两档完整库在最近邻、双线性两种模式下，1,513 个实测方向逐样本复现编译后的双耳响应，最大绝对误差为 0。再按[方向留出实验](../HRTF.md#方向留出实验)移除测点。每格是 p95 / 最大绝对误差。ITD 每方向一次，ILD 汇总 0.5–1、1–2、2–4、4–8 kHz 四带，没有剔除样本。参考值来自被移除的编译后响应，不重复计入转换误差。

| 采样率与划分 | 方向数 | 最近邻 ITD µs | 插值 ITD µs | 最近邻 ILD dB | 插值 ILD dB | 插值 4–8 kHz p95 dB |
|---|---:|---:|---:|---:|---:|---:|
| 44.1 kHz 水平 | 756 | 60 / 88 | 6.5 / 24 | 2.480 / 5.938 | 0.778 / 4.798 | 1.482 |
| 48 kHz 水平 | 756 | 60 / 88 | 8 / 24 | 2.480 / 5.938 | 0.761 / 4.759 | 1.428 |
| 44.1 kHz 常规垂直 | 728 | 48 / 60 | 13.3 / 20 | 1.938 / 6.452 | 0.897 / 3.001 | 1.395 |
| 48 kHz 常规垂直 | 728 | 48 / 60 | 13.3 / 20 | 1.938 / 6.452 | 0.899 / 3.659 | 1.405 |
| 44.1 kHz 互补垂直 | 712 | 50.9 / 60 | 14 / 34 | 1.776 / 5.213 | 0.923 / 3.881 | 1.435 |
| 48 kHz 互补垂直 | 712 | 50.9 / 60 | 14 / 34 | 1.776 / 5.213 | 0.901 / 3.739 | 1.439 |

[回归测试](../../tools/hrtf/test_viking.py)默认检查打包失败保护、署名、内置文件的完整方向和三种划分。指定 `KOKORO_VIKING_DIR` 后，另从该目录的 `subj_T.sofa` 或 `T.sofa` 重新编译，逐字节比对内置数据。两组垂直留出不重叠，共覆盖 1,440 个内部测点。下面的命令还可打印每个频带的详细统计。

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
