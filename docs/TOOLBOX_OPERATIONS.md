# Rust Toolbox and High-Impact Operations

This guide documents the local project toolbox. The upstream project supplied by the user patches Antigravity client scripts/binaries and attempts to alter region, license, or eligibility checks; those behaviors are not ported into this repository. The Rust toolbox is limited to explicitly named regular files inside the current project working directory: metadata inspection, non-overwriting timestamped backups, and restoration from a backup. It is not a generic patch interface for arbitrary programs or third-party clients.

## Capabilities and boundaries

- The application, CLI, and Tauri backend are already built around the Rust workspace. The toolbox uses the existing `am` binary and adds no Python or Node runtime dependency.
- `am toolbox inspect PATH` reads file metadata only and rejects directories and symbolic links.
- `am toolbox backup PATH --confirm PATH` copies a regular file to `filename.UNIX_TIMESTAMP.bak`. Use optional `--destination DIR` to select an existing backup directory. The source remains unchanged; an existing destination filename causes a failure.
- `am toolbox restore BACKUP TARGET --confirm TARGET` stages the backup next to the target, checks the staged size, then replaces the target. The target must already be a regular file; the backup must be non-empty; source and target cannot resolve to the same file. If replacement fails, the original target is restored where possible.
- This version does not modify binary/JS bundles, IDE/CLI executables, region, license, or eligibility checks, inject into processes, or silently update software.

## Examples

```bash
# Read-only file metadata
am toolbox inspect ./settings.json

# Explicitly confirm and create a backup (confirmation must exactly match PATH)
am toolbox backup ./settings.json --confirm ./settings.json

# Restore over an existing target (overwrites that target)
am toolbox restore ./settings.json.1730000000.bak ./settings.json --confirm ./settings.json
```

Prefer absolute paths to avoid ambiguity if the working directory changes. Back up the current target before restoring. Keep backups in a user-controlled local directory with appropriate access restrictions; account exports and configuration files may contain credentials or personal data.

## High-impact operation warnings

`am delete`, `am import --overwrite`, `am device-reset`, `am switch --restart`, `am proxy hook --remove`, `am plugin uninstall`, and `am update --install` can remove or overwrite local data, change host state, edit shell configuration, or replace program files. Confirm the target, close related hosts when appropriate, review command help, and prepare a verifiable backup first. Never commit an account export containing Refresh Tokens, upload it to an issue, or paste it into chat.

Existing CLI commands retain their current semantics; `toolbox` does not automatically wrap all of them. Before plugin uninstall or Shell Hook removal, inspect status/configuration and save the affected files. Stop and investigate version mismatches, ambiguous targets, unreadable backups, low disk space, or permission errors; retain the original files.

## Recovery

1. Do not repeat restore commands blindly; each restore overwrites the current target.
2. Check backup and target paths, sizes, and timestamps. The command rejects empty backups and symbolic-link targets.
3. If restore fails, the staging file is cleaned up where possible and the original target is retained. Check file locks, permissions, and the destination volume before retrying.
4. Preserve command output, `am --version`, operation time, and target path for diagnosis. Do not include Refresh Tokens or other secrets in logs.

## Rust migration strategy

Move pure computation, file parsing, validation, and serialization into `am-core` and call shared logic from CLI/Tauri. Keep Node/TypeScript for Vite, VS Code APIs, and Sidecar SDK host adapters. For telemetry migration, freeze the JSON schema and test fixtures first, preserving context-window, cost, compaction, TPS, and historical-data semantics. Avoid large un-baselined rewrites of account switching, Keyring, SQLite, OAuth, or host process lifecycles.

## Acceptance checks

- `am toolbox inspect` does not modify files.
- Wrong confirmation, directories, symbolic links, empty backups, identical source/target, and existing backup names fail with a non-zero exit.
- Source content stays unchanged during backup; after restore, target and backup sizes match.
- CI should cover Windows/macOS/Linux file replacement and permission differences; local validation should run formatting and focused tests.
