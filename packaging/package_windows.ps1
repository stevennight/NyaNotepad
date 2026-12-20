param(
    [Parameter(Mandatory = $true)]
    [string]$Version,

    [Parameter(Mandatory = $true)]
    [string]$BinaryPath,

    [string]$OutDir = "dist"
)

$ErrorActionPreference = "Stop"

if (-not (Test-Path $BinaryPath)) {
    throw "Binary not found: $BinaryPath"
}

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

# Derive Windows 4-part numeric VIProductVersion (MAJOR.MINOR.PATCH.0)
$numericPart = ($Version -split '-')[0]
$parts = $numericPart -split '\.'
while ($parts.Count -lt 3) { $parts += '0' }
$viVersion = "{0}.{1}.{2}.0" -f $parts[0], $parts[1], $parts[2]

$stage = Join-Path ([System.IO.Path]::GetTempPath()) ("nyanotepad-win-stage-" + [System.Guid]::NewGuid().ToString("N"))
$appStage = Join-Path $stage "NyaNotepad"
New-Item -ItemType Directory -Force -Path $appStage | Out-Null

try {
    Copy-Item $BinaryPath (Join-Path $appStage "nyanotepad.exe") -Force
    if (Test-Path "README.md") {
        Copy-Item "README.md" (Join-Path $appStage "README.md") -Force
    }

    # 1. Portable ZIP
    $zipPath = Join-Path $OutDir "NyaNotepad_${Version}_windows_x64.zip"
    if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
    Compress-Archive -Path (Join-Path $appStage "*") -DestinationPath $zipPath -Force

    # 2. NSIS Installer (-setup.exe)
    $makensis = Get-Command makensis -ErrorAction SilentlyContinue
    if (-not $makensis) {
        $candidates = @(
            "C:\Program Files (x86)\NSIS\makensis.exe",
            "C:\Program Files\NSIS\makensis.exe"
        )
        foreach ($c in $candidates) {
            if (Test-Path $c) {
                $makensis = Get-Item $c
                break
            }
        }
    }
    if (-not $makensis) {
        throw "makensis.exe was not found. Install NSIS (e.g. choco install nsis -y) and retry."
    }

    $setupOut = (Resolve-Path $OutDir).Path + "\NyaNotepad_${Version}_x64-setup.exe"
    if (Test-Path $setupOut) { Remove-Item $setupOut -Force }

    & $makensis.FullName `
        "/DVERSION=$Version" `
        "/DVI_VERSION=$viVersion" `
        "/DSOURCE_DIR=$appStage" `
        "/DOUTFILE=$setupOut" `
        "packaging\windows\NyaNotepad.nsi"
    if ($LASTEXITCODE -ne 0) {
        throw "makensis failed with exit code $LASTEXITCODE"
    }

    Get-ChildItem $OutDir | Format-Table Name, Length -AutoSize
} finally {
    if (Test-Path $stage) {
        Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
    }
}
