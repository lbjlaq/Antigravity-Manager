# Build the Copilot Manager Windows installer

Run these commands on the Windows machine. The output is an NSIS installer
for the modified Manager. The Copilot API remains a separate Docker service.

## First-time build tools

Open PowerShell as Administrator and install the compiler and native build tools:

```powershell
winget install --id Microsoft.VisualStudio.2022.BuildTools --exact --source winget --override "--wait --passive --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
winget install --id Rustlang.Rustup --exact --source winget
winget install --id Kitware.CMake --exact --source winget
winget install --id GoLang.Go --exact --source winget
winget install --id StrawberryPerl.StrawberryPerl --exact --source winget
winget install --id NASM.NASM --exact --source winget
winget install --id LLVM.LLVM --exact --source winget
winget install --id Ninja-build.Ninja --exact --source winget
```

For Visual Studio Build Tools, the **Desktop development with C++** workload
must include the x64/x86 compiler and a Windows SDK. The extra CMake, Go, Perl,
NASM, LLVM and Ninja tools support the project's native TLS dependencies.
Close PowerShell after installation, then open a new normal PowerShell window.

## Build

```powershell
cd C:\workspace\personal\Antigravity-Manager
rustup default stable-x86_64-pc-windows-msvc
.\scripts\build-windows-local.ps1
```

The script loads the Visual Studio x64 environment, detects missing tools,
builds the frontend through Tauri's configured build hook, and creates the
NSIS installer. `-Jobs 4` changes the Rust compilation concurrency; the default
is two jobs. A temporary config disables updater artifact signing, and
`--no-sign` skips Windows code signing. The original Tauri config and process
environment are preserved. These signing options do **not** disable the app's
upstream update checks.

The installer is created under:

```text
C:\workspace\personal\Antigravity-Manager\src-tauri\target\release\bundle\nsis\
```

## Use the installed build

Back up the existing Manager data and fully exit the previous app, including
its tray process, before installing the custom build. Keep the current proxy
port and credentials when reusing an existing Cloudflare origin route.

The Docker-only hostname `copilot-api` cannot be used by a Windows EXE.
Publish the Copilot container on a Windows loopback port and use that
`http://127.0.0.1:<port>/v1` URL in the new app's API account settings.
The container's current Compose configuration exposes port 8000 only within
Docker, so that port publication is a separate setup step.

Use a separate update channel or disable automatic upstream update checks for
a custom installation so a later official release does not replace the Copilot
changes. The build script creates the installer; it does not install it or
change the Cloudflare route.
