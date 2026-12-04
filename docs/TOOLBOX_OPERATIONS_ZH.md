# Rust 项目工具箱与高影响操作说明

本文件记录 Manager 内可审计的本地项目工具箱入口。用户提供的上游项目是一个会修改 Antigravity 客户端脚本/二进制文件，并试图改变区域、授权或 eligibility 判定的 Patcher；此类修改不作为本仓库功能移植。本次 Rust 工具箱限定为用户明确指定的当前项目目录内普通文件：检查元信息、创建不覆盖的带时间戳备份，以及从备份恢复文件。它不是对任意程序或第三方客户端执行补丁的通用接口。

## 能力边界

- 核心应用、CLI 与 Tauri 后端已经由 Rust workspace 驱动。工具箱 CLI 使用同一 `am` 可执行文件，不新增 Python/Node 运行依赖。
- `am toolbox inspect PATH` 只读取文件元信息；它会拒绝目录和符号链接。
- `am toolbox backup PATH --confirm PATH` 将普通文件复制为 `文件名.UNIX时间戳.bak`。可选 `--destination DIR` 指定一个已存在的目录。源文件和备份目录必须位于当前项目工作目录中。原文件保留不变，目标若已存在则失败退出。
- `am toolbox restore BACKUP TARGET --confirm TARGET` 在目标旁暂存非空备份，逐字节校验副本并沿用目标权限，再替换目标。目标必须是另一个已存在的普通文件。替换与回滚的故障处理见下文。
- 当前版本不提供对二进制、JS bundle、IDE/CLI 执行文件的特征码修改、授权/区域/资格检查变更、进程注入或静默更新。

## 示例

```bash
# 只读查看文件信息
am toolbox inspect ./settings.json

# 显式确认并备份（确认参数必须与 PATH 完全相同）
am toolbox backup ./settings.json --confirm ./settings.json

# 将备份恢复到现有目标；恢复会覆盖目标文件
am toolbox restore ./settings.json.1730000000.bak ./settings.json --confirm ./settings.json
```

路径尽量使用绝对路径，避免当前工作目录变化导致确认歧义。恢复前先为当前目标另做一份备份。备份目录应采用用户可控的本地位置，并限制系统访问权限；账号导出、配置等文件可能含有凭证或个人数据。

## 高影响操作警示

`am delete`、`am import --overwrite`、`am device-reset`、`am switch --restart`、`am proxy hook --remove`、`am plugin uninstall`、`am update --install` 可能删除或覆盖本地资料、变更宿主状态、修改 Shell 配置或替换程序文件。执行前请确认目标、关闭相关宿主（如适用）、阅读命令帮助并准备可验证的备份。不要把包含 Refresh Token 的备份提交到 Git、上传到工单或粘贴到聊天中。

CLI 旧命令保留原有语义；`toolbox` 并不会自动包裹上述所有命令。对于插件卸载与 Shell Hook 移除，先通过对应 `status`/配置读取命令检查目标，再人工保存待变更文件。遇到版本不匹配、目标不明确、备份不可读、磁盘空间不足或权限异常时停止操作，保留原文件并先排查。

## 故障恢复

1. 不要反复执行恢复命令；每次恢复都会覆盖当前目标。
2. 检查备份与目标路径、文件长度及时间戳。恢复命令会拒绝空备份和符号链接目标。
3. 原目标移到同目录的 `.old` 文件后，若暂存副本未能就位，工具会尝试把原件移回。若回滚也失败，请按报错中的路径找回原件。若恢复成功但旧副本清理失败，核验新文件后再处理提示中的旧副本。
4. 保存命令输出、`am --version`、操作时间和目标路径用于诊断，日志中不要包含 Refresh Token 或其他秘密。

## Rust 迁移原则

优先将纯计算、文件解析、校验和序列化行为放进 `am-core`，由 CLI/Tauri 调用共享逻辑；Node/TypeScript 仅保留 Vite 构建、VS Code API 和 Sidecar SDK 等宿主适配层。迁移遥测时先固定 JSON schema 与测试 fixtures，确保上下文窗口、费用、压缩统计、TPS 与历史数据口径一致。账号切换、Keyring、SQLite、OAuth 和宿主进程生命周期不做无基线的大规模重写。

## 验收

- `am toolbox inspect` 不修改文件。
- 错误确认值、目录、符号链接、空备份、同一源/目标和已存在备份名称均以非零退出结束。
- 备份前后源内容一致；恢复后目标长度与备份长度一致。
- Windows/macOS/Linux 由 CI 覆盖文件替换和权限差异；当前本机验证以编译与 focused tests 为准。
