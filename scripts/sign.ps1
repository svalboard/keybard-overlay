# Signs one file with Authenticode. Tauri's bundler calls this for the app, the installers
# and the NSIS plugins (bundle.windows.signCommand in tauri.conf.json).
#
# With no certificate configured it does nothing and says so, so unsigned builds still work.
# Configure one of:
#   Azure Trusted Signing:  KEYBARD_OVERLAY_SIGN_AZURE_METADATA = path to metadata.json
#                           KEYBARD_OVERLAY_SIGN_AZURE_DLIB     = path to Azure.CodeSigning.Dlib.dll
#                           (and the usual AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_CLIENT_SECRET)
#   A certificate file:     KEYBARD_OVERLAY_SIGN_PFX            = path to the .pfx
#                           KEYBARD_OVERLAY_SIGN_PFX_PASSWORD   = its password
#   A certificate in the Windows store, or on a token:
#                           KEYBARD_OVERLAY_SIGN_THUMBPRINT     = its SHA-1 thumbprint
# KEYBARD_OVERLAY_SIGN_TIMESTAMP overrides the timestamp server; "none" skips timestamping
# (only for throwaway test certificates: an untimestamped signature dies with its certificate).
param([Parameter(Mandatory = $true)][string]$File)
$ErrorActionPreference = 'Stop'

$azure = $env:KEYBARD_OVERLAY_SIGN_AZURE_METADATA
$pfx = $env:KEYBARD_OVERLAY_SIGN_PFX
$thumbprint = $env:KEYBARD_OVERLAY_SIGN_THUMBPRINT
if (-not ($azure -or $pfx -or $thumbprint)) {
    Write-Host "sign.ps1: no certificate configured; leaving $File unsigned"
    exit 0
}

$signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue |
    Sort-Object FullName | Select-Object -Last 1
if (-not $signtool) { throw 'signtool.exe not found: install the Windows SDK' }

$timestamp = $env:KEYBARD_OVERLAY_SIGN_TIMESTAMP
if (-not $timestamp) {
    $timestamp = if ($azure) { 'http://timestamp.acs.microsoft.com' } else { 'http://timestamp.digicert.com' }
}
$arguments = @('sign', '/fd', 'SHA256')
if ($timestamp -ne 'none') { $arguments += @('/tr', $timestamp, '/td', 'SHA256') }
if ($azure) {
    $arguments += @('/dlib', $env:KEYBARD_OVERLAY_SIGN_AZURE_DLIB, '/dmdf', $azure)
} elseif ($pfx) {
    $arguments += @('/f', $pfx, '/p', $env:KEYBARD_OVERLAY_SIGN_PFX_PASSWORD)
} else {
    $arguments += @('/sha1', $thumbprint)
}
& $signtool.FullName @arguments $File
if ($LASTEXITCODE -ne 0) { throw "signtool failed for $File" }
