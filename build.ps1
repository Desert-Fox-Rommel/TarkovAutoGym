param(
    [switch]$Offline,
    [switch]$SkipChecks
)

$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

# --locked makes the build use the committed Cargo.lock exactly.
$lockFlags = @("--locked")
if ($Offline) { $lockFlags += "--offline" }

if (-not $SkipChecks) {
    & cargo fmt --check
    if ($LASTEXITCODE -ne 0) {
        throw "cargo fmt --check failed; run 'cargo fmt' first"
    }

    & cargo test @lockFlags
    if ($LASTEXITCODE -ne 0) {
        throw "cargo test failed with exit code $LASTEXITCODE"
    }
}

& cargo build --release @lockFlags
if ($LASTEXITCODE -ne 0) {
    throw "cargo build failed with exit code $LASTEXITCODE"
}

New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item "target\release\tarkov-gym-auto.exe" "dist\TarkovGymAuto.exe" -Force

$hash = (Get-FileHash "dist\TarkovGymAuto.exe" -Algorithm SHA256).Hash.ToLowerInvariant()
"$hash  TarkovGymAuto.exe" | Set-Content -Path "dist\SHA256SUMS.txt" -Encoding ascii

Write-Host "Built dist\TarkovGymAuto.exe"
Write-Host "SHA256 $hash (written to dist\SHA256SUMS.txt)"
