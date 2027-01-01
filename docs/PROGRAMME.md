# 离线测量全节目响度与真峰值

把完整节目混音的交错浮点 PCM 一次传给 `analyze_programme`。支持单声道或左右立体声，采样率 8000–384000 Hz，允许超过满刻度。空输入、声道不齐、非有限样本和非法参数会失败。接口在调用线程同步分配并处理，适合离线导出或素材检查，请勿在音频回调中调用。游戏内的 `master_levels()` 继续提供实时瞬时读数。需要在输出时主动限幅可使用 [16 倍真峰值限幅器](TRUE_PEAK.md)。

## Rust

```rust
use kokoro::dsp::analyze_programme;

fn inspect(stereo: &[f32]) {
    if let Some(m) = analyze_programme(stereo, 48000, 2) {
        println!("峰值 {:.2} dBTP", m.true_peak_dbtp);
        if m.gated_windows > 0 {
            println!("综合响度 {:.2} LUFS", m.integrated_lufs);
        }
    }
}
```

## C

```c
#include "kokoro.h"
#include <stdio.h>

void inspect(const float *stereo, size_t frames) {
    KokoroProgrammeMeter m;
    if (kokoro_analyze_programme(stereo, frames * 2, 48000, 2, &m) != KOKORO_OK)
        return;
    printf("%.2f dBTP\n", m.true_peak_dbtp);
    if (m.gated_windows > 0)
        printf("%.2f LUFS\n", m.integrated_lufs);
}
```

第二个参数按浮点样本计数。输入和输出指针必须有效、对齐且区域不重叠。空指针返回 `KOKORO_ERR_NULL`，非法参数返回 `KOKORO_ERR_INVALID`，失败时不写结果。无需创建引擎。Godot 的 `AudioManager.analyze_programme(pcm, sample_rate, channels)` 返回同名字段字典。

## 读数与边界

- `windows` 计数所有完整 400 ms 窗，每 100 ms 前进一次。仅完整窗口进入响度计算。沿用主输出的两级 K 加权，先将左右声道功率相加，再取窗口均值。
- `absolute_windows` 计数高于 −70 LUFS 的窗口。以其平均功率的 1/10 为相对门限，`gated_windows` 计数同时超过两道门限的窗口。最终 `integrated_lufs` 为保留窗口平均功率 P 对应的 −0.691 + 10 log₁₀ P。没有窗口通过时返回 −120，切勿按这个值归一化。各段响度不能直接平均，必须把整个节目作为一次输入。
- `true_peak` 取整个输入各声道原采样和三个插值相位的最大绝对值。沿用 24 抽头 Blackman 窗 sinc，结尾补 23 帧零排空插值历史，补零只参与峰值测量。`true_peak_dbtp` 为线性峰值的 20 log₁₀ 换算，最低 −120 dBTP。这是四倍插值估计，未经认证。

## 复跑

```sh
cargo run --locked -p kokoro-dsp --example programme
cargo test --locked -p kokoro-dsp -p kokoro-ffi programme
```

单声道 1 kHz 正弦每秒将幅度从 0.1 依次降至 0.001、0.00001。三秒内完整窗口 27 个，绝对门限后 20 个，相对门限后 10 个。跨段的三个重叠窗包含前段信号，综合响度略低于首秒单独测量的约 −23 LUFS。

| 采样率 | 综合响度 LUFS | 真峰值 dBTP |
| ---: | ---: | ---: |
| 44100 | −23.7065 | −20.0001 |
| 48000 | −23.7093 | −20.0000 |
| 96000 | −23.7266 | −20.0000 |
| 192000 | −23.7363 | −20.0000 |

另测仅两帧的单声道 `[1.0, 1.0]`，无完整窗口，插值峰值 1.26427（+2.0368 dBTP）。同时验证短片不会参与响度门控，结尾峰值仍可检出。
