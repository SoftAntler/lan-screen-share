param(
    [string]$ExePath = "target\release\lan-screen-share.exe",
    [string]$CertSubject = "CN=SoftAntler Dev, O=SoftAntler",
    [string]$TimestampUrl = "http://timestamp.digicert.com"
)

$ErrorActionPreference = "Stop"

if (-not (Test-Path $ExePath)) {
    throw "Executable not found: $ExePath"
}

$signtool = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin" -Filter "signtool.exe" -Recurse -ErrorAction SilentlyContinue |
    Where-Object { $_.FullName -match '\\x64\\' } |
    Sort-Object FullName -Descending |
    Select-Object -First 1 -ExpandProperty FullName

if (-not $signtool) {
    throw "signtool.exe not found in Windows Kits 10."
}

$cert = Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert |
    Where-Object { $_.Subject -eq $CertSubject -and $_.NotAfter -gt (Get-Date) } |
    Sort-Object NotAfter -Descending |
    Select-Object -First 1

if (-not $cert) {
    $cert = New-SelfSignedCertificate `
        -Type CodeSigningCert `
        -Subject $CertSubject `
        -CertStoreLocation Cert:\CurrentUser\My `
        -KeyAlgorithm RSA `
        -KeyLength 3072 `
        -HashAlgorithm SHA256 `
        -NotAfter (Get-Date).AddYears(5)
}

& $signtool sign `
    /sha1 $cert.Thumbprint `
    /fd SHA256 `
    /tr $TimestampUrl `
    /td SHA256 `
    /d "LAN Screen Share" `
    /du "https://github.com/SoftAntler/lan-screen-share" `
    $ExePath

if ($LASTEXITCODE -ne 0) {
    throw "signtool failed with exit code $LASTEXITCODE"
}

New-Item -ItemType Directory -Path "dist" -Force | Out-Null
$cerPath = "dist\SoftAntler-Dev.cer"
Export-Certificate -Cert $cert -FilePath $cerPath -Force | Out-Null

$sig = Get-AuthenticodeSignature $ExePath
Write-Host "Signer: $($sig.SignerCertificate.Subject)"
Write-Host "Thumbprint: $($sig.SignerCertificate.Thumbprint)"
Write-Host "Status: $($sig.Status)"
Write-Host "Public cert exported to: $cerPath"
