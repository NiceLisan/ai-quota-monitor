# AI Quota Monitor

Windows 11 轻量级 **AI 额度与重置周期监控器**，精确监控 **Gemini (Google Antigravity)** 与 **Codex (OpenAI)**（预留 **Cursor** 扩展槽），并在 Codex 额度重置后以“无网络、只读、不留痕 (`--ephemeral`)”的极简对话自动锚定新周期起点，消除动态滚动窗口时间漂移。

## 核心架构（方案 B：混合原生轻量化）

- **常驻极轻量层（Rust + `windows-rs` + Direct2D/DirectWrite）**
  - 任务栏嵌入式迷你状态条（`WS_POPUP | WS_EX_LAYERED | WS_EX_NOACTIVATE` + `UpdateLayeredWindow`，规避 Win11 23H2/24H2 `WS_CHILD` DWM 黑屏）
  - 可拖拽磁吸置顶悬浮条（支持全屏自动隐身、多屏 DPI `PerMonitorV2`、鼠标穿透锁）
  - 电源唤醒（`WM_POWERBROADCAST`）、主题切换、`explorer.exe` 重建（`TaskbarCreated`）、前台应用聚焦感知（`SetWinEventHook`）
  - 后台无常驻 WebView2 进程，目标常驻内存 **< 25 MB**
- **按需富交互层（Tauri v2 + Vue 3 + TypeScript + Tailwind CSS）**
  - 暗色海军蓝高密度弹出面板，1:1 还原参考视觉
  - 隐藏空闲 `60s` 后自动销毁 WebView2（可配置为 `0` 热常驻），彻底杜绝长周期内存泄漏
  - 设置页采用「草稿编辑 + 显式保存并应用 / 还原」模式，防误改配置震荡
- **安全合规边界**
  - **Codex 采集**：被动只读 tail 解析 `%USERPROFILE%\.codex\sessions\**\*.jsonl` 中的 `token_count.rate_limits`（按 `window_minutes` 自动区分 `5h` 与 `周额度`，兼容 `plus` / `prolite`）
  - **Codex 自动锚定（默认关闭，知情开启）**：调用官方 `codex.exe exec --web-search disabled --sandbox read-only --no-read-memories --no-subagents --ignore-user-config --ignore-rules --skip-git-repo-check --effort low --verbosity low --reasoning-summary none --ephemeral --json -`
  - **Antigravity (Gemini) 采集**：可开关的 `127.0.0.1` 本机回环只读探针（`GetUserStatus` / `GetCommandModelConfigs`），令牌仅存于 `zeroize::Zeroizing<String>` 内存，绝不落盘或打日志；离线/关闭时自动降级至 SQLite L2 缓存
  - **绝不改写或刷新宿主凭证**，遇 `401/403` 立刻挂起并交还宿主客户端重登

## 下载与使用（GitHub Actions / Releases）

每次推送至 GitHub 均自动触发 [CI/Release Workflow](.github/workflows/ci-release.yml)，执行类型检查、单元测试、Clippy 严格检查、Release 构建、产物 `--self-check` 验收并上传可下载产物：

- `AIQuotaMonitor_<ver>_x64-setup.exe`：NSIS 安装包（免管理员 UAC）
- `AIQuotaMonitor_<ver>_x64.msi`：MSI 安装包
- `AIQuotaMonitor_<ver>_x64-portable.zip`：绿色便携版（内置 `portable.flag`，数据保存在同级 `data/`）
- `SHA256SUMS.txt`：SHA256 完整性校验文件

> 正式版本请前往仓库 **Releases** 下载；最新开发构建可在 **Actions** 对应运行页面的 **Artifacts** 下载。

## 本地开发与构建

前置条件：Windows 11、Rust stable MSVC (`1.82+`)、Node.js `20+`、`pnpm 10+`、Visual Studio 2022 C++ Build Tools。

```powershell
# 安装前端依赖
pnpm install

# 前端检查、测试与构建
pnpm typecheck
pnpm test
pnpm build

# Rust 检查与测试
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 打包发布（NSIS / MSI）与便携版
pnpm tauri:build
pwsh ./scripts/package-portable.ps1
```

## 工程文档

- [01-architecture.md](docs/01-architecture.md) — 功能架构文档
- [02-functional-design.md](docs/02-functional-design.md) — 功能设计手册
- [03-pitfalls.md](docs/03-pitfalls.md) — 避坑经验
- [04-delivery-plan.md](docs/04-delivery-plan.md) — 交付与验收计划
- [05-user-manual.md](docs/05-user-manual.md) — 用户手册
