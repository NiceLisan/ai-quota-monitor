# 04. 交付与验收计划（Delivery & Acceptance Plan）

## 1. 仓库与 CI/CD
- 本地仓库：`D:\Work_Projects\FunCC-AI-Lab\ai-quota-monitor`
- 远程仓库：`https://github.com/NiceLisan/ai-quota-monitor`
- 自动化流水线：`.github/workflows/ci-release.yml`
  - 每次 `push`、`pull_request` 或手动触发均在 `windows-latest` 上自动执行：
    1. 前端：`pnpm install --frozen-lockfile` → `pnpm typecheck` → `pnpm test` → `pnpm build`
    2. Rust：`cargo fmt --all -- --check` → `cargo clippy --workspace --all-targets -- -D warnings` → `cargo test --workspace`
    3. 构建打包：`pnpm tauri:build`（产出 NSIS `.exe` 与 `.msi`）+ `scripts/package-portable.ps1`（产出绿色便携版 `.zip` 与 `SHA256SUMS.txt`）
    4. 产物验收：运行编译后的 `ai-quota-monitor.exe --self-check` 校验退出码 `0` 与 JSON 自检报告
    5. 上传 Actions Artifacts 供随时下载；推送 `v*` 标签时自动发布 GitHub Release

## 2. 验收清单
- [x] `quota-core` 单元测试覆盖：100% 倒计时 vs 满额待激活、双时钟滚动、隔夜静默时段、配置原子写与备份、SQLite 迁移与并发幂等锁、指数退避与 401/403 熔断、审计日志脱敏。
- [x] `quota-providers` 单元测试覆盖：Codex `plus`/`prolite` `window_minutes` 分类、过期窗口判定、人工活跃抑制、无痕禁网 `--json` 锚定执行器 Mock 校验、Antigravity `127.0.0.1` Mock 服务器 4 池解析/401/回退 `GetCommandModelConfigs`。
- [x] `quota-win-surface` 几何与渲染单元测试：横/竖任务栏锚定、多 DPI 换算、悬浮条磁吸边缘、全屏相交判定。
- [x] `ui/` Vitest 测试：倒计时/相对时间格式化、阈值配色、手动保存草稿脏检测与还原。
- [x] Release 二进制 `--self-check` 验收通过，产出 NSIS / MSI / Portable ZIP / `SHA256SUMS.txt`。
