# Kokoro（心）

Kokoro 是 Rust 游戏音频中间件。核心维护事件、声部、流式解码、混音和空间渲染，提供 Rust 与 C 接口。Godot 适配器、演示工程和导出验证由独立仓库 [kokoro-godot](https://github.com/xmimu/kokoro-godot) 维护。

最近发布版本为 0.4.0。0.5 混音和 0.6 空间音频已在开发分支集成，尚未发布。

## 维护文档

- [项目状态与路线图](docs/STATUS.md) · [引擎架构与运行时契约](docs/ARCHITECTURE.md)
- [混音与信号处理](docs/MIXING.md) · [空间音频与环境传播](docs/SPATIAL_AUDIO.md) · [HRTF 与双耳渲染](docs/HRTF.md)
- [测试与发布验收](docs/TESTING.md)

## 许可

代码采用 [MIT](LICENSE)。分发内置 Viking T 数据时须保留 [CC BY 4.0 署名和变更说明](crates/kokoro-hrtf/THIRD_PARTY_NOTICES.txt)。回归使用的 MIT KEMAR 数据另有[原始声明](tools/hrtf/fixtures/mit/THIRD_PARTY_NOTICES.txt)。
