# Operation Warnings / 操作警示

Read this notice before using commands that change application files, local account data, shell settings, plugins, or host processes. / 在使用会修改应用文件、本地账号数据、Shell 设置、插件或宿主进程的命令前，请先阅读本说明。

## Before acting / 操作前

- Verify the exact target path and the selected account/host. Close the host application where the operation requires exclusive access. / 核对目标路径、账号和宿主；需要独占访问时先退出宿主应用。
- Create a restorable backup and verify it is readable and non-empty. Keep credential-containing files local and access-controlled. / 创建可恢复备份，并确认其可读且非空。含凭证的文件应保存在本地并限制访问。
- Review the command and its flags. `--overwrite`, delete, uninstall, reset, restart, hook removal, and install/update actions have side effects. / 检查命令和参数；覆盖、删除、卸载、重置、重启、移除 Hook、安装/更新均会产生副作用。
- Avoid running commands against paths copied from untrusted messages or scripts. Do not use elevated privileges unless the platform operation genuinely requires it. / 不要对来自不可信消息或脚本的路径直接执行命令；除非平台操作确有需要，否则不要提升权限。

## After acting / 操作后

- Verify the result in the application and check the backup remains available. Keep the old copy until the new state has been validated. / 在应用中验证结果并确认备份仍可用；新状态验收前保留旧副本。
- If the target is ambiguous, backup creation fails, or the observed version differs from expectations, stop and diagnose rather than repeating the mutation. / 目标有歧义、备份失败或版本与预期不符时，先停止并排查，不要重复修改。
- Redact tokens, cookies, account identifiers, and private paths from issue reports and logs. / 提交问题和日志前，脱敏 Token、Cookie、账号标识与个人路径。

## Reversal / 回滚

Use the relevant application's own restore/uninstall flow where available. For ordinary files in the project working tree, `am toolbox backup` and `am toolbox restore` provide explicit file-level copies and restoration. Check target and backup paths carefully because restore overwrites an existing target. / 优先使用应用自身的恢复或卸载流程。对于项目工作目录中的普通文件，可用 `am toolbox backup` 和 `am toolbox restore` 显式备份/恢复。恢复会覆盖现有目标，务必核对源与目标路径。
