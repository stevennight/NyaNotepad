# NyaNotepad

一款用 **Rust（Iced 0.14）** 编写的轻量级跨平台文本编辑器，主打**超大文件秒开、低内存占用与防丢数据**，定位为 Notepad++ / Notepad-- 的现代开源替代品。

## 核心特性

- **超大文件秒开与流畅编辑**：自研统一虚拟编辑器（`VirtualCodeEditor`），无论是几 KB 的脚本还是数百 MB / GB 级的日志与数据文件，均无需切换受限的“大文件只读模式”，直接浏览、编辑、撤销与保存。
  - **512 MiB（419 万行 UTF-8 + 中文混合日志）实测**：打开首屏 `< 1 ms`、全量行索引 `~42 ms (11.7 GiB/s)`、中段编辑 `~17 µs`、撤销 `< 1 µs`，内存分页缓存稳定在 `1 MiB` 以内（上限 `32 MiB`）。
- **防丢数据与无感恢复**：内置 CRC32 校验的增量 WAL 恢复日志、Notepad++ 风格的无感会话恢复、原子两阶段保存、磁盘外部修改实时监测（不静默覆盖未保存内容）、内容寻址历史存档点，并支持在设置（`Cmd/Ctrl+,`）中将缓存与恢复目录迁出系统盘。
- **原样保留文件格式**：完整支持 UTF-8 / UTF-8 BOM / GBK / GB18030 / UTF-16 LE & BE，自动保留原始换行符（LF / CRLF / CR）及未编辑区域的原始字节，不做静默改写。
- **趁手的日常编辑与导航体验**：
  - 像素对齐行号槽、自动换行、中文输入法（IME）、多语言代码高亮、纵向缩进参考线、配对括号高亮、智能同名词高亮、`Alt+↑/↓` 移动行与 `Cmd/Ctrl+/` 注释行；
  - 虚拟化查找结果列表（行内高亮命中词、`F3/Enter` 自动跟随）、流式查找替换、文件夹搜索、快速打开模糊搜索（`Cmd/Ctrl+P`）、命令面板（`Cmd/Ctrl+Shift+P`）与快捷键速查表（`Cmd/Ctrl+?`）；
  - 双栏可编辑分屏（`Cmd/Ctrl+\`）、文件差异对比 Diff（`Cmd/Ctrl+D`，大文件自动切换分块比对）、Markdown 大纲与实时预览、日志实时追踪 `tail -f`、文本排序/去重/JSON 格式化；
  - 4 套内置配色主题（`Tokyo Dark` / `One Dark` / `GitHub Light` / `Warm Paper`），支持便携模式。

## 下载与安装

前往 [Releases](https://github.com/NyaToriStudio/NyaNotepad/releases) 下载对应平台版本：

- **macOS (Apple Silicon)**：`NyaNotepad_<version>_macos_arm64.dmg`（拖入「应用程序」即可，支持软件内静默自动更新）
  > macOS 版本使用 Ad-hoc 签名（未经过 Apple 公证）。首次打开若系统提示“无法验证开发者”或“已损坏”，在终端执行一次以下命令解除隔离属性即可：
  > ```bash
  > xattr -cr /Applications/NyaNotepad.app
  > ```
- **Windows (x64)**：
  - 安装包（推荐，支持软件内一键静默自动更新）：`NyaNotepad_<version>_x64-setup.exe`
  - 便携版（解压即用）：`NyaNotepad_<version>_windows_x64.zip`
- **Linux (x64)**：
  - Debian / Ubuntu 安装包：`NyaNotepad_<version>_amd64.deb`
  - 通用压缩包：`NyaNotepad_<version>_linux_x64.tar.gz`

> 内置版本更新检查（支持 `正式版 / 测试版` 双通道与启动自动检查）及 SHA-256 校验后的**自动静默更新**（更新前自动持久化 WAL 与会话，重启后无缝恢复所有未保存草稿）。

## 本地构建与运行

```bash
cargo test --workspace
cargo run --release -p nyanotepad-app
```

## 文档

- [详细架构与产品设计 (`docs/DESIGN.md`)](docs/DESIGN.md)
- [产品理念与功能规划 (`docs/VISION.md`)](docs/VISION.md)
- [Rust 技术架构与选型备忘 (`docs/ARCHITECTURE.md`)](docs/ARCHITECTURE.md)
- [项目开发规范 (`AGENTS.md`)](AGENTS.md)
