param(
    [Parameter(Mandatory)]
    [string]$PackagePath,
    [Parameter(Mandatory)]
    [ValidateSet('win-x64', 'win-arm64')]
    [string]$Rid
)

$ErrorActionPreference = 'Stop'
$package = (Resolve-Path -LiteralPath $PackagePath).ProviderPath
$statusPath = Join-Path $package 'SIGNING-STATUS.json'
if ([string]::IsNullOrWhiteSpace($env:WINDOWS_SIGNING_CERTIFICATE_BASE64)) {
    '{"platform":"windows","status":"unsigned","reason":"signing certificate not configured"}' |
        Set-Content -LiteralPath $statusPath -Encoding utf8NoBOM
    Write-Warning 'Windows signing credentials are not configured. The archive is unsigned.'
    exit 0
}
if ([string]::IsNullOrWhiteSpace($env:WINDOWS_SIGNING_CERTIFICATE_PASSWORD)) {
    throw 'Certificate password is required when a Windows certificate is configured.'
}

$sdkBin = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
$architectures = if ($Rid -eq 'win-arm64') { 'arm64', 'x64' } else { 'x64' }
$signtool = $null
foreach ($architecture in $architectures) {
    $signtool = Get-ChildItem -Path (Join-Path $sdkBin "*/$architecture/signtool.exe") -File -ErrorAction SilentlyContinue |
        Sort-Object FullName -Descending | Select-Object -First 1
    if ($null -ne $signtool) {
        break
    }
}
if ($null -eq $signtool) {
    throw 'signtool.exe was not found.'
}

$certificate = Join-Path $env:RUNNER_TEMP ("docredock-signing-{0}.pfx" -f [guid]::NewGuid().ToString('N'))
try {
    [IO.File]::WriteAllBytes($certificate, [Convert]::FromBase64String($env:WINDOWS_SIGNING_CERTIFICATE_BASE64))
    foreach ($name in @('DocRedock.exe', 'DocRedock.Cli.exe')) {
        $executable = Join-Path $package $name
        & $signtool.FullName sign /fd SHA256 /td SHA256 /tr 'http://timestamp.digicert.com' /f $certificate /p $env:WINDOWS_SIGNING_CERTIFICATE_PASSWORD $executable
        if ($LASTEXITCODE -ne 0) {
            throw "Signing failed for $name."
        }
        & $signtool.FullName verify /pa $executable
        if ($LASTEXITCODE -ne 0) {
            throw "Signature verification failed for $name."
        }
    }
} finally {
    if (Test-Path -LiteralPath $certificate) {
        Remove-Item -LiteralPath $certificate -Force
    }
}

'{"platform":"windows","status":"signed","verification":"signtool /pa"}' |
    Set-Content -LiteralPath $statusPath -Encoding utf8NoBOM
