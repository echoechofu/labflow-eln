# LabFlow

LabFlow 是一个 local-first 的 macOS / Windows 实验管理与电子实验记录本（ELN）MVP。实验、Task、Protocol、Record、Sample、Result 和附件元数据保存在用户本机 SQLite，附件文件保存在同一用户数据目录的 `files/`；正式桌面运行时不依赖 Express 或 localhost HTTP API。

## LabFlow 0.1.9

- Tauri 桌面应用在 macOS 上提供 Apple Silicon 版 ZIP 和 DMG，在 Windows x64 上仅发布 NSIS `Setup.exe`。
- 周日历支持创建、编辑、删除 Task 和更新任务状态。点击「聚焦日程」收起全周都没有安排的小时，点击「全天」恢复 24 小时视图。跨夜任务按日期分段显示，点击任一段可打开原任务。
- Experiment 内只读 Task 关系图：支持分支、合流与孤立 Task；点击节点可打开既有 Task 详情。
- 内置细胞复苏、细胞传代、铺板、刺激、RNA 提取、逆转录、qPCR、WB、上清液、ELISA、CCK-8 等 Protocol 执行流程。
- Protocol Snapshot：创建 Record 时冻结版本与渲染后的实验正文，后续修改 Protocol 不会改写历史 Record。
- 自建 Protocol：可定义原 Sample 沿用、1→1、1→多或1→0，设置一个、多个或任意适用输入类型，并在 Record 中逐行登记真实输出。
- Protocol 驱动的 Sample/Result：支持输入选择、消耗、派生、孔板分孔、Result 与 Sample 分离及内部 lineage 完整性。
- Record 输出清单：按通用材料类别选择 Sample 类型，填写自定义名称、处理方式、处理时间和备注；可复用上一行，并将首次的类型序列保存为该 Protocol 的默认预填。
- qPCR、ELISA、CCK-8 共用独立的 Plate Mapping 与 Raw Data 骨架：保存 Sample × 检测项目映射、CSV/TSV 原文件及按孔位形成的 join dataset；当前不包含计算或分析 Result。
- Records 按 Task 的实验日期分组；可合并预览，通过系统打印保存 PDF（最多 8 张图片），或使用支持进度/取消的“低内存 PDF”逐页写盘（图像式 PDF，文字不可选中复制）。
- 每条 Record 的正文均可插入 PNG、JPEG、WebP 或 TIFF 图片，也可附加其他任意类型文件；原文件保存在工作区 `files/`，SQLite 只保存元数据和相对路径。
- Records 合并导出支持单独生成低内存 PDF，或生成包含同一份低内存 PDF 与所选 Records 全部原始附件的 ZIP。
- 数据管理可一键导出完整 `.labflow-backup` 工作区，并在校验 SQLite、外键、相对路径和文件 checksum 后恢复；导入前自动保留当前工作区恢复点。
- 导出清单、附件与 SQLite 均与源码目录隔离。

本归档不包含云同步、多人协作、自由图编辑，或任意 Word/PDF 自动转换为可执行 Protocol。

## 架构

```text
React UI
  → Tauri commands
  → local domain / repository
  → SQLite + local filesystem
```

开发网页兼容层可以使用 Express，但打包后的桌面应用使用 Tauri 直接访问本地领域层与 SQLite。

## Documentation

长期维护文档位于 [`../docs/`](../docs/)，涵盖当前产品边界、核心工作流、领域模型、Protocol 与 Sample lineage、架构/数据库说明，以及已接受的架构决策（ADR）。测试用户可直接阅读 [LabFlow 用户手册](../docs/product/user-guide.md)。

## 用户数据与源码隔离

正式桌面版的 canonical 用户数据目录为：

```text
macOS:   ~/Library/Application Support/LabFlow/
Windows: %APPDATA%\LabFlow\
```

两个平台的目录内都包含 `labflow.sqlite` 和 `files/`。

数据库中的附件和导出文件只保存相对路径，例如：

```text
files/exports/<export-id>/manifest.json
files/<attachment-id>/original.<ext>
files/<attachment-id>/preview.png
```

**数据文件、附件或运行时用户数据出现在 source/project directory 属于 P0 data-integrity failure。**

## 运行

前置条件：Node.js、Rust stable toolchain、Xcode Command Line Tools。

```bash
cd eln-app
npm install
npm run tauri:dev
```

构建 macOS MVP 发布包（会为整个 App bundle 加 ad-hoc 签名，再生成 ZIP 和 DMG；不替代未来的 Developer ID 签名与公证）：

```bash
npm run tauri:build
```

输出位置：

```text
src-tauri/target/release/bundle/macos/LabFlow-<version>-Apple-Silicon.zip
src-tauri/target/release/bundle/macos/LabFlow-<version>-Apple-Silicon.dmg
```

Windows 发布流程在 GitHub Actions 的 Windows 托管虚拟机中原生构建。要在 Windows 开发机上生成相同格式的安装包，可执行以下命令。

```powershell
npm run prepare:mcp-sidecar
npx tauri build --bundles nsis
```

输出位于 `src-tauri/target/release/bundle/nsis/`。

## macOS 下载与安装

从 [LabFlow Downloads](https://github.com/echoechofu/labflow-releases/releases/latest) 下载 `LabFlow-0.1.9-Apple-Silicon.zip` 或 DMG，解压或打开后将 `LabFlow.app` 拖入“应用程序”文件夹。macOS 版支持运行 macOS 12 或更高版本的 Apple Silicon Mac。应用内置 `labflow-mcp`，可按 [MCP 安装与使用指南](../docs/product/mcp-user-guide.md)接入 Codex 等本机 Agent。

如需验证下载完整性，可同时下载 `SHA256SUMS-macOS-aarch64.txt`，将它与 ZIP 放在同一目录。先在终端执行 `shasum -a 256 LabFlow-0.1.9-Apple-Silicon.zip`，再用 `cat SHA256SUMS-macOS-aarch64.txt` 查看官方值。若两者不同，请停止安装并重新下载。

当前发布包尚未经过 Apple Developer ID 签名与公证。首次尝试打开后若被 macOS 拦截，请打开“系统设置”→“隐私与安全性”，在“安全性”区域找到 `LabFlow was blocked to protect your Mac`，点击“仍要打开”（Open Anyway），再在确认窗口中点击“打开”。不要删除或移动 `~/Library/Application Support/LabFlow/`，其中保存用户的数据库和附件。

## Windows 下载与安装

Windows 10/11 x64 用户可从 [LabFlow Downloads](https://github.com/echoechofu/labflow-releases/releases/latest) 下载 `LabFlow-0.1.9-Windows-x64-Setup.exe`。安装包内置 `labflow-mcp` 和 updater。Windows 0.1.5 及更早版本需先手动安装 0.1.7 或更高版本，之后即可接收应用内更新。安装包没有 Authenticode 签名，可按 [Windows 安装与 SmartScreen 说明](../docs/product/windows-install.md)校验 SHA-256 并安装。

如果学校、医院或企业策略禁止运行未签名程序，请遵守组织策略并联系 IT 管理员，不要尝试绕过管理控制。

## 使用许可

LabFlow 采用 [PolyForm Noncommercial License 1.0.0](../LICENSE)。允许下载、个人使用、教学、学术研究、非商业研究、修改和非商业分发；**不允许商业使用**。商业授权请通过仓库 Issue 联系项目维护者。

## 让 Agent（WorkBuddy / Codex）控制 LabFlow

仓库提供完整的 MCP server + skill 组合，可被任何本地 Agent 复用：

- release 二进制：`eln-app/src-tauri/target/release/labflow-mcp`（stdio JSON-RPC）
- umbrella skill：`.agents/skills/labflow-agent/SKILL.md`
- 配套 module skill：`.agents/skills/labflow-calendar/SKILL.md`

一键安装（macOS）：

```bash
./scripts/install-labflow-mcp.sh
```

脚本会：构建 release binary、把 skill 装到 `~/.workbuddy/skills/`、把 server 写到 `~/.workbuddy/mcp.json`、若 `codex` CLI 在 PATH则自动 `codex mcp add labflow`，并跑一次 stdio smoke test。手工/跨平台步骤见 [`docs/setup/labflow-agent-install.md`](../docs/setup/labflow-agent-install.md)。

## 工程检查

```bash
npm run lint
npm run build:web
npm test
cargo +1.98.0 check --manifest-path src-tauri/Cargo.toml
cargo +1.98.0 test --manifest-path src-tauri/Cargo.toml
```

当前自验收覆盖：用户数据隔离、fresh migration、旧数据库迁移、重启持久化、样本类型规范化、Task Graph 布局与异常保护、Protocol 执行、Sample lineage、Result 分离、导出清单与冻结 Record 内容。

## 数据模型原则

- Task 关系储存在 `task_relations`，同一 Experiment 内的 `depends_on` 关系构成 DAG。
- Record 保存独立的 Protocol snapshot 与渲染正文；历史记录不引用可变模板。
- Sample 编号保持简洁：Experiment 编号加类型后缀；实验细节存于 metadata。
- Sample lineage 是内部完整性模型，不作为用户主要工作流的可视化对象。
- WB 等结构化测量产物写入 `results`，不伪装为 Sample；新版 qPCR、ELISA、CCK-8 的 Setup、Mapping 与 Raw Measurement 使用独立 `assay_*` 表，本阶段不创建分析 Result。

## 归档说明

此仓库用于保留当前可运行的 LabFlow MVP 状态。提交时不应包含：

- `node_modules/`
- `dist/`
- `src-tauri/target/`
- `data/`、`*.sqlite`、附件或导出文件
- 用户个人工作区文件
