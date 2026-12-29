# 03. 避坑经验（Pitfalls & Lessons Learned）

## 1. 合规与风控坑
- **P1 宿主 Refresh Token 冲突**：绝对禁止自行向 OAuth 端点调用 `refresh_token` 或回写宿主凭证文件；仅只读使用当前有效状态，遇 `401/403` 立刻挂起并提示回原客户端重登。
- **P2 重复锚定**：休眠唤醒或边界微秒抖动容易导致同周期重复触发。通过 SQLite 300s 量化周期桶唯一主键 `anchor_leases`、近 120s 人工活跃避让、401/403 零重试熔断三重防线根治。
- **P3 默认配置加载 MCP / 联网搜索**：直接运行 `codex exec` 会读取用户 `config.toml`。必须强制传 `--web-search disabled --ignore-user-config --ignore-rules --no-read-memories --no-subagents --sandbox read-only --ephemeral` 并在空目录运行。
- **P4 陈旧 `codex.exe` 与线程写锁**：本机 `%LOCALAPPDATA%\OpenAI\Codex\bin` 下同时存在旧版与哈希子目录新版。按“运行中进程路径 → 最新 `LastWriteTime` 子目录 → `PATH`”定位，且始终用 `exec` 新建独立无痕会话规避 `active_writer_conflict`。
- **P5 高频手动刷新**：通过 `Singleflight` 合并并发请求 + 手动刷新 30s 硬冷却 + 自动刷新 ≥ 5 分钟硬下限防护。

## 2. Windows 11 系统级坑
- **W1 任务栏 `WS_CHILD` 黑屏**：Win11 23H2/24H2 为 XAML/DWM 合成任务栏。使用 `WS_POPUP | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED` + Direct2D premultiplied BGRA DIB + `UpdateLayeredWindow`。
- **W2 `explorer.exe` 重启**：监听 `RegisterWindowMessageW("TaskbarCreated")` 自动重定位 `Shell_TrayWnd` / `TrayNotifyWnd`。
- **W3 全屏遮挡**：结合 `SHQueryUserNotificationState` 与前台窗口矩形覆盖检测，全屏视频/游戏自动隐藏。
- **W4 多屏混合 DPI**：声明 `PerMonitorV2`，监听 `WM_DPICHANGED`，按显示器物理像素独立布局。
- **W5 杀软误报与 UAC**：开机自启仅写 `HKCU\...\Run`，绝不使用 UPX 加壳或进程注入。

## 3. 时间、调度与多源坑
- **T1 睡眠挂起定时器停走**：所有重置判断以权威 UTC 时间对比 `SystemTime::now()`，并监听 `WM_POWERBROADCAST` 唤醒后重算。
- **T2 本机时钟偏差**：默认附加 `+15s` 基础缓冲与 `[5s, 25s]` 随机抖动；若回执 `new_resets_at == old_resets_at` 延后 60s 补锚 1 次。
- **T3 Antigravity 双实例**：本机同时存在 `Antigravity.exe`（桌面端）与 `Antigravity IDE.exe` 两个 `language_server` 进程；支持 `preferred_host`（`auto` / `desktop_app` / `ide`）并缓存 `(pid, port)`。
- **T4 多池独立重置**：按 `(provider_id, pool_id)` 独立存储，任务栏默认显示全局最早重置的已激活窗口。

## 4. Tauri v2 / WebView2 坑
- **F1 WebView2 长期内存膨胀**：主面板空闲 `60s` 后调用 `window.destroy()` 释放整个 Chromium 进程组。
- **F2 点击任务栏关闭时闪现重弹**：记录主面板失焦单调时间戳 `last_blur_at`，`200ms` 内的任务栏单击视为关闭动作不重新弹出。
- **F3 后台空转**：原生任务栏仅在分钟变化或快照变更时重绘；隐藏期间前端无运行定时器。
