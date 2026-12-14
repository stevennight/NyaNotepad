# NyaNotepad 技术架构与选型备忘

## 1. 总体分层原则

从第一天起采用 **Cargo Workspace** 分层，彻底隔离“文本内核”与“桌面 GUI”：

```text
NyaNotepad/
├── crates/
│   ├── nyanotepad-core/      # 文本缓冲、大文件 mmap、编码、换行、增量恢复日志、流式搜索、分块 Diff
│   ├── nyanotepad-syntax/    # 语法高亮与词法/AST 增量解析（可降级）
│   └── nyanotepad-app/       # 桌面 GUI、窗口/标签管理、IME 输入、视口渲染、系统集成
├── docs/
└── benches/                  # 大文件打开、滚动、搜索、编辑恢复的基准测试
```

**解耦的价值**：
- 所有最难、最核心的大文件逻辑都在 `nyanotepad-core`，可以用单元测试和 benchmark 独立验证（例如直接测 1GB 文件的打开耗时、内存峰值、崩溃恢复正确性）。
- GUI 框架即使未来迭代或更换，核心引擎完全不受影响。

---

## 2. 核心引擎 (`nyanotepad-core`) 关键技术选型

| 模块 | 推荐方案 | 说明 |
| --- | --- | --- |
| 文本数据结构 | **混合 Piece Table（原文件 `memmap2` 只读片 + 内存 Append Buffer）**，或中小文件用 `ropey` | 纯 `ropey` 打开 2GB 文件仍需全部读入内存建树；**Piece Table + `mmap`** 可以做到秒开 GB 级文件且几乎零初始内存占用，修改只写进小的追加缓冲区。 |
| 行号索引 | **分块稀疏行偏移索引 + 后台增量构建** | 打开超大文件时先索引首屏附近，后台异步扫全文件统计换行符偏移（用 `memchr` SIMD 加速，每秒可扫数 GB），UI 不阻塞。 |
| 编码识别与转码 | `encoding_rs` + `chardetng` | Firefox 同款引擎，性能极高，完美覆盖 UTF-8 / UTF-16 / GB18030 / GBK / Big5 / Shift-JIS。 |
| 搜索与正则 | `memchr` / `regex` / `grep-searcher`（ripgrep 核心 crate） | 原生流式分块搜索，支持取消、进度汇报、结果限流，不拷贝全文。 |
| 存档与崩溃恢复 | **WAL 操作日志（自定义带魔数与版本号的二进制/JSONL 帧）** | 每次编辑批次追加增量操作；支持校验和、定期压缩（compact）与崩溃重放。 |
| 文件监听 | `notify` + 去抖 + 元信息/分块抽样校验 | 监听外部修改，绝不静默覆盖内存脏数据。 |
| 语法高亮 | `tree-sitter`（常规文件）+ 轻量可视区词法器（大文件降级） | `tree-sitter` 适合增量代码编辑；超过阈值（如 > 20MB 或单行 > 10KB）自动切换为仅高亮可见窗口的快速词法器或纯文本。 |

> **关于 `mmap` 的工程注意点**：
> 外部进程截断正在 `mmap` 的文件可能触发 `SIGBUS`（Unix）或访问异常（Windows）。工程上常见两种稳妥做法：
> 1. 大文件读取采用 **Paged File Cache（定长页缓存，如每页 64KB～256KB + LRU 淘汰）** 通过 `pread` / `seek_read` 按需读盘，完全免疫 `SIGBUS`，内存有严格上限，且在 SSD 上速度几乎与 `mmap` 无异；
> 2. 或者仅在受控场景使用 `mmap` 并做好变更保护。
> **推荐优先评估“Paged File Cache + Piece Table”**，对个人开发者来说更安全、跨平台行为最一致，几乎不会遇到诡异的系统信号崩溃。

---

## 3. Rust 原生 GUI 选型结论（已拍板：**Iced 0.14**）

经 Milestone 0 实测对比 **Iced 0.14** 与 **GPUI 0.3**，最终正式选定 **Iced 0.14**（启用 `advanced-shaping`）：

- **选定 Iced 0.14 的原因**：
  1. **零重型工具链门槛**：纯 Rust 通过 `wgpu` + `naga` 编译着色器，macOS 仅需 Command Line Tools（无需 15GB+ 完整 Xcode），对个人开发、开源贡献者和跨平台 CI 均极友好；
  2. **中文 IME 与 CJK 排版实测过关**：开启 `advanced-shaping` 特性后，macOS 中文拼音 IME 输入与中英混排正常；
  3. **512MB 虚拟滚动顺滑且内存平稳**：配合 `nyanotepad-core` 按需读视口，拖动滑块微秒级响应、内存占用极低；
  4. **关键工程踩坑备忘**：
     - 必须启用 `iced` 的 `advanced-shaping` 特性，否则中文/CJK 字形不显示；
     - 绝不使用无过滤的 `iced::event::listen()`，否则会捕获 `Window::RedrawRequested` 形成重绘死循环导致 GPU 缓冲暴涨（如需全局事件监听，必须用 `event::listen_with` 显式过滤）。
- **淘汰 GPUI 0.3 的原因**：
  - `gpui_platform_apple` 在 macOS 构建期硬依赖完整 Xcode.app 的 `xcrun metal` 编译器（体积过重），且依赖树庞大（587 crates）、API 仍处于快速变动期，不符合 `NyaNotepad` 轻量纯粹的工程目标。

---

## 4. Milestone 0 实测基线（1 GiB / 838 万行日志）

- 打开 1 GiB 文件 + 首屏渲染 60 行：**`4.67 ms`**（目标 `< 50 ms`）
- 索引未完成前秒跳文件尾部：**`13.75 µs`**
- 全量 SIMD 行号扫描（838 万行）：**`119.9 ms`（`8.34 GiB/s`）**
- LRU 页缓存常驻占用：**`0.62 MiB`**（硬上限 `32 MiB`）

---

## 5. 下一步（Phase 0 MVP）

1. 清理临时 `poc/` 目录，正式创建 `crates/nyanotepad-app`（基于 Iced 0.14）。
2. 在 `nyanotepad-app` 中落地 Phase 0 MVP：
   - 现代极简主窗口（单行标签栏 + 底部交互式状态栏 + 浅/深色主题 + 命令面板）；
   - 接入 `nyanotepad-core`（多标签、GB 级文件秒开、可编辑、编码/换行符无损读写）；
   - 无感持久会话 + 实时 WAL 崩溃恢复 + 外部变更检测与顶部非阻塞冲突横幅；
   - 便携模式（`portable.flag`）与自定义数据目录设置。
