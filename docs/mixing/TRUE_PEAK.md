# 主输出真峰值限幅

当相邻采样点之间的重建波形可能超过上限时，可在 Master 效果链末端安装 `TruePeakLimiter`。单声道和双声道均可用，左右声道共用同一条增益曲线。普通 `Limiter` 继续提供零延迟或指定前瞻的采样峰值限幅。

## 接入

以下按 48 kHz、5 ms、−1 dBTP 举例。传入线性振幅，允许 0.01–1。延迟为 **包含插值检测的总帧数**，允许 70–65535 帧。控制线程负责构造滤波系数和分配环缓冲。上限、延迟和 100 ms 释放时间固定，没有新增 Parameter 目标。

```rust
use kokoro::prelude::*;

fn protect(c: &EngineControl) -> Result<usize, EngineError> {
    let frames = 240;
    c.set_bus_latency_compensation(BusId::MASTER, frames)?;
    let limiter = TruePeakLimiter::new(10_f32.powf(-1. / 20.), frames as u16).unwrap();
    c.add_bus_effect_with_id(BusId::MASTER, Box::new(limiter))
}
```

```c
uint32_t slot;
if (kokoro_engine_set_bus_latency_compensation(engine, 0, 240) == KOKORO_OK &&
    kokoro_engine_add_true_peak_limiter(engine, 0, 0.89125094f, 240, &slot) == KOKORO_OK) {
    /* slot can be passed to kokoro_engine_set_bus_effect_bypass */
}
```

- Rust 构造失败返回 `None`。C 入口要求有效的输出指针，仅成功时写入插槽。Godot 的 `AudioManager.add_true_peak_limiter("Master", db_to_linear(-1.0), 240)` 返回插槽，失败返回 −1。
- 补偿预算要覆盖最长串联路径。比如先用 256 帧卷积，再加 240 帧限幅，汇合预算至少 496 帧。开启补偿后，旁路干声仍延迟相同帧数。离线输入结束后，单独的限幅器追加对应延迟帧数的静音即可输出最后一个样本。
- 上限作用于全湿效果的输出。旁路或交叉淡化会混入未经处理的干声。下游增益、另一路混音、重采样和有损编码都可能改变峰值。需要检查导出文件时，对最终 PCM 运行[离线分析](PROGRAMME.md)。

## 检测和延迟

使用 24 抽头 Blackman 窗 sinc，检查原采样和每个间隔内的 15 个插值点。插值点额外留约 0.052 dB 余量。实时表和离线分析保持 4 倍插值，包含在限幅器的 16 倍网格中。真峰值为有限带宽重建估计，未经认证，不能保证任意数模转换器的模拟峰值。

限幅器按固定帧数计算线性增益段，段长为 `H = floor((delay - 22) / 2)`。每个插值窗口最多涉及三个相邻增益节点。把每个输入样本按它在增益段内的位置分给两个端点，插值结果可写为 `a*g0 + b*g1 + c*g2`。把 a、b、c 分别按正负求和，取两组绝对值的较大者作为界限，约束所有涉及的节点。即使增益随时间变化，检测也覆盖这段变化产生的插值峰值。最后一个相关输入离开窗口后再确定增益，最短延迟为 2 × 24 + 22 帧。若整个窗口的绝对值都小于由滤波器系数绝对值之和算出的安全界限，则跳过插值运算，仍更新采样历史。

## 复测

```sh
cargo test --release --locked -p kokoro-dsp --test true_peak -- --nocapture
cargo test --release --locked -p kokoro-engine --test latency --test realtime true_peak
for i in 1 2 3; do cargo run --release --locked -p kokoro-dsp --example true_peak; done
```

- 左声道为采样率四分之一的偏相位信号，采样峰值 0.78，限幅上限 0.8。四档采样率的 4 倍全段测量结果一致，普通前瞻限幅输出 **1.116846**，真峰值限幅输出 **0.795229**。
- 另测 48 kHz 下的 16 kHz 渐入渐出信号，峰值位于显示表的相位之间。4 倍读数为 0.776845。测试用独立的 f64 实现对同一窗函数做 64 倍重建，输入为 **0.804213**，输出为 **0.794661**。头尾均补零，包含插值尾部。
- 70、71、96、221、240、961 帧延迟下，随机电平突变、末尾双脉冲和反相不等幅双声道测试通过。1、7、37、257 帧分块与 512 帧输出逐样本一致。引擎测试验证同帧干湿抵达、旁路恢复和渲染期零分配、零释放。

Apple M5 Pro、macOS arm64、Release，双声道 256 帧，5 ms 延迟。每档每种输入预热 64 块，再测 4096 块，运行三轮。表中为三轮 p99 的中位数和所有块的最大值，单位 µs。低电平输入为同一信号的 0.1 倍。

| 采样率 | 普通前瞻 p99 | 真峰值 p99 | 真峰值最大 | 低电平真峰值 p99 / 最大 |
| --- | ---: | ---: | ---: | ---: |
| 44.1 kHz | 1.000 | 38.542 | 114.583 | 2.542 / 14.792 |
| 48 kHz | 1.000 | 37.667 | 73.625 | 2.500 / 18.959 |
| 96 kHz | 0.958 | 38.000 | 103.042 | 2.666 / 30.500 |
| 192 kHz | 1.083 | 38.542 | 88.042 | 5.583 / 34.667 |

真峰值模式两种输入共 98,304 块，0 块超周期。48 kHz 下强信号 p99 约占 5.333 ms 块周期的 0.71%，效果器及其缓冲估算 3976 字节。计时只覆盖单个效果器的离线处理，未包含声卡、解码或其他混音开销。
