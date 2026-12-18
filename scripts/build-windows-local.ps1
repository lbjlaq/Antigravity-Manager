[CmdletBinding()]
param(
    [ValidateRange(1, 32)][int]$Jobs = 2
)

$ErrorActionPreference = 'Stop'
$repoPath = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$savedEnvironment = @{}
$configOverride = Join-Path $env:TEMP ("antigravity-local-build-{0}.json" -f [guid]::NewGuid().ToString('N'))

function Set-BuildEnvironment([string]$Name, [string]$Value) {
    if (-not $savedEnvironment.ContainsKey($Name)) {
        $savedEnvironment[$Name] = [Environment]::GetEnvironmentVariable($Name, 'Process')
    }
    [Environment]::SetEnvironmentVariable($Name, $Value, 'Process')
}

Push-Location -LiteralPath $repoPath
try {
    $toolDirectories = @(@(
        (Join-Path $env:USERPROFILE '.cargo\bin'),
        (Join-Path $env:ProgramFiles 'CMake\bin'),
        (Join-Path $env:ProgramFiles 'LLVM\bin'),
        (Join-Path $env:ProgramFiles 'Go\bin'),
        (Join-Path $env:ProgramFiles 'NASM'),
        (Join-Path $env:LOCALAPPDATA 'bin\NASM'),
        (Join-Path $env:LOCALAPPDATA 'Programs\NASM'),
        'C:\Strawberry\perl\bin'
    ) | Where-Object { Test-Path -LiteralPath $_ -PathType Container })
    Set-BuildEnvironment 'PATH' (($toolDirectories + @($env:PATH)) -join ';')

    $vswherePath = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    $vsInstall = $null
    if (Test-Path -LiteralPath $vswherePath) {
        $vsInstall = & $vswherePath -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    }
    if (-not [string]::IsNullOrWhiteSpace($vsInstall)) {
        $developerCommand = Join-Path $vsInstall.Trim() 'Common7\Tools\VsDevCmd.bat'
        $environmentCommand = 'call "{0}" -no_logo -arch=x64 -host_arch=x64 >nul && set' -f $developerCommand
        $environmentLines = & $env:ComSpec /d /c $environmentCommand
        if ($LASTEXITCODE -ne 0) { throw 'Could not load the Visual Studio x64 build environment.' }
        $compilerVariables = @('PATH', 'INCLUDE', 'LIB', 'LIBPATH', 'VCINSTALLDIR', 'VCToolsInstallDir', 'WindowsSdkDir', 'WindowsSDKVersion', 'UniversalCRTSdkDir', 'UCRTVersion', 'VisualStudioVersion')
        foreach ($line in $environmentLines) {
            $separator = $line.IndexOf('=')
            if ($separator -gt 0) {
                $name = $line.Substring(0, $separator)
                if ($compilerVariables -contains $name) {
                    Set-BuildEnvironment $name $line.Substring($separator + 1)
                }
            }
        }
    }

    # Strawberry's GCC tools can shadow MSVC utilities. Keep Perl, and isolate
    # this change to the build process; the original environment is restored.
    Set-BuildEnvironment 'PATH' (($env:PATH -split ';' | Where-Object { $_ -notmatch '(?i)\\Strawberry\\c\\bin\\?$' }) -join ';')
    $missing = @()
    foreach ($tool in @('node.exe', 'npm.cmd', 'cargo.exe', 'rustc.exe', 'cl.exe', 'cmake.exe', 'go.exe', 'perl.exe', 'nasm.exe', 'ninja.exe')) {
        if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) { $missing += $tool }
    }

    $clangDirectory = $env:LIBCLANG_PATH
    if ([string]::IsNullOrWhiteSpace($clangDirectory)) {
        $clangCommand = Get-Command clang.exe -ErrorAction SilentlyContinue
        if ($clangCommand) { $clangDirectory = Split-Path -Parent $clangCommand.Source }
    }
    if ([string]::IsNullOrWhiteSpace($clangDirectory) -or -not (Test-Path -LiteralPath (Join-Path $clangDirectory 'libclang.dll') -PathType Leaf)) {
        $missing += 'LLVM/libclang.dll'
    }
    if ($missing.Count -gt 0) {
        throw ("Missing build tools: {0}. Follow docs/windows-local-build.md, reopen PowerShell, then retry." -f ($missing -join ', '))
    }
    Set-BuildEnvironment 'LIBCLANG_PATH' $clangDirectory
    Set-BuildEnvironment 'CMAKE_GENERATOR' 'Ninja'
    Set-BuildEnvironment 'CARGO_BUILD_JOBS' ([string]$Jobs)

    $rustVersion = (& rustc.exe -vV) -join "`n"
    if ($rustVersion -notmatch 'host: x86_64-pc-windows-msvc') {
        throw 'Use the Windows x64 MSVC Rust toolchain: rustup default stable-x86_64-pc-windows-msvc'
    }
    if (-not (Test-Path -LiteralPath 'node_modules\@tauri-apps\cli\tauri.js' -PathType Leaf)) {
        & npm.cmd ci --legacy-peer-deps --no-audit --no-fund
        if ($LASTEXITCODE -ne 0) { throw 'Installing frontend dependencies failed.' }
    }

    [System.IO.File]::WriteAllText($configOverride, '{"bundle":{"createUpdaterArtifacts":false}}', [System.Text.UTF8Encoding]::new($false))
    & npm.cmd run tauri -- build --bundles nsis --config $configOverride --no-sign --ci
    if ($LASTEXITCODE -ne 0) { throw 'Windows installer build failed. See the compiler output above.' }

    $bundleDirectory = Join-Path $repoPath 'src-tauri\target\release\bundle\nsis'
    $installers = @(Get-ChildItem -LiteralPath $bundleDirectory -Filter '*.exe' -File)
    if ($installers.Count -eq 0) { throw 'Build finished but no NSIS installer was found.' }
    Write-Host 'Windows installers:'
    $installers | ForEach-Object { Write-Host $_.FullName }
} finally {
    if (Test-Path -LiteralPath $configOverride -PathType Leaf) {
        Remove-Item -LiteralPath $configOverride
    }
    foreach ($name in $savedEnvironment.Keys) {
        [Environment]::SetEnvironmentVariable($name, $savedEnvironment[$name], 'Process')
    }
    Pop-Location
}
