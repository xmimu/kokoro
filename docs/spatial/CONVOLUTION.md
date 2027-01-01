# 分区卷积混响

给纯湿返回总线安装 `ConvolutionReverb`，再从其他总线、声源区域或监听区域发送声音。以下示例以已解码、拥有使用权的脉冲响应（IR）为输入。引擎不随附房间实测录音。

```rust
fn install(control: &kokoro_engine::EngineControl, ir: &[f32], rate: u32)
    -> Result<usize, kokoro_engine::EngineError> {
    use kokoro_types::BusId;
    let wet = control.create_bus("Wet", None)?;
    control.set_bus_latency_compensation(BusId::MASTER, kokoro_dsp::CONVOLUTION_LATENCY)?;
    control.add_convolution_reverb(wet, ir, 2, rate)
}
```

- 输入为交错 f32 单声道或立体声 PCM。1–131072 帧，每个样本须有限且在 ±16 内，整段全零会拒绝。传入的采样率必须等于引擎采样率。请在离线或加载阶段完成解码、重采样、增益和授权检查。控制线程预计算 IR 频谱，返回后即可释放调用方 PCM。
- 激励取左右均值，反相输入会相消。单通道 IR 输出到左右两耳，双通道 IR 分别卷积，单声道设备取左右结果均值。没有自动归一化，注意预留峰值余量。采样点 0 的直达分量也会保留，用于并联时按需要预先处理。
- 均匀分区长 256，FFT 长 512。算法延迟固定 256 帧，48 kHz 约 5.33 ms。补偿组预算需覆盖最长串联效果延迟，旁路路径也会对齐。IR 自身的前导静音属于声学延时。离线输入结束后追加 `256 + IR帧数 - 1` 帧零以排完尾声。旁路会把输入原样送往返回总线，要仅移除混响可淡出发送。
- C 调用 `kokoro_engine_add_convolution_reverb(engine, bus, pcm, sample_count, channels, rate, &index)`。长度按浮点数个数计，两个指针必填，成功才写入效果索引。`KOKORO_CONVOLUTION_LATENCY` 和 `KOKORO_MAX_CONVOLUTION_FRAMES` 见 [C 头文件](../../crates/kokoro-ffi/include/kokoro.h)。
- [回调](../../crates/kokoro-dsp/src/convolution.rs)的输入历史、变换缓冲、系数和重叠尾段都在提交前分配。空输入分区跳过前向 FFT 及其后续乘加，仍推进尾段；重置只作废历史计数及当前输出，不遍历整个 IR。支持任意块长。极小回调会集中承受每 256 帧一次的计算，建议先实测最大耗时。

## 复测

```sh
cargo test -p kokoro-dsp -p kokoro-engine -p kokoro-ffi --test convolution
cargo test -p kokoro-engine --test realtime convolution
cargo run --release -p kokoro-dsp --example convolution_probe
```

测试覆盖逐样本时域对照、正负系数、左右声道、错位分块、满长尾音、重置、补偿预算拒绝、并联脉冲、等延迟旁路、C 错误与渲染线程零分配。基准使用合成 IR，无音频文件输入。每轮每种配置累计 1048576 个样本帧，统计 `process`，不含引擎其余工作和音频设备。Apple M5 Pro、macOS arm64、48 kHz，优化前后交错三轮。表中 p95 和 p99 取三轮中位数，最大值与超时合并全部样本。耗时单位为微秒。

| IR 帧 / 声道 | 激励 / 块长 | 原 p95 | 现 p95 | 现 p99 | 原最大 / 现最大 | 原超周期 / 现超周期 |
|---|---|---:|---:|---:|---:|---:|
| 48000 / 2 | 连续 / 256 | 73.08 | 71.08 | 93.00 | 309.04 / 242.58 | 0 / 0 |
| 48000 / 2 | 脉冲 / 256 | 59.83 | 4.38 | 8.12 | 187.12 / 35.25 | 0 / 0 |
| 131072 / 2 | 连续 / 64 | 166.29 | 166.17 | 196.83 | 4404.17 / 1046.17 | 5 / 0 |
| 131072 / 2 | 连续 / 256 | 197.92 | 188.92 | 251.54 | 7635.50 / 539.83 | 4 / 0 |
| 131072 / 2 | 脉冲 / 256 | 154.33 | 4.08 | 7.25 | 432.58 / 39.50 | 0 / 0 |

优化前每个有效历史分区都参与乘加，双通道逐个遍历历史。优化后复用同一输入谱并跳过零历史，主要收益来自短促声音的尾段。满长立体声实例约 3176168 字节，64 帧下最高一次约占周期 78.5%，不能据此承诺设备无欠载。并发编译和系统调度也可能影响尖峰。
