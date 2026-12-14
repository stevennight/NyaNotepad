# NyaNotepad

一个基于 **Rust 原生 GUI** 的现代、开源、本地优先通用文本编辑器，面向 **大文件秒开** 与 **日常高频文本处理** 场景，定位为 Notepad++ / Notepad-- 的干净替代品。

## 为什么做这个项目？

- **自主可控、纯粹工具**：远离 Notepad++ 的立场争议与不可预测性，也避免 Notepad-- 走向闭源/收费后无法自主修复痛点的问题。
- **把“绝不丢数据”做到位**：解决 Notepad-- 等工具缺乏可靠存档点、强制关闭或崩溃即丢内容的问题。
- **真正的大文件一等公民**：不走 WebView / 全量加载进内存的老路，从底层文本结构、渲染、搜索到备份与 Diff，全部面向百 MB ～ GB 级文件重新设计。
- **与 `NyaMarkdownor` 清晰分工**：`NyaMarkdownor` 继续专注 Markdown 沉浸式写作（含所见即所得）；`NyaNotepad` 专注通用文本与大文件底座，后期再在此底座上增加轻量 Markdown 语法/大纲/预览支持。

## 目标平台

- **一等支持**：Windows、macOS
- **尽力支持**：Linux（借助 Rust 跨平台能力保持兼容，不强求前期投入大量适配精力）

## 文档导航

- [详细架构与产品设计 (`docs/DESIGN.md`)](docs/DESIGN.md)
- [产品理念与功能规划 (`docs/VISION.md`)](docs/VISION.md)
- [Rust 技术架构与选型备忘 (`docs/ARCHITECTURE.md`)](docs/ARCHITECTURE.md)
- [项目开发规范 (`AGENTS.md`)](AGENTS.md)

## 当前状态

**Phase 0 ～ Phase 3 全部核心路线图已落地并通过 15/15 无头回归测试**：
- `nyanotepad-core`：Paged File Cache + 原始编码字节 Piece Table + SIMD 稀疏行索引（1 GiB 首开 `4.67 ms`、全量索引 `8.34 GiB/s`）+ WAL 崩溃恢复 + 原子安全保存 + 版本化会话持久化 + 流式查找/多文件搜索 + 文本工具集 + 分级 Diff（行级 + 64KB 分块 BLAKE3 大文件对比）+ 内容寻址增量历史存档点 + Markdown 大纲提取 + `bootstrap.toml` 自定义数据目录重定向。
- `nyanotepad-app`：基于 **Iced 0.14**（`advanced-shaping` + `highlighter` + `markdown`）的现代极简桌面端，支持深/浅色层次主题、无边框融合编辑区与实时 `Ln/Col` 行列号、多语言代码语法高亮、Markdown 大纲与原生侧边实时预览、多标签、中文 IME、GB 级大文件虚拟视口、流式查找替换、文件夹侧边栏与多文件搜索、窗口内左右分屏、差异对比 Diff 视图、历史存档点面板、日志实时追踪 `tail -f`、居中浮层命令面板（`Cmd/Ctrl+Shift+P`）与设置面板（`Cmd/Ctrl+,`，支持自定义数据/恢复目录搬出 C 盘）。

### 本地运行

```bash
cargo test --workspace
cargo run --release -p nyanotepad-app
```
