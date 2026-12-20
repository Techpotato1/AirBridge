<#
.SYNOPSIS
Sets or reverts Windows BTHPORT local DID Profile record (004C:0000:0000 = Apple Inc.).
Requires Administrator PowerShell and a Bluetooth radio cycle or reboot.
#>
param(
    [switch]$Revert
)

$ErrorActionPreference = 'Stop'
$regPath = 'HKLM:\SYSTEM\CurrentControlSet\Services\BTHPORT\Parameters'

if ($Revert) {
    Remove-ItemProperty -Path $regPath -Name 'DIDVendorIDSource' -ErrorAction SilentlyContinue
    Remove-ItemProperty -Path $regPath -Name 'DIDVendorID' -ErrorAction SilentlyContinue
    Remove-ItemProperty -Path $regPath -Name 'DIDProductID' -ErrorAction SilentlyContinue
    Remove-ItemProperty -Path $regPath -Name 'DIDVersion' -ErrorAction SilentlyContinue
    Write-Host "Reverted BTHPORT local DID Profile record to Windows defaults." -ForegroundColor Yellow
} else {
    Set-ItemProperty -Path $regPath -Name 'DIDVendorIDSource' -Type DWord -Value 1
    Set-ItemProperty -Path $regPath -Name 'DIDVendorID' -Type DWord -Value 0x004C
    Set-ItemProperty -Path $regPath -Name 'DIDProductID' -Type DWord -Value 0x0000
    Set-ItemProperty -Path $regPath -Name 'DIDVersion' -Type DWord -Value 0x0000
    Write-Host "Set BTHPORT local DID = 004C:0000:0000 (Apple Inc., Source = Bluetooth SIG)." -ForegroundColor Green
}

Write-Host "Done. Cycle the Bluetooth radio (Disable/Enable-PnpDevice or toggle BT Off/On in Settings) or reboot; re-pair AirPods if cached." -ForegroundColor Cyan
