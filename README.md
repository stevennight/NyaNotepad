# NyaNotepad

一个基于 **Rust 原生 GUI（Iced 0.14）** 的轻量、开源、防丢数据、大文件一等公民通用文本编辑器，定位为 Notepad++ / Notepad-- 的现代替代品。

## 核心亮点

- **统一自研虚拟代码编辑器 (`VirtualCodeEditor`)**：全文件大小（10 KB ～ GB+）统一无缝编辑、毫秒级虚拟视口、像素锁定行号槽、自动换行精准对齐、中文 IME、代码高亮、纵向缩进参考线、配对括号高亮与智能词项出现高亮。
- **百 MB ～ GB 级大文件性能**：基于有界 LRU 分页缓存（上限 32 MiB）、原始字节 Piece Table 与 SIMD 稀疏行索引——512 MiB（419 万行）文件打开首屏 `< 1 ms`，全量索引 `~42 ms (11.7 GiB/s)`，中段编辑 `~17 µs`，撤销 `< 1 µs`，内存占用稳定在 `< 1 MiB` 缓存量级。
- **绝不丢数据 & 无感恢复**：CRC32 校验增量 WAL 恢复日志、Notepad++ 风格无感会话持久恢复、原子两阶段异步保存、外部磁盘修改实时监测与防覆盖保护、内容寻址增量历史存档点，以及自定义数据目录搬出系统盘（`Cmd/Ctrl+,`）。
- **高频编辑与生产力工具**：
  - 像素锁定虚拟化查找结果列表（行内高亮命中词、2,000+ 结果 O(1) 滚动与 `F3/Enter` 自动跟随）、后台流式查找/替换与文件夹搜索；
  - 快速打开模糊搜索（`Cmd/Ctrl+P`）、命令面板（`Cmd/Ctrl+Shift+P`）、快捷键速查表（`Cmd/Ctrl+?`）；
  - 双栏可编辑分屏（`Cmd/Ctrl+\`）、分级差异对比 Diff（`Cmd/Ctrl+D`，支持行级与 64 KiB BLAKE3 大文件分块比对）、Markdown 大纲与实时预览、日志实时追踪 `tail -f`；
  - 4 套精选工作室主题（`Tokyo Dark` / `One Dark` / `GitHub Light` / `Warm Paper`），原样保留 UTF-8/BOM/GBK/GB18030/UTF-16 与 LF/CRLF/CR 换行符及未触碰字节。

## 下载与安装

前往 [Releases](https://github.com/stevennight/NyaNotepad/releases) 下载对应平台安装包：

- **macOS (Apple Silicon)**：`NyaNotepad_<version>_macos_arm64.dmg`（拖入 `Applications` 即可）
  > macOS 安装包使用 Ad-hoc 签名（未经过 Apple 公证）。首次打开若系统提示“无法验证开发者”或“已损坏”，在终端执行一次以下命令解除隔离属性即可：
  > ```bash
  > xattr -cr /Applications/NyaNotepad.app
  > ```
- **Windows (x64)**：`NyaNotepad_<version>_windows_x64.zip`（解压即用，支持便携模式）
- **Linux (x64)**：`NyaNotepad_<version>_linux_x64.tar.gz`

## 本地开发与构建

```bash
cargo test --workspace
cargo run --release -p nyanotepad-app
```

## 文档导航

- [详细架构与产品设计 (`docs/DESIGN.md`)](docs/DESIGN.md)
- [产品理念与功能规划 (`docs/VISION.md`)](docs/VISION.md)
- [Rust 技术架构与选型备忘 (`docs/ARCHITECTURE.md`)](docs/ARCHITECTURE.md)
- [项目开发规范 (`AGENTS.md`)](AGENTS.md)
