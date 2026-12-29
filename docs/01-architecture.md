# 01. 功能架构文档（Architecture Document）

## 1. 第一性原理拆解

### 1.1 时间漂移（Reset Window Drift）的数学本质
主流 AI 订阅工具的 5 小时 / 7 天配额普遍采用**按首次使用动态滚动（Lazy-Start Rolling Window）**模型：窗口到期归零后并不自动开启下一周期，而是停留在“满额待激活”态，直至下一次有效请求到达时才重新计时。

设单周期固定时长为 $W$，第 $k$ 个周期重置后因未及时操作产生的响应延迟为 $\Delta t_k \ge 0$，则经历 $n$ 个周期后的累计漂移为：

$$D_n = \sum_{k=1}^{n} \Delta t_k$$

通过在权威重置时间 $t_{\text{reset}}$ 后叠加时钟偏差修正 $\delta_{\text{skew}}$、安全缓冲 $\delta_{\text{buffer}} = 15\text{s}$ 与随机抖动 $U(5\text{s}, 25\text{s})$ 发起一次极简锚定请求：

$$t_{\text{anchor}} = t_{\text{reset}} + \delta_{\text{skew}} + \delta_{\text{buffer}} + U(5\text{s}, 25\text{s})$$

可将单周期漂移收敛至 20–40 秒，周级累计漂移小于 1 分钟。

### 1.2 最小化 Token 与零污染锚定模型（仅 Codex）
实测本机 `codex-cli` 提供原生一等开关，可将系统提示、MCP 工具、项目规则、记忆与推理链压缩至理论下限，且无需模拟鼠标键盘（锁屏 `Win+L` 可执行）：

- `--web-search disabled`：强制关闭联网搜索。
- `--sandbox read-only --skip-git-repo-check` + 专用空工作目录 `<data_dir>/anchor-cwd`：零工作区上下文、零写盘。
- `--ignore-user-config --ignore-rules --no-read-memories --no-subagents`：零用户 MCP/规则/记忆膨胀，合法只读复用 `CODEX_HOME` 认证。
- `--effort low --verbosity low --reasoning-summary none`：抑制长思维链。
- `--ephemeral --json -`：不留痕于 Codex 桌面端历史列表，UTF-8 stdin 传入 `嗨，今天是什么时间？`，直接从 JSONL 事件流提取最新 `rate_limits.resets_at`。

### 1.3 安全与合规边界（绿 / 黄 / 红三色分级）
- **绿区（主路径）**：被动只读解析 `%USERPROFILE%\.codex\sessions\**\*.jsonl` 中的 `token_count.rate_limits`；调用官方 `codex exec` 创建禁网无痕锚定会话。
- **黄区（受控只读 IPC）**：用户可开关的本机 `127.0.0.1` 回环读取运行中 Antigravity `language_server`（`GetUserStatus` / `GetCommandModelConfigs`），令牌仅驻留于 `zeroize::Zeroizing<String>` 内存，严禁落盘、打日志或调用 `refresh_token`；遇 `401/403` 立刻挂起并交还宿主重登。
- **红区（绝对禁止）**：高频暴力轮询（< 5 分钟）、绕过风控/CAPTCHA、逆向加密协议、改写/覆盖宿主 OAuth 凭证、将任何凭证或会话上传至第三方服务器。

## 2. 系统分层架构（已确认方案 B：混合原生轻量化）

```mermaid
flowchart TD
    subgraph UI["桌面与任务栏 UI 层"]
        TB["任务栏胶囊（Win32 + Direct2D）"]
        FB["置顶悬浮条（Win32 + Direct2D 透明分层窗）"]
        TRAY["系统托盘 & Toast 通知"]
        POP["主弹出面板 & 防误改设置页（Tauri v2 + Vue 3，按需创建/空闲销毁）"]
    end
    subgraph CORE["核心调度与幂等状态机（quota-core）"]
        MODEL["领域模型与状态判定"]
        SCHED["双时钟调度器（Instant + UTC）"]
        ANCHOR["锚定编排器（租约锁 + 活跃避让 + 退避 + 熔断）"]
        STORE["SQLite WAL + 原子 config.json"]
    end
    subgraph PROV["采集与执行插件层（quota-providers）"]
        AGY["AntigravityProvider（回环只读 + 缓存降级）"]
        CDX["CodexProvider & CodexAnchorExecutor"]
        CUR["CursorProvider（预留扩展槽）"]
    end
    TB --> CORE
    FB --> CORE
    TRAY --> CORE
    POP <-->|Tauri IPC| CORE
    CORE --> PROV
    CORE --> STORE
```

## 3. 开源项目借鉴与取舍

| 参考项目 | 吸收长处 | 取舍 |
| :--- | :--- | :--- |
| `zioder/TaskbarQuota` | 多屏/竖向任务栏适配、悬浮窗兜底、前台活跃 IDE/终端聚焦优先 | 聚焦中/英简洁文案，暂不做 87 国语言 |
| `CodeZeno/Claude-Code-Usage-Monitor` | 严格只读复用本地登录态，不改写宿主凭证，失效交还宿主 | 不做多会话管理 Dashboard |
| `franksde/quota-monitor` | 实时探针 → 本地缓存/日志回放降级链、单探针隔离容错、周期桶幂等去重 | 不引入 Cloudflare Worker / Telegram 云端中继 |
| `cyberadityacode/ai-quota-monitor` | `127.0.0.1` 本机回环探测 Antigravity `language_server` 生命周期管理 | 升级为全局系统工具，回环可独立开关 |
| `rozsazoltan/quota-usage-monitor` | Rust 权威状态所有者、低内存渲染、设置页「草稿 + 手动保存/还原」 | 不捆绑重体积 WinUI 3 运行时，改用 Direct2D + 空闲销毁 WebView2 |
| `TrafficMonitor` | Win11 任务栏 `TrayNotifyWnd` 几何锚定、`TaskbarCreated` 恢复 | 放弃 `WS_CHILD`，采用 `WS_POPUP + WS_EX_LAYERED + WS_EX_NOACTIVATE` |

## 4. Crate 模块边界
- `crates/quota-core`：无 UI/网络耦合的纯领域核心（`model`、`config`、`storage`、`resilience`、`anchor`）。
- `crates/quota-providers`：插件化 `QuotaProvider` 与 `AnchorExecutor` 实现（`codex`、`antigravity`、`cursor`）。
- `crates/quota-win-surface`：原生 Win32 + Direct2D 任务栏/悬浮条渲染与电源/DPI/全屏/前台聚焦/自启/Toast 模块。
- `crates/quota-desktop`：Tauri v2 宿主机、单实例互斥、按需创建与空闲销毁主弹出面板、IPC 命令桥、`--self-check`。
- `ui/`：Vue 3 + TypeScript + Tailwind CSS 暗色主面板与手动保存设置抽屉。
