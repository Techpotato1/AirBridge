<#
.SYNOPSIS
Compiles, test-signs, and installs AirBridgeL2cap.sys on Windows 11 (x64).
Requires: Windows 11 WDK + MSVC Build Tools + Administrator PowerShell + Test Mode enabled.
#>
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$drvDir = Join-Path $root 'driver'
$outDir = Join-Path $drvDir 'out'
New-Item -ItemType Directory -Force -Path $outDir | Out-Null

# Locate WDK & MSVC paths automatically
$kitsRoot = 'C:\Program Files (x86)\Windows Kits\10'
$wdkVer = (Get-ChildItem "$kitsRoot\Include" -Directory | Where-Object { $_.Name -like '10.0.*' } | Sort-Object Name -Descending | Select-Object -First 1).Name
if (-not $wdkVer) { throw "Windows 10/11 WDK not found under $kitsRoot. Install via: winget install Microsoft.WindowsWDK" }

$vsWhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vsPath = & $vsWhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vsPath) { throw "MSVC Build Tools not found." }
$vcVer = (Get-ChildItem "$vsPath\VC\Tools\MSVC" -Directory | Sort-Object Name -Descending | Select-Object -First 1).Name
$cl = "$vsPath\VC\Tools\MSVC\$vcVer\bin\Hostx64\x64\cl.exe"
$link = "$vsPath\VC\Tools\MSVC\$vcVer\bin\Hostx64\x64\link.exe"
$inf2cat = "$kitsRoot\bin\$wdkVer\x86\inf2cat.exe"
if (-not (Test-Path $inf2cat)) { $inf2cat = "$kitsRoot\bin\$wdkVer\x64\inf2cat.exe" }
$signtool = "$kitsRoot\bin\$wdkVer\x64\signtool.exe"

Write-Host "Using WDK $wdkVer and MSVC $vcVer" -ForegroundColor Cyan

# Compile driver.c -> driver.obj
& $cl /nologo /c /kernel /W4 /WX /wd4324 /O2 /Zi /GS /D_AMD64_ /DAMD64 /D_WIN64 /DWINNT=1 /DNTDDI_VERSION=0x0A00000C `
    /I"$kitsRoot\Include\$wdkVer\km" `
    /I"$kitsRoot\Include\$wdkVer\km\crt" `
    /I"$kitsRoot\Include\$wdkVer\shared" `
    /I"$kitsRoot\Include\wdf\kmdf\1.15" `
    /I"$vsPath\VC\Tools\MSVC\$vcVer\include" `
    /Fd"$outDir\vc140.pdb" `
    /Fo"$outDir\driver.obj" "$drvDir\driver.c"
if ($LASTEXITCODE -ne 0) { throw "cl.exe failed with exit code $LASTEXITCODE" }

# Link -> AirBridgeL2cap.sys
& $link /nologo /DRIVER:WDM /SUBSYSTEM:NATIVE,10.00 /MACHINE:X64 /INTEGRITYCHECK /NODEFAULTLIB `
    /ENTRY:FxDriverEntry /OUT:"$outDir\AirBridgeL2cap.sys" `
    "$outDir\driver.obj" `
    "$kitsRoot\Lib\$wdkVer\km\x64\ntoskrnl.lib" `
    "$kitsRoot\Lib\$wdkVer\km\x64\hal.lib" `
    "$kitsRoot\Lib\$wdkVer\km\x64\wmilib.lib" `
    "$kitsRoot\Lib\wdf\kmdf\x64\1.15\WdfDriverEntry.lib" `
    "$kitsRoot\Lib\wdf\kmdf\x64\1.15\WdfLdr.lib" `
    "$kitsRoot\Lib\$wdkVer\km\x64\BufferOverflowFastFailK.lib"
if ($LASTEXITCODE -ne 0) { throw "link.exe failed with exit code $LASTEXITCODE" }

Copy-Item "$drvDir\AirBridgeL2cap.inf" "$outDir\AirBridgeL2cap.inf" -Force

# Generate catalog
& $inf2cat /driver:"$outDir" /os:10_X64
if ($LASTEXITCODE -ne 0) { throw "inf2cat.exe failed with exit code $LASTEXITCODE" }

# Create/reuse local test-signing cert
$cert = Get-ChildItem Cert:\LocalMachine\My | Where-Object { $_.Subject -eq 'CN=AirBridge Test' } | Select-Object -First 1
if (-not $cert) {
    $cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=AirBridge Test' -CertStoreLocation Cert:\LocalMachine\My
    $cerFile = Join-Path $outDir 'AirBridgeTest.cer'
    Export-Certificate -Cert $cert -FilePath $cerFile | Out-Null
    Import-Certificate -FilePath $cerFile -CertStoreLocation Cert:\LocalMachine\Root | Out-Null
    Import-Certificate -FilePath $cerFile -CertStoreLocation Cert:\LocalMachine\TrustedPublisher | Out-Null
}

# Sign .sys and .cat
& $signtool sign /fd SHA256 /sm /s My /n "AirBridge Test" "$outDir\AirBridgeL2cap.sys"
if ($LASTEXITCODE -ne 0) { throw "signtool (.sys) failed with exit code $LASTEXITCODE" }
& $signtool sign /fd SHA256 /sm /s My /n "AirBridge Test" "$outDir\AirBridgeL2cap.cat"
if ($LASTEXITCODE -ne 0) { throw "signtool (.cat) failed with exit code $LASTEXITCODE" }

# Install driver package (replaces broken MagicAAP on the AAP Server PDO)
pnputil /add-driver "$outDir\AirBridgeL2cap.inf" /install
if ($LASTEXITCODE -ne 0) { throw "pnputil failed with exit code $LASTEXITCODE" }

Write-Host "AirBridgeL2cap installed! Verify with: Get-PnpDevice | Where-Object { `$_.FriendlyName -match 'AirBridge' }" -ForegroundColor Green
