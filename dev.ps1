# Run cargo inside the Visual Studio Build Tools environment.
# Usage:  .\dev.ps1 run      .\dev.ps1 test --workspace
#         .\dev.ps1 clippy --workspace --all-targets '--' -D warnings   (quote '--': PowerShell eats a bare one)
#
# Why: on this machine the VS Community install has the linker but no C runtime libs,
# so cargo must use Build Tools. Also, very long project paths overflow Windows' 260-char
# limit, so the build output goes to a short folder.

$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs = & $vswhere -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
    -find "VC\Tools\MSVC\*\lib\x64\msvcrt.lib" | Select-Object -First 1
if (-not $vs) { throw "No Visual Studio install with the C++ libraries found." }
$vcvars = Join-Path ($vs -replace '\\VC\\Tools\\MSVC\\.*$', '') "VC\Auxiliary\Build\vcvars64.bat"

if (-not $env:CARGO_TARGET_DIR -and $PSScriptRoot.Length -gt 80) {
    $env:CARGO_TARGET_DIR = Join-Path $env:LOCALAPPDATA "livre-target"
}
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"

Push-Location $PSScriptRoot
try { cmd /c "`"$vcvars`" >nul 2>nul && cargo $($args -join ' ')" }
finally { Pop-Location }
exit $LASTEXITCODE
