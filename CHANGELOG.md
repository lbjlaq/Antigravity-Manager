# Changelog / 更新日志

> This changelog exclusively tracks **Antigravity Manager** (`antigravity-manager` branch, `am-core` + `am-cli` + `am-gui` workspace).  
> 本更新日志仅记录 **Antigravity Manager**（`antigravity-manager` 分支，`am-core` + `am-cli` + `am-gui` 架构）的版本演进。

---

## am-v0.0.27 (2026-12-28)

### English

- **Windows Launch Target Matching & Classic/IDE Process Isolation** ([Issue #4435](https://github.com/lbjlaq/Antigravity-Manager/issues/4435)):
  - Replace broad `antigravity` substring matching in `collect_inherited_launch_info` with strict main-executable matching (`is_main_launch_process`) and explicit `is_manager_or_tools_process` / `is_helper_process` / `--type=` filtering, preventing `am-gui.exe`, `language_server`, `crashpad`, or `agy` from being captured as the relaunch target.
  - Validate captured executables with `is_file()` + `is_main_launch_process` in `application_launcher` on Windows, and prioritize `custom_paths.app` / `custom_paths.ide` before falling back to `resolve_target_binary`.
  - Isolate Classic App and Antigravity IDE processes by installation directory (`resolve_distinct_install_dirs` + `detect_ide_dir_from_running_processes`) so switching one no longer terminates or misidentifies the other when both share the `Antigravity.exe` binary name.

### 中文

- **修复 Windows 切号拉起目标误判与经典版/IDE 进程隔离**（[Issue #4435](https://github.com/lbjlaq/Antigravity-Manager/issues/4435)）：
  - 将 `collect_inherited_launch_info` 中的宽泛 `antigravity` 子串匹配替换为严格的主程序判定（`is_main_launch_process`），并按顺序过滤 `is_manager_or_tools_process`、`is_helper_process` 与 `--type=` 子进程，彻底避免误捕获 `am-gui.exe`、`language_server`、`crashpad` 或 `agy`。
  - 在 `application_launcher` 的 Windows 分支增加 `is_file()` 与 `is_main_launch_process` 二次校验，并优先读取 `custom_paths.app` / `custom_paths.ide`，无效时再回退到 `resolve_target_binary`。
  - 按安装目录隔离经典版与 Antigravity IDE 进程（`resolve_distinct_install_dirs` 结合 `detect_ide_dir_from_running_processes` 自动识别），解决两者同为 `Antigravity.exe` 时切换其一会误杀或错启另一端的问题。

## am-v0.0.26 (2026-12-27)

### English

- **Windows Account Switching & `credential-user-scope` Cleanup** ([Issue #4435](https://github.com/lbjlaq/Antigravity-Manager/issues/4435)):
  - Clean up `("gemini", "credential-user-scope")` from the system keyring when switching back to legacy `107` Slot 0 (`removeUnified`) so stale Unified state no longer triggers `unauthorized_client`.
  - Add a bounded process-exit wait (up to 5s, polling every 100ms) in `restart_host` after `stop()` so Electron releases its single-instance lock before `launch()` starts the new process.
- **VS Code `agy` CLI Live Switch, Process Detection & Windows TLS Roots** ([PR #4434](https://github.com/lbjlaq/Antigravity-Manager/pull/4434), thanks to `@Dan32452`):
  - Restart standalone `agy` processes cleanly on live `switch_cli_agy`, clear stale `credential-user-scope` caches, and sync `agy.onboarding.lastLoginUsername` / `lastLoginIsGcpTos` in `state.vscdb` when VS Code is closed.
  - Narrow `is_classic_process` matching to actual Antigravity app binaries to avoid false positives on subdirectories containing `\antigravity\`.
  - Enable `rustls-tls-native-roots` in `am-core` for corporate SSL inspection proxies on Windows and switch `open::that` to `open::that_detached`.
- **Configurable Quota Reset Time Display (`off` / `tooltip` / `full`)** ([PR #4436](https://github.com/lbjlaq/Antigravity-Manager/pull/4436), thanks to `@xin-code`):
  - Add `quota_reset_time_mode` (`"off" | "tooltip" | "full"`, default `off`) to `UiStateConfig` in `am-core` and a segmented selector in `am-gui` Settings.
  - Support hover tooltip and full inline reset date/time + weekday badge + live SVG countdown ring across 13 UI languages with zero timer overhead when `off`.

### 中文

- **修复 Windows 切号 `credential-user-scope` 残留与重启竞态**（[Issue #4435](https://github.com/lbjlaq/Antigravity-Manager/issues/4435)）：
  - 在切回传统 `107` Slot 0（`removeUnified`）时同步清理系统凭据中的 `("gemini", "credential-user-scope")`，避免残留状态导致 `unauthorized_client`。
  - 在 `restart_host` 调用 `stop()` 后增加最多 5 秒（每 `100ms` 轮询）的进程退出等待，确保旧 Electron 进程完全释放单实例锁后再拉起新进程。
- **修复 VS Code `agy` CLI 热切换、进程误判与 Windows 企业根证书信任**（[PR #4434](https://github.com/lbjlaq/Antigravity-Manager/pull/4434)，感谢 `@Dan32452`）：
  - 在 `switch_cli_agy` 中清理过期 `credential-user-scope` 缓存并重启独立 `agy` 进程；VS Code 未运行时同步更新 `state.vscdb` 中的 `agy.onboarding` 状态。
  - 收紧 `is_classic_process` 匹配规则，仅匹配真正的 Antigravity 应用二进制文件，避免路径含 `\antigravity\` 的子目录进程被误判。
  - 为 `am-core` 启用 `rustls-tls-native-roots` 以支持 Windows 企业 SSL 代理，并将 `open::that` 替换为 `open::that_detached`。
- **新增可配置的配额刷新时间显示（关闭 / 悬停提示 / 完全展示）**（[PR #4436](https://github.com/lbjlaq/Antigravity-Manager/pull/4436)，感谢 `@xin-code`）：
  - 在 `am-core` 的 `UiStateConfig` 中新增 `quota_reset_time_mode`（`"off" | "tooltip" | "full"`，默认关闭），并在设置页提供三档分段选择器。
  - 支持悬停气泡与行内完整刷新日期、周几标签及每秒更新的 SVG 倒计时圆环，补齐 13 份语言包，默认关闭时零额外定时器开销。

## am-v0.0.25 (2026-12-27)

### English

- **Cross-Platform Antigravity 2.43.1 `slottedTokenStorage` Dual-Slot Alignment (`macOS` / `Windows` / `Linux`)** ([Issue #4431](https://github.com/lbjlaq/Antigravity-Manager/issues/4431)):
  - Enforce strict separation between legacy `107` credentials (Slot 0: `gemini:antigravity` and `jetski-standalone-oauth-token`) and Unified `884` credentials (Slot 1: `gemini:antigravity-unified`, `jetski-standalone-oauth-token-unified`, and `~/.gemini/antigravity-unified-session`), following native `saveUnified` / `removeUnified` ordering across Classic App, Antigravity IDE, and `agy` CLI while rejecting cross-writes of `107`-only tokens into Slot 1 (`unauthorized_client`).
  - Preserve client-owned Slot 1 metadata (`auth_method`, `writer_id`, `user_tier`, `license_type`, `wif_provider`, `project_id`) on updates; set `"auth_method": "consumer"` for new `antigravity_unified` entries without fabricating unconfirmed fields for new `antigravity_gcp` entries.
  - Add Linux `secret-tool` support for `gemini:antigravity-unified`, repair macOS Keychain ACL updates (`-A` + `-U`) and Keychain/file split reads, extend `credential-user-scope` cache cleanup across macOS/Windows/Linux XDG & case-variant paths, isolate per-host active-account tracking in `storage/mod.rs`, add multi-channel `refresh_token` matching (`Account::matches_refresh_token`), fix `884`/`107` fallback key selection, and harden bounded process termination + child tree waiting (`kill_classic_app` / `kill_ide_app` / launcher path resolution).
- **Real-Time Tray & UI Sync for Background Quota Polling** ([Issue #4429](https://github.com/lbjlaq/Antigravity-Manager/issues/4429)):
  - Wire `CoreDaemonService::set_on_accounts_changed` into `am-gui` so background quota refreshes (only when accounts are saved) and daemon auto-switches emit `tray://accounts-changed`, keeping tray popovers and pages in sync; also emit on quota refresh and account-mutating GUI commands (`reorder_accounts`, `delete_account`, `delete_accounts`, `set_account_tags`, `clear_account_forbidden`, `disable_account`, `enable_account`, `import_accounts_backup`), and skip resetting daemon polling timers on unrelated config changes (`config_changes_schedule`).
- **Persist Refreshed OAuth Tokens Before Quota Requests** ([PR #4407](https://github.com/lbjlaq/Antigravity-Manager/pull/4407), thanks to `@kr4chinin`):
  - Persist refreshed primary and per-channel tokens immediately after token exchange via isolated storage writes so rotated refresh tokens survive subsequent network errors and concurrent account updates are preserved; stop cleanly if the account was deleted mid-refresh and handle `null` `channel_tokens`.
- **CLI Automation & Diagnostics** ([PR #4405](https://github.com/lbjlaq/Antigravity-Manager/pull/4405), [PR #4406](https://github.com/lbjlaq/Antigravity-Manager/pull/4406), thanks to `@kr4chinin`):
  - Add `--json` output to `am current` (`whoami`) and make `am refresh` exit with code `1` when a target account or any enabled account in full sync fails (excluding already disabled/banned accounts).
- **macOS Ad-Hoc Bundle Signing & Workspace Formatting** ([PR #4403](https://github.com/lbjlaq/Antigravity-Manager/pull/4403), [PR #4404](https://github.com/lbjlaq/Antigravity-Manager/pull/4404), thanks to `@kr4chinin`):
  - Set `signingIdentity: "-"` (`hardenedRuntime: false`) in `crates/am-gui/src-tauri/tauri.conf.json` so macOS Gatekeeper does not report unsigned bundles as damaged (Ref #3287), and apply workspace `cargo fmt` alignment (Ref #4319, #4351, #4354).
- **AM Channel Release Note & Tag Extraction Fix**:
  - Fix `.github/workflows/release.yml` + `scripts/bump-version.mjs` to resolve `am-v<version>` changelog headings and commit tags consistently across both archived `am-v*` tags and rolling `antigravity-manager` dispatches.

### 中文

- **跨平台对齐 Antigravity 2.43.1 `slottedTokenStorage` 双槽位引擎（`macOS` / `Windows` / `Linux`）**（[Issue #4431](https://github.com/lbjlaq/Antigravity-Manager/issues/4431)）：
  - 严格隔离旧版 `107` 传统凭据（Slot 0：`gemini:antigravity` + `jetski-standalone-oauth-token`）与 Unified `884` 凭据（Slot 1：`gemini:antigravity-unified` + `jetski-standalone-oauth-token-unified` + `~/.gemini/antigravity-unified-session`），在 Classic App、Antigravity IDE 与 `agy` CLI 切换时统一遵循官方 `saveUnified` / `removeUnified` 读写顺序，明确阻止将仅含 `107` 令牌的账号写入 Slot 1 导致 `unauthorized_client`。
  - 更新已有 Slot 1 凭据时原样保留客户端字段（`auth_method`、`writer_id`、`user_tier`、`license_type`、`wif_provider`、`project_id`）；首次创建时仅对 `antigravity_unified` 写入 `"auth_method": "consumer"`，不对 `antigravity_gcp` 臆造未证实字段。
  - 新增 Linux `secret-tool` 对 `gemini:antigravity-unified` 的超时保护读写、修复 macOS Keychain `-A`/`-U` ACL 修复与降级拆分读取、补齐三端及 XDG/大小写路径下的 `credential-user-scope` 会话缓存清理、在 `storage/mod.rs` 中隔离各宿主激活账号索引、支持多通道 `refresh_token` 匹配（`Account::matches_refresh_token`）与 `884`/`107` 回退键切换，并加固进程树关闭等待与三端重启唤醒时序。
- **修复后台定时配额轮询与账号变更事件未同步刷新界面**（[Issue #4429](https://github.com/lbjlaq/Antigravity-Manager/issues/4429)）：
  - 在 `am-gui` 中挂载 `CoreDaemonService::set_on_accounts_changed` 回调，后台配额落盘或自动切号后立即触发 `tray://accounts-changed`；同步为 `refresh_account_quota`、`refresh_all_quotas`、`reorder_accounts`、`delete_account`、`delete_accounts`、`set_account_tags`、`clear_account_forbidden`、`disable_account`、`enable_account`、`import_accounts_backup` 补齐事件广播，并新增 `config_changes_schedule` 避免修改无关偏好时重置轮询计时器。
- **在请求配额前提前持久化已刷新的 OAuth 令牌**（[PR #4407](https://github.com/lbjlaq/Antigravity-Manager/pull/4407)，感谢 `@kr4chinin`）：
  - OAuth 换取新令牌后立即按主通道/子通道独立写回存储，避免后续配额请求网络异常导致轮换后的 Refresh Token 丢失或覆盖并发修改；若账号刷新期间已被删除则安全中止，并兼容 `channel_tokens` 为 `null` 的旧数据。
- **CLI 脚本化输出与错误退出码修复**（[PR #4405](https://github.com/lbjlaq/Antigravity-Manager/pull/4405)，[PR #4406](https://github.com/lbjlaq/Antigravity-Manager/pull/4406)，感谢 `@kr4chinin`）：
  - 为 `am current`（`whoami`）新增 `--json` 结构化输出；修复 `am refresh` 失败时仍返回退出码 `0` 的问题（单账号失败或全量同步中存在已启用账号失败时返回非零退出码 `1`，已禁用/封禁账号不计入失败）。
- **macOS Ad-Hoc 包签名与工作空间格式对齐**（[PR #4403](https://github.com/lbjlaq/Antigravity-Manager/pull/4403)，[PR #4404](https://github.com/lbjlaq/Antigravity-Manager/pull/4404)，感谢 `@kr4chinin`）：
  - 在 `crates/am-gui/src-tauri/tauri.conf.json` 启用 `signingIdentity: "-"`（保持 `hardenedRuntime: false`）解决 macOS Gatekeeper 误报应用损坏问题（Ref #3287），统一工作空间 `cargo fmt` 格式检查（Ref #4319、#4351、#4354）。
- **AM 通道发布说明与标签提取修正**：
  - 修正 `.github/workflows/release.yml` 与 `scripts/bump-version.mjs` 对 `am-v<version>` 更新日志标题及版本提交标签的匹配逻辑，确保归档 `am-v*` 标签与滚动 `antigravity-manager` 触发均能准确提取发布说明。

## am-v0.0.24 (2026-12-25)

### English

- **Add French (`fr`) UI Language** ([PR #4387](https://github.com/lbjlaq/Antigravity-Manager/pull/4387), thanks to `@honyme`): Add the French translation pack (`fr.json`, all 710 keys aligned with `en.json` and placeholders preserved) and register `Français` / `FR` in the language selector with on-demand lazy loading, keeping the default bundle size and all existing locales unchanged.

### 中文

- **新增法语（`fr`）界面语言**（[PR #4387](https://github.com/lbjlaq/Antigravity-Manager/pull/4387)，感谢 `@honyme`）：新增完整法语翻译包（`fr.json`，710 个键与 `en.json` 完全对齐且占位符一致），并在语言选择器注册「Français / FR」，按需懒加载不增加默认包体积，其余现有语言保持不变。

## am-v0.0.23 (2026-12-20)

### English

- **Align 884 OAuth Clients with Native `flexible-api` Scope** ([Issue #4351](https://github.com/lbjlaq/Antigravity-Manager/issues/4351), [Issue #4354](https://github.com/lbjlaq/Antigravity-Manager/issues/4354)):
  - Enterprise / Unified authorization links (`antigravity_gcp`, `antigravity_unified`, client `884354919052-...`) now request only `https://www.googleapis.com/auth/flexible-api` and omit `include_granted_scopes`, matching the native Antigravity 884 login flow (Google still expands the grant to the enterprise base scopes, `aicode`, and userinfo).
  - The legacy personal client (`10710...`) keeps its full scope set unchanged; `oauth_client_key`, `channel_tokens` keys and refresh parameters are untouched, so existing Enterprise grants need neither re-login nor migration.
- **Account Row Channel Badge Layout Refinement**:
  - Move the clickable OAuth channel badge (`Dual` / `Ent` / `Per`) to the account email row, right-aligned next to the Refresh Token copy button, leaving the second row for tier, status and custom tags while keeping the email readable.

### 中文

- **对齐原生 884 客户端的 `flexible-api` 授权范围**（[Issue #4351](https://github.com/lbjlaq/Antigravity-Manager/issues/4351)、[Issue #4354](https://github.com/lbjlaq/Antigravity-Manager/issues/4354)）：
  - 企业 / Unified 授权链接（`antigravity_gcp`、`antigravity_unified`，客户端 `884354919052-...`）改为仅请求 `https://www.googleapis.com/auth/flexible-api` 并移除 `include_granted_scopes`，与原生 Antigravity 884 默认登录流程一致（Google 展开后仍包含企业基础 scope、`aicode` 与 userinfo 权限）。
  - 旧个人客户端（`10710...`）授权范围保持不变；JSON 中的 `oauth_client_key`、`channel_tokens` 键与刷新参数不变，已有企业授权无需重新登录或迁移。
- **账号列表通道徽章布局优化**：
  - 将可点击的 OAuth 通道徽章（`双通道` / `企` / `个`）上移至账号邮箱行并靠右紧邻复制 Refresh Token 按钮，第二行专注展示订阅等级、状态与自定义标签，同时保留邮箱可读宽度。

## am-v0.0.22 (2026-12-20)

### English

- **Fix Windows / Linux Unified Keyring Rebuild & `antigravity_unified` Client Key** ([Issue #4354](https://github.com/lbjlaq/Antigravity-Manager/issues/4354)):
  - Only encode reconstructed `gemini:antigravity-unified` credentials with `go-keyring-base64:` on macOS; write raw UTF-8 JSON on Windows and Linux to match `zalando/go-keyring`.
  - Update `AddAccountDialog` to pass `antigravity_unified` (`is_gcp_tos: false`) instead of `antigravity_gcp` (`is_gcp_tos: true`), preventing personal accounts from being written with `lastLoginIsGcpTos: "true"`.
- **Workspace / Teams Subscription Tier Extraction & Quota Display Fix**:
  - Add `X-Aicode-Account-Track: consumer` header to `loadCodeAssist` requests so Workspace accounts (e.g. Gemini Teams Standard) accurately return `cloudaicompanionProject` and `paidTier` instead of falling back to `ENTERPRISE`.
  - Dynamically extract readable tier labels from `ws-*` `paidTier.id` values (e.g. `ws-gemini-teams-standard-tier` → `TEAMS STANDARD`), falling back to `ENTERPRISE` only when no specific Workspace tier is available, and prioritize fresh `loadCodeAssist` tier values on quota refresh.
  - Display a clean "Team Quota / Pay-as-you-go" pill with hover tooltips showing official `retrieveUserQuotaSummary` group descriptions for Workspace accounts without numeric per-model quota buckets, with full 12-language i18n support.

### 中文

- **修复 Windows / Linux 端 Unified 凭据重建格式与前端 `antigravity_unified` 通道键**（[Issue #4354](https://github.com/lbjlaq/Antigravity-Manager/issues/4354)）：
  - `keyring.rs` 重建 `gemini:antigravity-unified` 槽位时按平台区分编码格式：仅 macOS 添加 `go-keyring-base64:` 前缀，Windows 与 Linux 直接写入原始 UTF-8 明文 JSON，解决 Windows/Linux 切号后无法保持登录态的问题。
  - 修正 `AddAccountDialog` 传递的 OAuth 通道键为 `antigravity_unified`（`is_gcp_tos: false`），避免个人号通过 Unified 通道授权时被误标为 `antigravity_gcp`（`is_gcp_tos: true`）。
- **修复 Workspace / Teams 订阅等级标签识别与团队配额显示**：
  - 为 `loadCodeAssist` 请求补齐 `X-Aicode-Account-Track: consumer` 请求头，解决 Workspace 账号（如 Gemini Teams Standard）无法获取 `cloudaicompanionProject` 与 `paidTier` 而被兜底显示为 `ENTERPRISE` 的问题。
  - 智能提取 `ws-*` 前缀的 `paidTier.id` 作为准确订阅标签（如 `ws-gemini-teams-standard-tier` → `TEAMS STANDARD`），仅在无法获取具体等级时以 `ENTERPRISE` 兜底；配额刷新时优先使用最新返回的订阅等级覆盖旧缓存，并支持长标签自动换行。
  - 针对无个人数值配额桶的 Workspace 团队账号，列表与卡片视图不再显示虚假的 `100% 4h 59m` 进度条，改为展示「团队统一配额 / 按量计费 (PAYG)」状态胶囊并在悬停时显示官方完整配额说明（完整支持 12 国语言）。

## am-v0.0.21 (2026-12-20)

### English

- **Fix Antigravity 2.40+ 1-Hour `unauthorized_client` Sign-Out, Dual-Channel OAuth & Quota Track** ([Issue #4351](https://github.com/lbjlaq/Antigravity-Manager/issues/4351)):
  - Add `antigravity_unified` OAuth channel (`884354919052-...`, `is_gcp_tos: false`) and `token.channel_tokens` to store both personal and Enterprise/Unified credentials under the same email without duplication or overwriting.
  - Auto-rebuild missing `gemini/antigravity-unified` Keychain slot and `antigravity-unified-session` marker on Antigravity `>= 2.40.0` switches, while allowing legacy personal-only accounts to switch with a non-blocking warning toast.
  - Fix `getAccountTier` to prioritize `loadCodeAssist` `subscription_tier` / `raw_tier` so personal accounts authorized via Enterprise/Unified channel display `FREE` / `PRO` / `ULTRA` accurately instead of `ENTERPRISE`.
  - Auto-retry `retrieveUserQuotaSummary` and `fetchAvailableModels` with `X-Aicode-Account-Track: consumer` when `project_id` is `aicode-consumers` or on `403 SUBSCRIPTION_REQUIRED`, restoring accurate weekly quota without polluting enterprise accounts.
  - Default "Add Account" OAuth to Enterprise/Unified, add clickable channel status badges (`Dual` / `Ent` / `Per`) for one-click re-auth, add an announcement bell in the navbar and a one-time 2.40+ notice modal with full 12-language i18n support.

### 中文

- **修复 Antigravity 2.40+ 约 1 小时续期 `unauthorized_client` 掉线、双通道 OAuth 存储与配额查询**（[Issue #4351](https://github.com/lbjlaq/Antigravity-Manager/issues/4351)）：
  - 新增 `antigravity_unified` 通道定义（`884354919052-...`，`is_gcp_tos: false`）与 `token.channel_tokens` 字段，同一邮箱自动合并保存新旧通道凭证，不重复、不覆盖。
  - 切换至 Antigravity `>= 2.40.0` 时自动重建缺失的 `gemini/antigravity-unified` Keychain 槽位与 `antigravity-unified-session` 标记；对仅含旧个人通道的账号允许切换并弹出警告提示。
  - 修正 `getAccountTier` 订阅标签优先级，优先使用 `loadCodeAssist` 返回的 `subscription_tier` / `raw_tier`，避免使用企业/Unified 通道授权的个人号被误标为 `ENTERPRISE`。
  - 配额查询在 `project_id` 为 `aicode-consumers` 或遇到 `403 SUBSCRIPTION_REQUIRED` 时自动补带 `X-Aicode-Account-Track: consumer` 重试，同时不影响企业账号真实配额。
  - 「添加账号」默认选中企业/Unified 通道并补充说明，账号列表新增可点击通道徽章（`双通道` / `企` / `个`）一键补齐授权，右上角新增系统公告图标与 2.40+ 一次性升级提醒弹窗（完整支持 12 国语言）。

## am-v0.0.20 (2026-12-17)

### English

- **Preserve Debug Launch Args & Support Custom `launch_args` on Antigravity 2.40+ Restart** ([Issue #4319](https://github.com/lbjlaq/Antigravity-Manager/issues/4319)): Automatically inherit allowlisted flags (`--remote-debugging-port`, `--user-data-dir`) from the running `Antigravity` / `Antigravity IDE` main process before restart, and add explicit `launch_args` configuration across `config.json`, `AM_LAUNCH_ARGS`, `am config --launch-args`, and the GUI Settings panel (with full 12-language i18n support).

### 中文

- **切号重启 Antigravity 2.40+ 时自动保留调试参数并支持自定义 `launch_args`**（[Issue #4319](https://github.com/lbjlaq/Antigravity-Manager/issues/4319)）：重启杀进程前按严格白名单自动采集运行中 `Antigravity` / `Antigravity IDE` 主进程的 `--remote-debugging-port` 与 `--user-data-dir` 参数，并新增显式 `launch_args` 配置（同步支持 `config.json`、`AM_LAUNCH_ARGS` 环境变量、`am config --launch-args` 及 GUI 设置面板与 12 国语言翻译）。

## am-v0.0.19 (2026-12-16)

### English

- **Replace Fixed-Port Single-Instance Lock with Data-Directory File Lock (Fixes Windows Reserved Port `os error 10013`)** ([Issue #4236](https://github.com/lbjlaq/Antigravity-Manager/issues/4236), [PR #4293](https://github.com/lbjlaq/Antigravity-Manager/pull/4293), thanks to `@GuangminJu`): Decouple single-instance locking (`~/.antigravity_tools/gui.instance.lock` exclusive file lock via `std::fs::File::try_lock`) from the activation channel (`127.0.0.1:0` OS-assigned ephemeral port recorded in `gui.instance.endpoint` under a 2s-bounded handoff lock), eliminating Windows Hyper-V/WSL/Docker excluded-port startup failures (`os error 10013`) and macOS ephemeral port collisions.

### 中文

- **单实例锁改用数据目录文件锁，修复 Windows 保留端口 `os error 10013` 导致无法打开**（[Issue #4236](https://github.com/lbjlaq/Antigravity-Manager/issues/4236)、[PR #4293](https://github.com/lbjlaq/Antigravity-Manager/pull/4293)，感谢 `@GuangminJu`）：将单实例锁（`~/.antigravity_tools/gui.instance.lock` 独占文件锁，纯标准库 `std::fs::File::try_lock`）与激活通道（`127.0.0.1:0` 系统动态分配端口 + `gui.instance.endpoint` 2 秒限时交接锁）解耦，彻底解决 Windows 启用 Hyper-V / WSL / Docker 排除端口段导致的 `os error 10013` 启动失败，以及 macOS 临时端口冲突问题。

## am-v0.0.18 (2026-12-16)

### English

- **Windows Antigravity 2.40.0+ Unified Credential Sync (App / IDE / CLI)** ([Issue #4312](https://github.com/lbjlaq/Antigravity-Manager/issues/4312)): Extend `antigravity-unified` credential sync to Windows via `advapi32` (`CredReadW` / `CredWriteW` / `CredFree`) for `gemini:antigravity-unified` across App, IDE, and CLI (`agy`) switches—preserving client-owned metadata with read-back verification while keeping full backward compatibility with `< 2.40.0` and unmigrated environments.

### 中文

- **补齐 Windows 端 Antigravity 2.40.0+ 统一凭据同步（App / IDE / CLI）**（[Issue #4312](https://github.com/lbjlaq/Antigravity-Manager/issues/4312)）：在 Windows 端通过 `advapi32`（`CredReadW` / `CredWriteW` / `CredFree`）同步 Windows 凭据管理器中的 `gemini:antigravity-unified` 统一凭据，覆盖 App、IDE 与 CLI（`agy`）切号流程；原地保留客户端元数据并写后读回校验，同时完全兼容 `< 2.40.0` 旧版本及未迁移环境。

## am-v0.0.17 (2026-12-16)

### English

- **Fix Settings Persistence Race Condition (Quota Polling Interval & General Settings)** ([Issue #4297](https://github.com/lbjlaq/Antigravity-Manager/issues/4297)): Decouple `getAppConfig()` from slower system telemetry/autostart/version queries on the Settings page, queue and merge early user edits made before initial config load completes instead of silently dropping them, and serialize `saveAppConfig` writes to prevent concurrent overwrites.
- **Avoid Misleading CLI Statusline Context Token Estimates After `agy 1.5.30+`** ([PR #4305](https://github.com/lbjlaq/Antigravity-Manager/pull/4305), thanks to `@ThermalEng`): Stop multiplying `context_window_size` by `used_percentage` (which `agy 1.5.30+` reports against the active auto-compaction ceiling rather than raw model capacity) and display the percentage directly while preserving `/compact` warnings and legacy field fallbacks.

### 中文

- **修复设置页配置持久化竞态（后台静默配额轮询间隔等设置失效）**（[Issue #4297](https://github.com/lbjlaq/Antigravity-Manager/issues/4297)）：将 `getAppConfig()` 从较慢的系统信息/开机自启/版本查询中拆离优先加载；移除初始化期间静默丢弃保存的守卫，改为暂存并合并用户提前修改的选项后再持久化，同时串行化 `saveAppConfig` 写入以防连续点击并发覆盖。
- **修复 `agy 1.5.30+` 状态栏上下文 Token 估算失真**（[PR #4305](https://github.com/lbjlaq/Antigravity-Manager/pull/4305)，感谢 `@ThermalEng`）：移除用 `context_window_size × used_percentage` 反推上下文 token 数的逻辑（`agy 1.5.30+` 的百分比基于自动压缩阈值而非模型原始窗口），直接展示百分比并保留 `/compact` 告警与旧字段兼容。

## am-v0.0.16 (2026-12-14)

### English

- **Antigravity 2.40.0+ Unified Keychain Credential Sync (App / IDE / CLI)** ([Issue #4269](https://github.com/lbjlaq/Antigravity-Manager/issues/4269), [Issue #4276](https://github.com/lbjlaq/Antigravity-Manager/issues/4276), [Issue #4281](https://github.com/lbjlaq/Antigravity-Manager/issues/4281), [PR #4280](https://github.com/lbjlaq/Antigravity-Manager/pull/4280), thanks to `@cubelikeplayDaniel`):
  - Sync macOS `gemini / antigravity-unified` Keychain credentials in place (preserving client-owned metadata such as `auth_method`, `unified`, and `writer_id`) with read-back verification across **App**, **IDE**, and **CLI (`agy`)** switches, while keeping full backward compatibility with legacy `< 2.40.0` installs and unmigrated `2.40.0` environments.
  - Perform a full App restart on `2.40.0+` instead of `language_server`-only hot reload, clean `~/Library/Application Support/Antigravity/credential-user-scope` stale session cache, and report per-target failures in `target=all`.
  - Prioritize reading `gemini / antigravity-unified` when detecting active credentials and keep App / IDE / CLI active account badges synchronized when unified session mode (`~/.gemini/antigravity-unified-session`) is active.
- **Toolbox Task Log Guard (Cross-Platform SSD Write Protection)**: Add a self-contained, removable `task_log_guard` module (`am log-guard` CLI + Toolbox card) with 2-second metadata-only dual sampling across App / IDE / CLI `task-*.log` files, safe stale-log cleanup, and one-click install/uninstall of gentle output-cap rules in `~/.gemini/GEMINI.md`.

### 中文

- **适配 Antigravity 2.40.0+ 统一凭据体系（App / IDE / CLI 全端同步）**（[Issue #4269](https://github.com/lbjlaq/Antigravity-Manager/issues/4269)、[Issue #4276](https://github.com/lbjlaq/Antigravity-Manager/issues/4276)、[Issue #4281](https://github.com/lbjlaq/Antigravity-Manager/issues/4281)、[PR #4280](https://github.com/lbjlaq/Antigravity-Manager/pull/4280)，感谢 `@cubelikeplayDaniel`）：
  - 切换 **App**、**IDE**、**CLI（`agy`）** 时，若 macOS Keychain 存在 `gemini / antigravity-unified` 统一凭据，原地保留客户端元数据（`auth_method`、`unified`、`writer_id`）更新令牌并读回校验；同时完全兼容低于 `2.40.0` 的旧版本及尚未迁移至 unified 模式的 `2.40.0` 环境。
  - `2.40.0+` 经典客户端切号改为完整重启 App，补充清理 `~/Library/Application Support/Antigravity/credential-user-scope` 陈旧会话缓存，并在 `target=all` 切换时汇总返回各目标失败项。
  - 检测当前活跃凭据时优先读取 `gemini / antigravity-unified`，并在 unified 会话模式（`~/.gemini/antigravity-unified-session`）下自动同步 App / IDE / CLI 三端的当前激活标签，避免多端标签显示错位。
- **工具箱新增「任务日志守护」（跨平台 SSD 写入保护）**：新增高内聚、可独立移除的 `task_log_guard` 模块（支持 GUI 工具箱卡片与 `am log-guard` CLI），通过 2 秒纯元数据双采样检测 App / IDE / CLI 的 `task-*.log` 异常全量重写，支持一键清理静止大日志，以及一键安装/无痕卸载 `~/.gemini/GEMINI.md` 温和防护规则。

## am-v0.0.15 (2026-12-12)

### English

- **Auto-Switch Settings UI** ([PR #4265](https://github.com/lbjlaq/Antigravity-Manager/pull/4265), thanks to `@xjk1223`): Add auto-switch master toggle, exhaustion threshold presets & custom input (`1%–50%` with smooth draft editing), target host multi-select (`App / IDE / Plugin / CLI`), and desktop notification toggle in **Settings → General**.
- **Smart & Auto-Switch Improvements** ([Issue #4258](https://github.com/lbjlaq/Antigravity-Manager/issues/4258)):
  - Use bottleneck quota (`min(claude, gemini)`) for `Balanced` minimum threshold filtering so single-pool or weekly-exhausted accounts are skipped.
  - Exclude the current account and fall through to the next healthy candidate during auto-switch.
  - Add **Custom Order** (`custom-order`) switch strategy following the drag-reordered account list while skipping exhausted accounts.
  - Add **Sync CLI on Switch** (`sync_cli_on_switch` / `am config --sync-cli on|off`) to automatically sync `agy` CLI credentials when switching App or IDE accounts.
- **No-TUN Electron Chromium Proxy Flags** ([Issue #4098](https://github.com/lbjlaq/Antigravity-Manager/issues/4098)): Pass `--proxy-server` and `--proxy-bypass-list` when launching Antigravity App / IDE in no-TUN mode (direct launch, macOS Wrapper, Windows VBS, and Linux `.desktop`) so Electron renderer requests (e.g., Plugins marketplace) route through the proxy properly.
- **Token Stats Forked Session Deduplication** ([Issue #4263](https://github.com/lbjlaq/Antigravity-Manager/issues/4263)): Deduplicate shared prefix turns from forked/duplicated sessions across both DB and transcript paths, prioritize named-workspace primary sessions, and inherit parent workspaces for diverged turns.
- **Windows Host Cold-Launch Fix & Email Prefix Lookup** ([Issue #4264](https://github.com/lbjlaq/Antigravity-Manager/issues/4264)): Detach stdio (`Stdio::null()`) and process group (`DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP`) on Windows when `am switch` cold-launches a host app to prevent Electron `EPIPE` crashes after CLI exit; support case-insensitive email prefix matching in `find_account`.
- **Dashboard Performance & Statusline Reliability** ([PR #4247](https://github.com/lbjlaq/Antigravity-Manager/pull/4247), [PR #4248](https://github.com/lbjlaq/Antigravity-Manager/pull/4248), thanks to `@Cans518`): Reduce redundant Dashboard account reads/cloning and improve CLI statusline reliability and live usage refresh.

### 中文

- **设置页补齐自动切号配置 UI**（[PR #4265](https://github.com/lbjlaq/Antigravity-Manager/pull/4265)，感谢 `@xjk1223`）：在「设置 → 通用偏好」新增配额耗尽自动切号总开关、触发阈值快捷档位与自定义输入（`1% ~ 50%`，优化自由退格与两位数输入体验）、生效目标宿主多选（`App / IDE / 插件 / CLI`）及系统通知开关。
- **智能切换与自动切换全面增强**（[Issue #4258](https://github.com/lbjlaq/Antigravity-Manager/issues/4258)）：
  - `Balanced` 模式准入门槛改用短板水位 `min(claude, gemini)`，防止单边 0% 或周额度 0% 的账号被选中。
  - 自动切号时排除当前账号并顺延至下一可用候选，避免第 1 名仍为当前账号时卡死不切。
  - 新增「自定义顺序」（`custom-order`）选号策略，按账号列表拖拽顺序顺延并自动跳过无额度账号。
  - 新增「切号时同步切换 CLI」开关（`sync_cli_on_switch` / `am config --sync-cli on|off`），手动或智能切换 App / IDE 时自动同步更新 `agy` CLI 凭据。
- **修复免 TUN 启动下 Plugins 不加载**（[Issue #4098](https://github.com/lbjlaq/Antigravity-Manager/issues/4098)）：免 TUN 启动 Antigravity App / IDE（含直接启动、macOS Wrapper、Windows VBS、Linux `.desktop`）时统一追加 Chromium `--proxy-server` 与 `--proxy-bypass-list` 参数，解决 Electron 渲染进程忽略 `HTTP_PROXY` 导致 Plugins 市场不加载的问题。
- **Token 统计分叉会话去重与工作区继承**（[Issue #4263](https://github.com/lbjlaq/Antigravity-Manager/issues/4263)）：优先处理有名工作区主会话，在 DB 与 Transcript 双路径中对分叉/副本会话的共享历史前缀去重，并将分叉后新增步骤归属回原工作区，消除 `default` 工程与总消耗虚高。
- **修复 Windows 冷启动 EPIPE 崩溃与邮箱前缀查询**（[Issue #4264](https://github.com/lbjlaq/Antigravity-Manager/issues/4264)）：Windows 下 `am switch` 冷启动宿主应用时重定向 `Stdio::null()` 并设置 `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP`，避免 CLI 退出后 Electron 写日志触发 `EPIPE` 崩溃；`find_account` 同步支持忽略大小写的邮箱前缀匹配。
- **仪表盘性能优化与状态栏实时用量修复**（[PR #4247](https://github.com/lbjlaq/Antigravity-Manager/pull/4247)，[PR #4248](https://github.com/lbjlaq/Antigravity-Manager/pull/4248)，感谢 `@Cans518`）：减少仪表盘重复账号读取与克隆开销，提升 CLI 状态栏稳定性与实时用量刷新体验。

## am-v0.0.14 (2026-12-08)

### English

- **Persist Custom Proxy Nodes in Toolbox** ([Issue #4098](https://github.com/lbjlaq/Antigravity-Manager/issues/4098)): Persist manually added custom proxy nodes (e.g. `socks5://192.168.2.1:XXXX`) and the selected proxy node in `localStorage`, merging them with auto-detected nodes on page switch or refresh so they are no longer lost.
- **Single-Instance Port Squatting Startup Fix** ([PR #4237](https://github.com/lbjlaq/Antigravity-Manager/pull/4237), [Issue #4236](https://github.com/lbjlaq/Antigravity-Manager/issues/4236), thanks to `@koeria`): Distinguish `ConnectionRefused` (no listener on the port, occupied by another process's outbound TCP connection) from an unresponsive existing instance so the app launches normally instead of exiting silently.
- **Remove Active Model Generation Probe** (Ref #4189, Ref #4213): Remove `probe_account_generation` (`generateContent` probe) from `am-core`, `am-gui` Tauri commands, and the Accounts UI to strictly adhere to the zero-proxy / no-active-inference-request principle.
- **CLI Switcher Credential Isolation** (Ref #4240): Avoid overwriting `jetski-standalone-oauth-token` when switching `agy` CLI (`sync_agy_cli = true`), keeping desktop/classic fallback credentials isolated.
- **Account Tag Modal Sync Fix**: Sync `activeModal.account.tags` immediately after adding or removing tags in `Accounts.tsx` so the modal reflects changes without reopening.

### 中文

- **工具箱自定义代理节点持久化**（[Issue #4098](https://github.com/lbjlaq/Antigravity-Manager/issues/4098)）：将手动添加的自定义代理节点（如 `socks5://192.168.2.1:XXXX`）及当前选中的代理节点持久化到 `localStorage`，在切换页面或重新探测节点时与自动探测结果合并去重，不再丢失。
- **单实例端口被其他连接占用时正常启动**（[PR #4237](https://github.com/lbjlaq/Antigravity-Manager/pull/4237)，[Issue #4236](https://github.com/lbjlaq/Antigravity-Manager/issues/4236)，感谢 `@koeria`）：区分 `ConnectionRefused`（端口无监听者，仅被其他程序的出站 TCP 连接占用）与已有实例无响应，避免 macOS 等环境下因临时端口冲突导致 App 静默退出。
- **移除主动模型探测请求**（Ref #4189，Ref #4213）：从 `am-core`、`am-gui` 后端命令及账号列表 UI 中移除 `probe_account_generation`（`generateContent` 探测），严格保持 0 反代、不主动发起模型推理请求的设计定位。
- **切换 `agy` CLI 反向凭据隔离**（Ref #4240）：切换 `agy` CLI（`sync_agy_cli = true`）时不再覆写 `jetski-standalone-oauth-token`，避免影响桌面端/经典版登录账号。
- **修复账号标签弹窗实时同步**：在 `Accounts.tsx` 中增删标签后同步更新弹窗内的 `activeModal.account.tags`，解决点击删除后弹窗内视图未即时刷新的问题。

## am-v0.0.13 (2026-12-05)

### English

- **Locally recorded token usage** ([PR #4210](https://github.com/lbjlaq/Antigravity-Manager/pull/4210), thanks to `cubelikeplayDaniel`): Open **Statistics → Recorded usage** or run `am stats --source local --range 7d --json` to see Antigravity desktop/IDE, `agy`, and Gemini CLI history. The collector reads local records without changing them or contacting an upstream service. Existing account analytics remain unchanged.
- **Gemini CLI history compatibility**: Count valid records that omit the message type and derive missing totals from input and output when optional thinking and tool counts are absent. Missing breakdowns are still shown as unknown, not zero.
- **Snapshot privacy**: Restrict temporary SQLite history copies to owner-only permissions on Unix and use the current user's LocalAppData on Windows.

### 中文

- **本地 Token 用量**（[PR #4210](https://github.com/lbjlaq/Antigravity-Manager/pull/4210)，感谢 `cubelikeplayDaniel`）：在 **统计 → 本地用量** 中查看 Antigravity 桌面端 / IDE、`agy` 和 Gemini CLI 的历史记录，也可使用 `am stats --source local --range 7d --json`。采集器只读本地记录，不修改历史、不访问上游，原有账号统计保持不变。
- **兼容 Gemini CLI 旧记录**：计入未标记消息类型的有效用量记录；缺少可选的思考、工具计数时，仍可根据已有计数推导总量，缺失分项继续显示为未知而非零。
- **快照隐私**：Unix 上的临时 SQLite 历史副本仅所有者可访问；Windows 上改用当前用户的 LocalAppData。

## v0.0.11 (2026-12-05)

### English

- **CLI Usability & Error Display Polish**:
  - Summarized multi-line / raw Google RPC JSON error reasons (`banned_reason`, `forbidden_reason`, `disabled_reason`) into concise single-line text in `am list` so terminal tables stay aligned.
  - Added `--email` alias to `am switch` (alongside positional `ACCOUNT`), fixed the CLI cheatsheet in `Settings.tsx` (`am switch --target ide/app <email>`), and normalized `-help` / `-hlep` / `--hlep` to `--help`.
- **CLI Statusline Session Email Matching (PR #4205, thanks to @Cans518)**:
  - Matched `agy` statusline account and quota display against the `email` field from the CLI session payload instead of the global active manager account, avoiding stale or mismatched quota after switching accounts.
  - Prioritized the active `agy` account when multiple local accounts share the same email, hid account/quota when `email` is omitted or invalid, and added unit tests in `crates/am-core/src/cli_statusline.rs`.
- **Toolbox High-Impact Operations & Recovery Reference (PR #4204, thanks to @Cans518)**:
  - Added a dedicated "File tools and high-impact operations" tab in the GUI Toolbox (`crates/am-gui/ui/src/pages/Toolbox.tsx`) with expandable bilingual explanations and one-click copy buttons for 10 CLI commands.
  - Updated `docs/TOOLBOX_OPERATIONS.md` and `docs/TOOLBOX_OPERATIONS_ZH.md` with byte-for-byte staging verification and `.old` rollback recovery details.
- **Initial Main Window Centering (PR #4203, thanks to @Cans518)**:
  - Enabled `"center": true` for the main window in `tauri.conf.json` and `tauri.windows.conf.json` so fresh launches open centered without overriding user-positioned or multi-monitor window placement on restore.

### 中文

- **CLI 易用性与报错展示优化**：
  - 优化 `am list` 状态列对多行 / 原始 Google RPC JSON 报错（`banned_reason`、`forbidden_reason`、`disabled_reason`）的解析与单行截断，防止撑破终端表格排版。
  - 为 `am switch` 补充 `--email` 兼容参数并同步修正设置页 CLI 速查表（`am switch --target ide/app <email>`），同时支持 `-help` / `-hlep` / `--hlep` 快捷触发帮助输出。
- **按 `agy` 会话邮箱匹配 CLI 状态栏账号与额度（PR #4205, thanks to @Cans518）**：
  - 状态栏改为读取 `agy` 会话输入中的 `email` 并精确匹配本地账号额度，避免在管理器切号后已打开的 CLI 会话显示错账号与额度。
  - 同邮箱多账号场景下优先命中当前 `agy` 活跃账号；宿主省略或传入非法邮箱时自动隐藏，并在 `crates/am-core/src/cli_statusline.rs` 补充单元测试。
- **工具箱新增高影响操作与恢复说明页签（PR #4204, thanks to @Cans518）**：
  - 在桌面端工具箱（`crates/am-gui/ui/src/pages/Toolbox.tsx`）新增独立的「文件工具与危险操作」Tab，提供 10 项高影响 CLI 命令的中英文展开说明与一键复制按钮。
  - 同步更新 `docs/TOOLBOX_OPERATIONS.md` 与 `docs/TOOLBOX_OPERATIONS_ZH.md` 中的逐字节校验与 `.old` 回滚失败找回说明。
- **主窗口首次启动默认居中（PR #4203, thanks to @Cans518）**：
  - 在 `tauri.conf.json` 与 `tauri.windows.conf.json` 中为 `main` 窗口启用 `"center": true`，保证首次启动居中显示，同时保留多屏及用户自定义窗口位置。

## v0.0.10 (2026-12-04)

### English

- **AM Context Monitor (`am-monitor`) Local Calendar Day & Per-Turn Analytics Alignment (PR #4194, thanks to @cszo)**:
  - Aligned `Today` / `7 Days` / `30 Days` range cutoffs in `plugins/am-monitor/telemetry.mjs` (`buildUsageAnalytics`) with local calendar day boundaries (`00:00:00`, `today - 6`, `today - 29`) instead of rolling 24h windows.
  - Filtered and bucketed cross-day sessions per turn using each turn's `created_at` timestamp (falling back to `s.updated_at_ms`), counting only sessions with at least one matched turn.
  - Switched the 26-week activity heatmap and `dayMap` keys from UTC (`toISOString().slice(0, 10)`) to DST-safe local `YYYY-MM-DD` via `localDateKey()`.
- **Guarded Rust Project Toolbox (`am toolbox`) (PR #4191, thanks to @Cans518)**:
  - Added `am toolbox inspect|backup|restore` in `crates/am-cli/src/main.rs` scoped strictly to regular files inside the current working directory (rejecting directories, symlinks, and out-of-workspace paths).
  - Implemented non-overwriting timestamped backups (`create_new`, Unix `0600`, `sync_all`) and explicit `--confirm <target>` restores with staging, chunked comparison, and rollback on failure.
  - Added CLI integration tests (`crates/am-cli/tests/toolbox.rs`), bilingual operation guides (`docs/TOOLBOX_OPERATIONS.md`, `docs/TOOLBOX_OPERATIONS_ZH.md`), `docs/OPERATION_WARNINGS.md`, and README command table updates.
- **AGY Usage Stats, Account Probe, Desktop Window & Background Polling Optimization (PR #4189)**:
  - Scanned CLI session directories with cross-host deduplication and transcript fallback when DB usage is missing.
  - Added PLUS tier display, selection-based export, batch error feedback, and manual Gemini generation probe (distinguishing verification, appeal, and rate-limit states) on the Accounts page.
  - Integrated Windows main window controls, remembered last selected host in the tray popover, and reduced redundant work in `am-monitor` caching, Rust stats parsing, and background polling.

### 中文

- **对齐 AM Context Monitor（`am-monitor`）本地日历天范围与按轮次统计（PR #4194, thanks to @cszo）**：
  - 将 `plugins/am-monitor/telemetry.mjs`（`buildUsageAnalytics`）中的 `Today` / `7 Days` / `30 Days` 时间边界从滚动 24 小时对齐为本地日历天（`00:00:00`、`today - 6`、`today - 29`）。
  - 对跨天会话改为按每条 turn 的 `created_at` 时间戳（缺失时回退到 `s.updated_at_ms`）单独过滤与分桶，`session_count` 仅统计包含匹配轮次的会话。
  - 将 26 周活动热力图与 `dayMap` 的日期键从 UTC（`toISOString().slice(0, 10)`）改为基于 `localDateKey()` 的本地 `YYYY-MM-DD`。
- **新增受限 Rust 项目工具箱（`am toolbox`）（PR #4191, thanks to @Cans518）**：
  - 在 `crates/am-cli/src/main.rs` 新增 `am toolbox inspect|backup|restore`，仅允许操作当前工作目录内的普通文件，拒绝目录、符号链接与工作区外路径。
  - 备份使用 `create_new`、Unix `0600` 权限与 `sync_all`；恢复需显式传入 `--confirm <target>`，先暂存并逐块比较再替换，失败时尝试回滚旧目标。
  - 补充 CLI 集成测试（`crates/am-cli/tests/toolbox.rs`）、中英文操作手册（`docs/TOOLBOX_OPERATIONS.md`、`docs/TOOLBOX_OPERATIONS_ZH.md`）、`docs/OPERATION_WARNINGS.md` 及 README 命令速查表。
- **修复 `agy` 用量统计与账号检查，优化桌面窗口与后台轮询（PR #4189）**：
  - 支持扫描 CLI 会话目录并跨宿主去重，在数据库缺少用量时回退到会话日志。
  - 账号页新增 PLUS 等级显示、按选择导出、批量操作错误反馈及手动 Gemini 生成检查（区分验证、申诉与限流状态）。
  - 整合 Windows 主窗口控制键、托盘小窗记住上次选择的宿主，并复用会话汇总与解析结果以减少后台轮询重复工作。

## v0.0.9 (2026-12-03)

### English

- **AM Context Monitor (`am-monitor`) Session Turns Count Fix (Fixes #4180, PR #4181, thanks to @cszo)**:
  - Fixed session turn counts being capped at **80** in long sessions (`> 80` turns) across the Session KPI card (`#k-turns`), Share Report Card (`Current Session`), status bar pill, and hover tooltip.
  - Added `total_turns: scopedTurns.length` (with `total_turns: 0` fallback) to `analyzeTranscript()` in `plugins/am-monitor/telemetry.mjs` while keeping `turns: scopedTurns.slice(-80)` for the dual-curve sparkline.

### 中文

- **修复 AM Context Monitor（`am-monitor`）长会话轮数上限卡在 80 的问题（Fixes #4180, PR #4181, thanks to @cszo）**：
  - 修复在超过 80 轮的长会话中，Session KPI 卡片（`#k-turns`）、Share Report Card（`Current Session`）、状态栏胶囊与悬停提示中的轮数始终卡在 **80** 的问题。
  - 在 `plugins/am-monitor/telemetry.mjs` 的 `analyzeTranscript()` 返回值中新增 `total_turns: scopedTurns.length`（空数据兜底为 `0`），同时保留 `turns: scopedTurns.slice(-80)` 用于双曲线走势图渲染。

## v0.0.8 (2026-12-03)

### English

- **Hide Claude & GPT Quota Toggle & Unsupported Slot Sanitization (Fixes #4166)**:
  - Added a global **Hide Claude & GPT Quota** toggle synced across Dashboard, Accounts (table & card views), Settings, and Mini Popover using the unified `accounts_hide_claude_gpt_quota` storage key (aligned with the `beta` branch), plus a quick toolbar toggle button in Accounts.
  - Sanitized unsupported Claude/3P quota slots in both frontend (`quota.ts`) and backend (`am-core/src/quota/mod.rs`): when authoritative `quota_groups` omits the Claude group, accounts no longer fall back to `-disabled` placeholder models or stale `claude_percentage` values.
  - Upgraded `QuotaMatrixBar` with `ResizeObserver`-driven dynamic column calculation (`5px × 5px` tiles with `2px` spacing) so single-pool Gemini bars fill the full width while keeping identical tile dimensions across single- and dual-column layouts.
- **Windows Tray Popover, Lightweight Wake & Desktop Compatibility Fixes (PR #4162)**:
  - Fixed Windows tray popover empty border rendering, lightweight mode window wake-up, and desktop compatibility issues.

### 中文

- **新增隐藏 Claude & GPT 配额开关并修复不支持账号的误显（Fixes #4166）**：
  - 新增全局「隐藏 Claude & GPT 配额显示」开关，与 `beta` 分支对齐使用统一持久化键 `accounts_hide_claude_gpt_quota`，在账号管理页工具栏与设置页双向实时同步，覆盖仪表盘、账号列表/卡片与状态栏迷你悬浮窗。
  - 修复不支持 Claude 配额的账号误显 `100%` 的问题：前后端（`quota.ts`、`am-core/src/quota/mod.rs`）在权威 `quota_groups` 未包含 Claude/3P 组时不再回退至 `-disabled` 占位模型或残留的 `claude_percentage`，自动隐藏无效 Claude 槽位。
  - 优化 `QuotaMatrixBar` 晶格渲染：通过 `ResizeObserver` 按实际容器宽度动态计算列数（固定 `5px × 5px` 晶格与 `2px` 间距），单列显示 Gemini 时自动拉长占满整行且保持晶格大小与双列严格一致。
- **Windows 托盘悬窗、轻量模式唤起与桌面兼容性修复（PR #4162）**：
  - 修复 Windows 平台托盘悬窗空边框、轻量模式唤起及桌面兼容问题。

## v0.0.7 (2026-12-01)

### English

- **Fixed Double-Click Icon Failing to Wake Hidden Main Window (Fixes #4155, PR #4156, thanks to @mkbk13067)**:
  - Upgraded the `127.0.0.1:49271` single-instance lock into a **lock + activation channel** (`single_instance.rs`): secondary launches now send `AM-ACTIVATE-V1` to the running primary instance, which brings the main window to the foreground on the UI thread (rebuilding it if reclaimed by lightweight mode) and replies with `AM-OK-V1` / `AM-FAIL-V1`.
  - Eliminated silent failure modes when the port is occupied by an unresponsive peer or when main window reconstruction fails: Windows now displays a native `MessageBoxW` error dialog with recovery instructions, and `tray::show_main_window` logs reconstruction errors while `tray::activate_main_window` reports final window visibility.

### 中文

- **修复双击图标无法唤起已隐藏主窗口的问题（Fixes #4155，PR #4156，感谢 @mkbk13067）**：
  - 将 `127.0.0.1:49271` 单实例锁升级为**锁 + 激活通道**（`single_instance.rs`）：第二次启动应用时向首实例发送 `AM-ACTIVATE-V1` 激活请求，由首实例在 UI 线程唤起主窗口（必要时重建被轻量模式回收的窗口）并返回 `AM-OK-V1` / `AM-FAIL-V1` 回执。
  - 消除端口被无响应实例/其他程序占用以及窗口重建失败时的静默退出：Windows 下新增原生 `MessageBoxW` 错误提示弹窗说明处置办法，`tray::show_main_window` 记录重建失败日志，并新增 `tray::activate_main_window` 返回窗口最终可见状态。

## v0.0.6 (2026-11-28)

### English

- **Aligned 3-Tab Account Addition Flow & Dual-Client OAuth (PR #4123)**:
  - Reused the 3-tab `AddAccountDialog` flow (OAuth login, Refresh Token batch import, and local/custom Antigravity IDE `state.vscdb` database import) in `am-gui` alongside dedicated `oauth_flow.rs` background loopback callbacks and browser-open capability permissions.
  - Extended `am-core` with dual OAuth client support (`desktop` / `cli`), email-based account upsert, and local/custom SQLite DB credential extraction.
- **Proportional UI Zoom Control & Keyboard Shortcuts**:
  - Added proportional UI zoom scaling (`ZoomManager.tsx`, `zoom.ts`, `uiState.ts`) persisted in `am-core::config` (`ui_zoom`) with `Cmd/Ctrl + =`, `Cmd/Ctrl + -`, and `Cmd/Ctrl + 0` shortcuts, dedicated Settings zoom controls, and localized English/Chinese labels.
- **Aligned Account Tier Badges, Abnormal Status & Responsive Quota Bars**:
  - Aligned subscription tier badge classification (`FREE` / `PRO` / `ULTRA`), abnormal account status (`accountStatus.ts`) across Accounts, Dashboard, and MiniPopover, and responsive quota bar rendering so tight layouts keep status pills and quota bars cleanly aligned.

### 中文

- **对齐三标签页添加账号流程与双 OAuth 客户端支持（PR #4123）**：
  - 在 `am-gui` 中复用三标签页 `AddAccountDialog`（OAuth 授权登录、Refresh Token 批量导入、本机/自定义 Antigravity IDE `state.vscdb` 数据库导入），并补齐 `oauth_flow.rs` 本地回环监听与外部浏览器打开权限。
  - 在 `am-core` 中新增双 OAuth 客户端（`desktop` / `cli`）兼容、基于邮箱的账号幂等写入以及本机/自定义 SQLite 数据库凭据提取。
- **新增等比界面缩放控制、持久化与快捷键**：
  - 新增等比 UI 缩放控制（`ZoomManager.tsx`、`zoom.ts`、`uiState.ts`）与 `am-core::config`（`ui_zoom`）配置持久化，支持 `Cmd/Ctrl + =`、`Cmd/Ctrl + -`、`Cmd/Ctrl + 0` 快捷键及设置页缩放调节，并补齐中英双语文案。
- **对齐订阅等级徽章、异常状态判定与响应式配额条布局**：
  - 统一 Accounts、Dashboard 与 MiniPopover 三端的订阅等级徽章（`FREE` / `PRO` / `ULTRA`）与异常状态判定（`accountStatus.ts`），优化窄屏/紧凑布局下的响应式配额条展示。

## v0.0.5 (2026-11-28)

### English

- **Fixed Infinite Console Window Popups on Windows Toolbox Tab (Fixes #4118)**:
  - Replaced the 5-second Windows PowerShell `Get-Process` polling in `am-proxy::get_app_runtime_status()` with native two-phase `sysinfo` process-table inspection (`NtQuerySystemInformation` name scan + targeted `cmd`/`environ` lookup), eliminating repeated `conhost.exe` / `WindowsTerminal.exe` flashes, cutting polling overhead to sub-millisecond latency, and enabling live Windows `proxy_active` / `proxy_url` detection.
  - Enforced `CREATE_NO_WINDOW` (`0x0800_0000`) across all remaining Windows auxiliary subprocesses (`reg query`, graceful-exit `powershell`, `cmd /C` batch shims, and `am-core::runtime::spawn_and_reap` toast notifications), plus `windowsHide: true` on `am-monitor` plugin `execFile` calls.
  - Added an in-flight guard and `document.hidden` pause/resume (`visibilitychange`) to the Toolbox status poll, and moved `proxy_runtime_status`, `proxy_launch_app`, and desktop shortcut creation off Tokio worker threads via `spawn_blocking`.
- **Full Windows & Linux Toolbox Parity (`No-TUN Proxy`, Desktop Shortcuts & Custom Install Paths)**:
  - Implemented cross-platform desktop shortcuts (`create_desktop_shortcut` / `remove_desktop_shortcut` / `is_desktop_shortcut_installed`): silent zero-console Windows `.lnk` + `wscript.exe` `.vbs` launchers with native EXE icons (supporting OneDrive-redirected Desktop via `dirs::desktop_dir()`) and executable Linux `.desktop` entries alongside macOS `.app` wrappers.
  - Added Windows listening proxy process auto-detection (`netstat -ano -p tcp` with `CREATE_NO_WINDOW` + `sysinfo` PID lookup) for custom-port Clash / Mihomo / v2rayN / FlClash / sing-box clients, and hardened `reg query` parsing for `ProxyEnable` (`0x`/`0X`) and `ProxyServer` values containing spaces or prefix collisions.
  - Expanded Windows binary discovery (`%ProgramFiles%`, `%ProgramFiles(x86)%`, `PATH`, plus live running-process `exe()` fallback for custom drives such as `D:\`), excluded `antigravity-ide` / `antigravity-manager` / `am-gui` from Linux classic-app matching, prioritized `USERPROFILE` for Windows plugin directories, and added Windows `.exe` discovery + case-insensitive matching to `cli_statusline`.
- **AM Monitor Plugin Efficiency & Cross-Platform Wake**:
  - Deduplicated double `am` CLI polling in the Antigravity IDE extension with a 15-second TTL cache (invalidated immediately on account switch), expanded cross-platform `am` binary lookup paths, and added Windows/Linux support for waking the Antigravity Manager desktop app.

### 中文

- **彻底修复 Windows 工具箱标签页无限弹出命令行窗口（Fixes #4118）**：
  - 将 `am-proxy::get_app_runtime_status()` 在 Windows 下每 5 秒拉起 `powershell` `Get-Process` 的探测实现替换为原生两阶段 `sysinfo` 进程表扫描（`NtQuerySystemInformation` 轻量名匹配 + 按需读取命中进程的 `cmd`/`environ`），彻底消除 `conhost.exe` / `WindowsTerminal.exe` 反复闪烁弹窗，同时将探测耗时降至毫秒级并补齐 Windows 免 TUN 代理注入态识别。
  - 为 Windows 下其余所有后台辅助子进程统一补齐 `CREATE_NO_WINDOW (0x0800_0000)`（涵盖 `reg query`、优雅退出 `powershell`、`cmd /C` 启动器及 `am-core::runtime::spawn_and_reap` 桌面通知），并为 `am-monitor` 插件的所有 `execFile` 调用加上 `windowsHide: true`。
  - 为工具箱前端 5 秒状态轮询增加防重入锁与后台静默（`document.hidden` 暂停、切回前景 `visibilitychange` 立即刷新），并将 `proxy_runtime_status` / `proxy_launch_app` / 桌面快捷方式创建迁入 `tokio::task::spawn_blocking` 避免阻塞异步工作线程。
- **补齐 Windows / Linux 工具箱全能力对等（免 TUN 代理探测、无黑窗桌面图标与自定义盘符查找）**：
  - 新增跨平台桌面快捷启动器（`create_desktop_shortcut` / `remove_desktop_shortcut` / `is_desktop_shortcut_installed`）：在 macOS `.app` 基础上补齐 Windows 无黑窗 `.lnk` + `wscript.exe` `.vbs` 快捷方式（自动复用原版 EXE 图标，支持 OneDrive 重定向桌面路径）以及 Linux 可执行 `.desktop` 入口，修复点击「桌面图标」直接报错的问题。
  - 补齐 Windows 代理进程监听端口自动扫描（`netstat -ano -p tcp` + `CREATE_NO_WINDOW` + `sysinfo` 进程名映射），自动发现非默认端口的 Clash / Mihomo / v2rayN / FlClash / sing-box 客户端；重构 `reg query` 3 列严格解析器，修复含空格 `ProxyServer` 截断与相似键名误匹配问题。
  - 增强 Windows 目标程序定位（覆盖 `%ProgramFiles%`、`%ProgramFiles(x86)%`、`PATH` 及自定义盘符运行态进程反查），修复 Linux 下经典版进程名误匹配 IDE/管理器、Windows `USERPROFILE` 插件目录优先级以及 `cli_statusline` 的 `.exe` 路径与大小写兼容。
- **AM Monitor 插件减负与跨平台唤醒主程序**：
  - 合并 Antigravity IDE 扩展每次状态栏刷新重复调用 `am` CLI 的问题并增加 15 秒 TTL 缓存（切号即刻失效），扩展三端 `am` 可执行路径查找，并补齐 Windows / Linux 一键唤醒 Antigravity Manager 主程序支持。

---

## v0.0.4 (2026-11-28)

### English

- **No-TUN Transparent Proxy Acceleration (`am-proxy` Crate + Update-Proof Client Launchers)**:
  - Added a dedicated `am-proxy` crate that auto-detects local & system proxy endpoints with live TCP latency probing (reusing existing local proxy clients without TUN mode or patching original `.app` bundles), supports custom proxy URLs, and includes a fixed-port hot-switchable local relay (`RelayServer`, default `17890`).
  - Added one-click No-TUN launch and desktop shortcut wrappers for **Antigravity Desktop App** and **Antigravity IDE** (automatically syncing user proxy & loopback bypass settings so native Dock launches also work, with one-click restore), plus a managed Shell Hook for **`agy` CLI** with instant rollback.
  - Enabled automatic OS system proxy inheritance in `am-core`'s `shared_http_client()` (with `localhost` / `127.0.0.1` / `::1` bypass) so quota sync and update checks work seamlessly without TUN mode.
- **Native Zero-Patch Context Monitor Plugins Across All 3 Hosts (`AM Monitor`)**:
  - **Antigravity Desktop (`Sidecar UI`)**: Built a native right-hand Aux Pane plugin (`~/.gemini/config/plugins/am-monitor`, powered by `sidecar_sdk`) featuring live context window watermarks (`Current Window` post-`/compact` vs. `Full Session`), dual-ring cache hit & context gauge, TPS speed, 10-cell tool call matrix, model breakdown, denoised Top 4 heaviest steps & error diagnostics, 26-week heatmap, HD share report PNG export, in-panel account hot-switching, and smart auto-follow language & dark/light theme.
  - **Antigravity IDE Extension (`~/.antigravity-ide/extensions/am-monitor`)**: Added a native bottom status bar pill with customizable live metrics (context %, cache hit %, TPS, cost, turns, active account, G/C quota), rich hover summary, and one-click full Bento monitor panel.
  - **Antigravity CLI (`agy` Dual-Line Statusline)**: Added a zero-network, millisecond-fast dual-line ANSI statusline (`am statusline`) hooked into `~/.gemini/antigravity-cli/settings.json` displaying live context usage, active account quota, and proxy status — automatically backing up and losslessly restoring any pre-existing `statusLine` config on uninstall.
- **Apple HIG Toolbox Console & Full 12-Language Support**:
  - Added a new **Toolbox** tab (`NavMenu` + `Toolbox.tsx`) styled to match Dashboard, Stats, and Settings: top Apple segmented filter (`All Tools` / `No-TUN Proxy` / `Monitor Plugins`), 4-card status KPI strip, asymmetric `7 + 5` Bento grid, live running/proxy badges, and a post-install quick-entry guide.
  - Added full translations (69 keys) across all 12 locale packs (`zh`, `en`, `zh-TW`, `ja`, `ko`, `es`, `pt`, `ru`, `tr`, `vi`, `ar`, `my`).
- **Expanded `am` CLI Subcommands for Full Headless Parity**:
  - Added `am proxy` (`detect`, `relay`, `launch`, `hook`), `am session-context [--session] [--json]`, `am statusline`, and `am plugin` (`install`, `uninstall`, `status`).

### 中文

- **免 TUN 透明代理加速引擎（新增 `am-proxy` Crate + 零侵入抗更新启动器）**：
  - 新增独立 `am-proxy` 模块，自动探测本机与系统代理出口及实时 TCP 延迟（直接复用 Shadowrocket / Clash / Surge / v2ray 等本机代理软件，无需开启 TUN 模式，也绝不修改原版 `.app` 包），支持自定义代理地址与固定端口热切换本地中继（`RelayServer`，默认 `17890`）。
  - 支持对 **Antigravity 桌面版** 与 **Antigravity IDE** 一键免 TUN 启动及创建带原版图标的桌面快捷启动器（IDE 自动同步用户级代理与本地回环保护，直接点 Dock 原版图标同样生效，支持一键恢复默认），并为 **`agy` CLI** 提供托管式 Shell Hook 无感代理与一键还原。
  - 在 `am-core` 全局 `shared_http_client()` 中自动继承操作系统代理设置（内置 `localhost` / `127.0.0.1` / `::1` 回环直连保护），不开 TUN 即可稳定刷新配额与检查更新。
- **三宿主原生零侵入上下文监控插件（`AM Monitor` · 抗官方更新）**：
  - **Antigravity 桌面端（`Sidecar UI`）**：基于官方 `sidecar_sdk` 构建右侧原生辅助面板插件（安装至 `~/.gemini/config/plugins/am-monitor`），支持实时上下文水位与 `/compact` 压缩窗口识别（当前窗口 / 全会话切换）、双环缓存命中率与 ROI 回本倍率、TPS 生成速率、10 格工具调用矩阵、模型排行、降噪后的 Top 4 最重步骤与异常排查、近 26 周活跃热力图、高清 PNG 战报海报导出、面板内多账号热切换以及中英文与深浅色智能跟随。
  - **Antigravity IDE 扩展（`~/.antigravity-ide/extensions/am-monitor`）**：提供底部状态栏实时胶囊（可自定义勾选上下文 %、缓存命中 %、吐字速度、会话费用、轮次、当前账号与 G/C 额度）、富文本悬浮摘要与单击直达完整监控面板。
  - **Antigravity CLI（`agy` 双行实时状态栏）**：新增零网络请求、毫秒级响应的双行 ANSI 终端状态栏（`am statusline`），写入 `~/.gemini/antigravity-cli/settings.json` 实时展示 CTX 水位、当前账号额度与代理端口，安装前自动备份原有配置、卸载时无损还原。
- **全新 Apple HIG「工具箱」控制台与 12 国语言全量适配**：
  - 顶栏新增 **工具箱**（`Toolbox`）独立模块，与仪表盘 / 统计 / 设置保持 1:1 视觉统一：顶部 Apple 分段控制器（`全部工具 / 免 TUN 代理 / 监控插件`）、4 列状态 KPI 矩阵、`7 + 5` 非对称 Bento 双栏布局、运行态实时徽章及「安装后入口速览」引导卡。
  - 全部 12 份多语言包（`zh` / `en` / `zh-TW` / `ja` / `ko` / `es` / `pt` / `ru` / `tr` / `vi` / `ar` / `my`）同步补齐 69 条工具箱与导航词条。
- **`am` CLI 命令行能力全面对等扩展**：
  - 新增 `am proxy`（`detect` / `relay` / `launch` / `hook`）、`am session-context [--session] [--json]`、`am statusline` 与 `am plugin`（`install` / `uninstall` / `status`）子命令，完整覆盖终端与无头工作流。

---

## v0.0.3 (2026-11-26)

### English

- **Proactive Auto-Update & Two-Phase In-App Hot Update (`Rust UpdateController` + Apple HIG UX)**:
  - Added a background update scheduler in Rust (quietly checks 3s after launch and periodically every 24h while resident in tray, configurable via `config.json` `update.auto_check`, Settings toggle, or `am update --auto-check on|off`) with system proxy pass-through (`HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY`) and persistent version skipping (`skipped_version`).
  - Replaced single-shot destructive updates with a two-phase verified flow (`download()` with signature check → `Ready` → `install()` + safe tray-aware restart) hosted in a process-level Rust state machine (`updater://state`), surviving lightweight-mode WebView destruction and keeping the top Navbar update pill, translucent `UpdatePopover`, and Settings About panel synchronized.
  - Added install-channel routing for macOS **Homebrew Cask** (`brew upgrade --cask antigravity-manager` with native fallback), **Linux non-AppImage** (DEB/RPM graceful manual download to avoid `ENOEXEC`), and updated `Casks/antigravity-manager.rb` + `scripts/bump-version.mjs` to track explicit SemVer versions (`0.0.3`) instead of `:latest`.
  - Upgraded `am update` CLI with `--json`, `--install`, and `--auto-check on|off` for full headless/terminal parity.
- **Structured Bilingual Release Notes Renderer (`ReleaseNotesView`)**: Replaced raw Markdown `<pre>` dumps in both `UpdatePopover` and Settings About with a zero-dependency native renderer that auto-strips GitHub Release edition banners, matches the active UI language (`中文` / `English`) with a one-click `中文 | EN` segmented toggle, and formats nested bullets, bold titles, inline code pills, and external links cleanly.
- **1:1 HD Share Poster PNG Export Parity (`Polar` · `Radial` · `Hex Core` · `Matrix`)**: Rebuilt the `1280×720` Canvas PNG exporter so copied and downloaded posters match their live modal previews without losing data. Restored top time-slot / session-slice column headers (`00:00`, `01:15`, … / `00h`, `04h`, …) and the 2-column layout in **Matrix**, 6-axis radial spokes and labels (`TOK` / `HIT` / `CTX` / `TPS` / `OUT` / `REQ`) in **Polar**, `CACHE HIT` KPI + inner ring + colored model bars in **Radial**, 2-column honeycomb lattice strokes + token progress bars in **Hex Core**, template-specific gradient backgrounds/badges/footers, and cross-WebView `roundRect` fallback.
- **Smart Model Label Formatting & Variant Disambiguation**: Rewrote matrix axis shortening (`G4 Hydro·H`, `G4 Neon·XH`, `G4 Argon·H`) to eliminate broken parentheses and inconsistent casing, and preserved effort/variant suffixes (`(High)` / `(Med)` / `(XHigh)`) when truncating long model names in narrow telemetry lists and exported posters.
- **Unified Apple HIG Controls, Equal-Height Cards & Dark Mode Polish**:
  - Unified segmented active pills (`Dashboard` Reserve Accounts, `Token Stats` Ledger / Models / Projects Perf) and primary brand-blue actions with crisp dark-mode ring elevation (`dark:ring-white/[0.08]`), widened the Ledger search field (`w-56`) to prevent placeholder clipping, and fixed Hex Core orphan line-wrapping.
  - Balanced single-window (`5h` or `7d`) vs. dual-window (`5h` + `7d`) cards in the Accounts Grid via symmetrical equal-height quota containers, and fixed the host-switching spinner contrast on blue active buttons.
  - Added right-edge fade masks (`.fade-mask-right`) for horizontally scrollable model pill strips, soft bottom fade masks (`.fade-mask-bottom-soft`) for Mini Popover lists, sleek custom scrollbars (`.app-scroll` / `.mini-scroll`) across main views and modals, and informative hover tooltips on Dashboard Equalizer bars.

### 中文

- **主动更新发现与两阶段应用内热更新（Rust 统一状态机 + Apple HIG 交互）**：
  - 在 Rust 后端新增静默更新调度器（启动延迟 3 秒检查、托盘常驻期间按 24 小时冷却周期复检，支持 `config.json`、设置页开关及 `am update --auto-check on|off` 控制），并自动透传系统代理（`HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY`）与支持持久化「跳过此版本」。
  - 将应用内更新升级为进程级两阶段状态机（`download()` 先下载并校验签名 → 就绪后由用户决定「立即重启 / 稍后」再 `install()` 落盘替换并安全重启），支持轻量模式关窗重建 WebView 不丢进度，并打通顶栏克制小胶囊、右上角毛玻璃 `UpdatePopover` 卡片与「设置 → 数据存储与关于」的实时同步，同时修正 12 国语言按钮文案并透出真实错误详情。
  - 补齐跨平台安装渠道分流：macOS **Homebrew Cask** 优先走 `brew upgrade --cask antigravity-manager`（支持切回原生更新），**Linux 非 AppImage（DEB/RPM）** 自动降级手动下载避免 `ENOEXEC`；将 `Casks/antigravity-manager.rb` 从 `:latest` 修正为显式版本号（`0.0.3`）并纳入 `scripts/bump-version.mjs` 原子同步。
  - 增强终端 `am update` 子命令，支持 `--json`、`--install` 与 `--auto-check on|off`，实现 CLI / 无头环境与 GUI 能力对等。
- **结构化双语更新日志视图（`ReleaseNotesView`）**：告别原始 Markdown `<pre>` 裸文本与中英混排刷屏——自动剥离 GitHub Release 降级头部的安装指引、按当前界面语言默认展示中文或英文并提供 `中文 | EN` 一键胶囊切换，零依赖原生渲染分层小标题、多级列表、等宽代码胶囊与外部链接。
- **分享海报 1:1 高清 PNG 导出保真修复（`极坐标` · `放射光谱` · `蜂巢热核` · `暗夜矩阵`）**：重构 `1280×720` Canvas 导出渲染器，彻底解决复制图片 / 下载 PNG 时与弹窗预览脱节、丢失数据的问题——补齐 **暗夜矩阵** 顶部时间段列头（`00:00` / `01:15` … 或 `00h` / `04h` …）与双栏布局、**极坐标** 6 维径向轴线与标签（`TOK` / `HIT` / `CTX` / `TPS` / `OUT` / `REQ`）、**放射光谱** 缓存命中率主指标 / 内环辅助圆 / 彩色模型进度条、**蜂巢热核** 双栏晶格描边与 Token 进度条，统一深空渐变底板、模板专属徽标与跨 WebView `roundRect` 兜底。
- **模型名智能缩写与规格后缀保真**：重写热力矩阵纵轴模型缩写（`G4 Hydro·H`、`G4 Neon·XH`、`G4 Argon·H`），消除断括号与大小写不统一问题；窄列表及导出海报截断长模型名时自动保留尾部规格后缀（`(High)` / `(Med)` / `(XHigh)`），避免同系列模型撞名。
- **全站 Apple HIG 视觉统一、等高卡片与暗黑模式细节精修**：
  - 统一 `Dashboard` 备用账号、`Token Stats` 流水 / 模型 / 工程页的分段胶囊选中态与品牌蓝主操作色，补齐暗黑模式微描边层级（`dark:ring-white/[0.08]`）；扩宽流水页搜索框避免占位符截断，修复蜂巢海报副标题孤行换行。
  - 优化账号网格视图单窗口（仅 `5h` 或 `7d`）与双窗口卡片并排时的等高对称节奏，并修复切号加载中蓝底蓝字导致旋转图标不可见的细节问题。
  - 为横向模型筛选条增加右侧渐隐遮罩（`.fade-mask-right`），为 Mini 悬浮窗列表增加柔和底部渐隐（`.fade-mask-bottom-soft`），全站主画布与弹窗切换轻盈细滚动条（`.app-scroll` / `.mini-scroll`），并为仪表盘脉冲等化器补齐悬停语义提示。

---

## v0.0.2 (2026-11-26)

### English

- **Cross-Platform Active Host Account Detection (`macOS` · `Windows` · `Linux`)**: Fixed an issue where **Antigravity Desktop App (≥ 2.0.0)** showed as unbound (`not_configured` / `Not Linked`) after switching **Antigravity IDE** or signing in natively. Now combines OS Keyring (`macOS Keychain` / `Windows Credential Manager` / `Linux Secret Service`), `~/.gemini/jetski-standalone-oauth-token`, host-exclusive `app_storage.json`, SQLite `state.vscdb` (`authStateWithContextSentinelKey` + `id_token` JWT email fallback), and custom Settings paths while keeping App / IDE / ACP / CLI isolated.
- **ACP Plugin & Native `agy` CLI Credential Parity**: Unified cross-platform Keyring fallback (`gemini:antigravity-acp`) for ACP Plugin and Keyring / `oauth_creds.json` detection for native `agy` CLI installs without an exclusive `antigravity-oauth-token` file.
- **Windows & Linux Host Discovery Hardening**: Added Windows `ProgramFiles` / `ProgramFiles(x86)` install discovery, `%APPDATA%` / `%LOCALAPPDATA%` fallbacks, Linux case-sensitive folder variants (`antigravity-ide` / `antigravity_ide` / `antigravity`), and fixed Linux static version resolution when target roots are directories.
- **CLI & Dashboard Status Polish**: Added an `Active Account` column to `am current` for CLI/headless parity, and replaced the raw `'not_configured'` fallback string on the Dashboard switcher card with localized unbound labels.
- **Single-Row Multilingual Accounts Toolbar (Apple HIG Redesign)**: Eliminated toolbar line-wrapping across all 12 UI languages and narrow (`900px`) windows by unifying controls to a `28px` baseline, adding a focus-expanding search field with inline clear, converting tag/sort/refresh controls into borderless icon buttons with tooltips and hairline dividers, consolidating `Import` / `Export` into a `⋯` overflow menu, and keeping `+ Add Account` as the sole filled primary CTA (also fixing icon-text spacing).

### 中文

- **三端跨平台当前账号检测修复（`macOS` · `Windows` · `Linux`）**：修复切换 **Antigravity IDE** 或原生登录后 **Antigravity 桌面端（≥ 2.0.0）** 显示 `not_configured` / `未绑定账号` 的问题；统一整合三端系统凭据库（macOS Keychain / Windows 凭据管理器 / Linux Secret Service）、`~/.gemini/jetski-standalone-oauth-token`、宿主专属 `app_storage.json`、`state.vscdb`（含 `authStateWithContextSentinelKey` 与 `id_token` JWT 邮箱回退）以及设置页自定义路径，同时保持 App / IDE / ACP / CLI 四端隔离不串号。
- **ACP 插件与原生 `agy` CLI 凭据读取补齐**：为 ACP 插件补充跨平台系统凭据库（`gemini:antigravity-acp`）回退，支持原生未生成独立 `antigravity-oauth-token` 文件的 `agy` CLI 自动读取系统凭据库与 `oauth_creds.json` / `google_accounts.json`。
- **Windows / Linux 宿主路径与版本探测加固**：补齐 Windows `ProgramFiles` / `ProgramFiles(x86)` 全局安装目录与 `%APPDATA%` / `%LOCALAPPDATA%` 探测、Linux 大小写目录变体（`antigravity-ide` / `antigravity_ide` / `antigravity`），并修复 Linux 下目录型安装路径无法静态读取版本号的问题。
- **CLI 与仪表盘展示优化**：`am current` 新增 `Active Account` 列实现终端诊断对齐，仪表盘切号卡片未绑定时改为国际化文案显示。
- **账号页多语言单行工具栏重构（Apple HIG 风格）**：彻底解决 12 种语言及 `900px` 窄窗下的子工具栏换行问题；统一所有控件为 `28px` 基线高度，搜索框支持聚焦微扩与一键清空，标签 / 排序 / 刷新改为无边框图标按钮配悬停提示与细分割线，将导入 / 导出收纳进 `⋯` 更多菜单，仅保留蓝底 `+ 授权登录` 作为唯一主 CTA 并修复图标与文字间距。

---

## v0.0.1 (2026-11-25)

### English

- **Modular Rust Workspace (`am-core` + `am-cli` + `am-gui`)**: Decoupled core domain engine from desktop GUI (Tauri v2 + React 18) and standalone cross-platform CLI (`am` / `am.exe`) sharing one SQLite store.
- **Zero-Proxy 4-Host Account Switching**: Direct SQLite & system Keyring (macOS Keychain / Windows Credential Manager / Linux Secret Service) credential injection for **Antigravity Desktop App**, **Antigravity IDE**, **ACP Plugin (VS Code / Cursor)**, and **Antigravity CLI (`agy`)**, with per-account hardware fingerprint isolation.
- **Dual-Pool `5h` / `7d` Quota Monitor & Smart-Pick Engine**: Real-time Gemini & Claude quota tracking with `Max Quota`, `Expiring Soon`, `Tier First`, and `Balanced LRU` smart-pick strategies.
- **Zero-MITM Local Telemetry Studio & Share Posters**: Purely local read-only SQLite analytics for token throughput, cache hit rate, TTFT/TPS, workspace leaderboards, and one-click `1280×720` (`16:9`) HD shareable posters in 4 themes.
- **Menu Bar / System Tray Mini Popover & Lightweight Mode**: Dual-mode tray popover (`Quick Switch` / `Today Stats`), quiet login autostart, and WebView renderer release in background lightweight mode.
- **Cross-Platform CLI Packaging & Setup (`macOS` · `Windows` · `Linux`)**: Bundled `am` / `am.exe` sidecar inside desktop installers via Tauri `externalBin`, with OS-aware global `am` registration commands in Settings.
- **12-Language UI Localization**: On-demand i18n packs (`zh`, `zh-TW`, `en`, `ja`, `ko`, `ru`, `es`, `pt`, `tr`, `vi`, `ar`, `my`).

### 中文

- **模块化 Rust 工作空间（`am-core` + `am-cli` + `am-gui`）**：核心领域引擎与 Tauri v2 + React 18 桌面端、独立跨平台命令行（`am` / `am.exe`）彻底解耦，共享同一本地 SQLite 凭据库。
- **零反代四宿主无感热切**：原生直写 SQLite 与三端系统凭据库（macOS Keychain / Windows 凭据管理器 / Linux Secret Service），覆盖 **Antigravity 原生桌面端**、**Antigravity IDE**、**ACP 插件（VS Code / Cursor）** 与 **Antigravity CLI（`agy`）**，单号独立硬件指纹隔离。
- **双池 `5h` / `7d` 配额监控与智能选号**：实时监控 Gemini / Claude 双模型池余量与重置窗口，内置「余量优先 / 临近重置 / 等级优先 / 均衡轮换」四种智能选号策略。
- **零劫持本地遥测大盘与战报海报**：纯本地只读解析 SQLite 流水，呈现 Token 吞吐、缓存命中率、TTFT / TPS 速率与工程排行，支持 4 套暗黑主题一键生成 `1280×720`（`16:9`）高清战报海报。
- **菜单栏 / 系统托盘双模 Mini 弹窗与轻量模式**：支持「账号切号 / 今日数据」双模秒切、免打扰开机自启以及后台释放 WebView 渲染进程的轻量模式。
- **全平台 CLI Sidecar 内嵌打包（`macOS` · `Windows` · `Linux`）**：通过 Tauri `externalBin` 将 `am` / `am.exe` 随各端安装包一并分发，设置页按当前系统动态展示对应注册命令。
- **12 国语言按需国际化**：内置 `zh`、`zh-TW`、`en`、`ja`、`ko`、`ru`、`es`、`pt`、`tr`、`vi`、`ar`、`my` 按需加载语言包。
