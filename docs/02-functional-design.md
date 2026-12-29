# 02. 功能设计手册（Functional Design Specification）

## 1. 已确认设计约束
- 渲染架构：方案 B（Rust + Direct2D 常驻任务栏/悬浮条 + 按需拉起/空闲 60s 销毁的 Tauri v2 主面板）。
- Antigravity (Gemini)：允许受控只读本机 `127.0.0.1` 回环探测，支持独立开关与 SQLite 缓存降级；**不支持自动锚定**。
- Codex 自动锚定：默认关闭（知情开启），启用后强制 `--ephemeral`（不留痕于 Codex 桌面端历史列表）、`--web-search disabled`、只读空目录。

## 2. UI/UX 视觉规范
- **色板（Dark 默认）**：面板底 `#0F1523`、卡片底 `#161E31`、边框 `#212D46`、控件 `#1C253B`、Gemini 蓝 `#4E98FF`、Codex 翠绿 `#2ECC8F`、Cursor 紫 `#9B7BFF`、警告橙 `#F59E0B`、危险/退出红 `#F06A78`（按钮底 `#3B1E28`）。
- **字体**：`Segoe UI Variable` + `Microsoft YaHei UI`，所有数字启用 `tabular-nums`。
- **三大界面形态**：
  1. **任务栏迷你状态条**：支持 `compact_2x2`（`● G 100%  ● C 93%` / `● Cu 100%  ↻ 4h50m`）、`single_line` 与竖向任务栏 `vertical`。
  2. **置顶悬浮条**：可拖拽磁吸、全屏自动隐藏、锁定鼠标穿透（按 `Alt` 临时拖动）。
  3. **主弹出面板（348px 宽）**：顶栏（`刷新` 30s 冷却 / `任务栏✓` / `悬浮条` / 设置 / 审计日志）、平台卡片（Gemini 4 池、Codex 周+5h+锚定摘要、Cursor 备用扩展）、底栏（`开机自启` / `频率 5·15·30 分钟或仅手动` / `退出`）。

## 3. 核心状态机与边界条件
- **`ActiveCountdown` 判据**：只要 `resets_at_utc.is_some() && resets_at_utc > now_utc`，即便 `remaining_percent == 100.0`，也必须判定为“倒计时进行中”，显示 `重置 HH:mm (XhYm)`（跨天显示 `MM-DD HH:mm`）。
- **`FullStandby` 判据**：`resets_at_utc.is_none()` 或显式未启动标记且 `remaining_percent >= 99.9%`，显示 `重置 满额（使用后开始计时）`。
- **`WindowExpiredPending` 判据**：`resets_at_utc <= now_utc`（不显示负数倒计时）。
- **Codex `window_minutes` 分类规则**：绝不硬编码 `primary = 5h`，一律按 `window_minutes <= 360` → `codex_5h`、`window_minutes >= 1440` → `codex_weekly`（实测 `prolite` 套餐把 10080 分钟放在 `primary` 且 `secondary: null`）。

## 4. 自动锚定闭环（Codex）
前置守卫顺序：`kill_switch == false` → `codex.enabled == true` → 非静默时段 → 熔断未跳闸 → 近 `120s` 无人工新对话 → SQLite `anchor_leases` 周期桶唯一锁（`{provider}:{pool}:{reset_epoch_bucket}`，300s 量化）原子占锁 → 执行无痕禁网 `codex exec` → 校验 `new_resets_at > old_resets_at`（若相等视为边界早触，延迟 60s 补试 1 次；若 `401/403` 或风控限流立即零重试跳闸熔断）→ 写入脱敏审计日志 → 发送 Windows Toast 通知。

## 5. 本地存储
- 配置：`%APPDATA%\AIQuotaMonitor\config.json`（便携模式下为 `<exe_dir>\data\config.json`），采用临时文件 + `fsync` + 原子替换 + 3 份 `.bak` 滚动备份。
- 数据库：`%LOCALAPPDATA%\AIQuotaMonitor\state.db`（WAL 模式，`PRAGMA user_version` 迁移前自动 `VACUUM INTO` 备份），包含 `quota_snapshots`、`anchor_leases`、`anchor_audit_logs`、`provider_health`。
