$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

Write-Host "=== 1. Rust unit & live Win32/daemon tests ==="
cargo test --workspace -- --nocapture
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "=== 2. Build release binary and C ABI DLL ==="
cargo build --release --workspace
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "=== 3. Compile and run C11 ABI test ==="
$outDir = Join-Path $root "target\release"
$exeOut = Join-Path $outDir "test_abi.exe"
$cSrc   = Join-Path $root "c\test_abi.c"
$incDir = Join-Path $root "include"
$lib    = Join-Path $outDir "winctl_ffi.dll.lib"

$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$clPath = $null
if (Test-Path $vswhere) {
    $vsRoot = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if ($vsRoot) {
        $vcvars = Join-Path $vsRoot "VC\Auxiliary\Build\vcvars64.bat"
        if (Test-Path $vcvars) {
            cmd /c "`"$vcvars`" >nul && cl /nologo /W4 /WX /I`"$incDir`" `"$cSrc`" /Fo:`"$outDir\\`" /Fe:`"$exeOut`" /link `"$lib`""
            if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
            $clPath = $vcvars
        }
    }
}
if (-not $clPath) {
    gcc -Wall -Wextra -Werror -I"$incDir" "$cSrc" -L"$outDir" -lwinctl_ffi.dll -o "$exeOut"
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

& $exeOut
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "=== All tests passed ==="
