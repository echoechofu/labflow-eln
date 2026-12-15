# GitHub 公开发布与应用内更新

LabFlow 0.1.9 的 macOS 与 Windows 版均使用 Tauri v2 updater，从公开仓库 `echoechofu/labflow-releases` 的最新 GitHub Release 读取 `latest.json`。应用启动时静默检查。发现更高版本后，系统先询问是否下载，下载完成并通过 updater 签名校验后，再询问是否安装并重启。

## 两种签名互不替代

- macOS `.app` 继续使用 ad-hoc 签名，不使用 Apple Developer Program、Developer ID 或 notarization。
- updater 的 `.app.tar.gz`、Windows NSIS 更新包必须使用 Tauri updater 私钥签名。该签名用于防止更新文件被替换，不能关闭，也不能消除 Gatekeeper 或 SmartScreen 提示。

公开密钥已写入 `eln-app/src-tauri/tauri.conf.json`。本机私钥保存在 `~/.tauri/labflow-updater.key`，不属于 Git 仓库。私钥丢失后，已经安装的客户端将无法验证用新密钥签名的后续更新，因此必须单独做加密备份，不能上传到 Release、提交到 Git 或发送给用户。

## GitHub Actions secrets

源码仓库需要配置两个 secrets：

- `LABFLOW_UPDATER_PRIVATE_KEY`：`~/.tauri/labflow-updater.key` 的完整内容；
- `LABFLOW_RELEASES_TOKEN`：可向 `echoechofu/labflow-releases` 创建 Release 并上传文件的 token。

可在已登录 GitHub CLI 的开发机执行：

```bash
gh secret set LABFLOW_UPDATER_PRIVATE_KEY \
  --repo echoechofu/labflow-eln \
  < ~/.tauri/labflow-updater.key

gh secret set LABFLOW_RELEASES_TOKEN \
  --repo echoechofu/labflow-eln
```

第二条命令会交互式读取 token。不要把 token 写进 shell 历史、工作流或源码。

## 发布流程

1. 将 `eln-app/package.json`、`eln-app/src-tauri/Cargo.toml` 和 `eln-app/src-tauri/tauri.conf.json` 中的应用版本同步为 `0.1.9`。检查 `package-lock.json` 与 `Cargo.lock` 中的应用版本。
2. 将代码推送到源码仓库。两条工作流使用相同的提交、发布说明和 `release_tag`。标签须为 `v` 加应用版本，本次为 `v0.1.9`。
3. 在 Actions 中分别运行 **Build and publish macOS release** 和 **Build and publish Windows release**。先保持 `publish=false`，下载并验收两个平台的构建产物。
4. 验收通过后，设置 `publish=true`，先运行 macOS 工作流。确认公开 Release 中已包含 macOS 更新包及其 `.sig` 文件。
5. 再设置 `publish=true` 运行 Windows 工作流。它会读取同一标签的 macOS 签名，上传 Windows 安装包，并用包含两个平台的清单更新 `latest.json`。
6. 检查公开 Release 的 `latest.json`，确认版本为 `0.1.9`，且 `darwin-aarch64` 与 `windows-x86_64` 均包含对应下载链接和签名。如果重新发布 macOS 包，需再次运行 Windows 发布步骤以恢复双平台清单。

macOS 工作流在 Apple Silicon runner 上构建 ZIP、DMG 和 updater archive，验证 ad-hoc 签名，并生成 `SHA256SUMS-macOS-aarch64.txt`。Windows 工作流仅发布 NSIS `Setup.exe` 安装包，生成 updater 签名和 `SHA256SUMS-Windows-x64.txt`，并验证安装包没有 Authenticode 签名。

## 首次启用和测试

macOS 0.1.6 及更早版本、Windows 0.1.5 及更早版本没有 updater。用户需要先手动安装对应平台的 0.1.7 或更高版本，之后才会收到应用内更新提醒。

端到端测试可使用已安装 0.1.8 的 Mac 和 Windows 设备。发布 0.1.9 后，分别检查以下过程。

1. 启动 0.1.8 后出现更新至 0.1.9 的系统确认窗口；
2. 拒绝时不下载，下次启动仍会提醒；
3. 接受后显示下载进度；
4. 下载完成后出现安装与重启确认；
5. 重启后应用版本已更新，本地 SQLite 和附件仍存在。

ad-hoc 签名不会获得 Apple 的开发者身份信任。首次安装、更新后系统重新评估应用，或 macOS 安全策略变化时，用户仍可能需要在“系统设置 → 隐私与安全性”中手动允许打开。该发布方式不能保证完全没有 Gatekeeper 提示。
