param(
    [ValidateSet("x64", "ARM64")]
    [string]$Platform = "x64",
    [ValidateSet("Debug", "Release")]
    [string]$Configuration = "Release"
)

$ErrorActionPreference = "Stop"
$ProjectDir = Split-Path -Parent $PSScriptRoot
$ProjectFile = Join-Path $ProjectDir "CnxCmdPal\CnxCmdPal.csproj"
$PackageDir = Join-Path $ProjectDir "CnxCmdPal\bin\$Platform\$Configuration\AppPackages"
$BuildStartedUtc = (Get-Date).ToUniversalTime().AddSeconds(-2)

Write-Host "Publishing CogNexus Command Palette Extension ($Configuration | $Platform)..."
dotnet publish $ProjectFile -c $Configuration -p:Platform=$Platform -p:GenerateAppxPackageOnBuild=true "-p:AppxPackageDir=$PackageDir\"
if ($LASTEXITCODE -ne 0) {
    Write-Error "dotnet publish failed with exit code $LASTEXITCODE."
    exit $LASTEXITCODE
}

$MsixArtifacts = @(
    Get-ChildItem -LiteralPath $PackageDir -Filter "CnxCmdPal_*_$Platform*.msix" -File -Recurse |
        Where-Object { $_.LastWriteTimeUtc -ge $BuildStartedUtc }
)

if ($MsixArtifacts.Count -eq 0) {
    Write-Error "dotnet publish exited 0, but no freshly built $Configuration/$Platform .msix package was emitted under $PackageDir."
    exit 1
}

foreach ($pkg in $MsixArtifacts) {
    Write-Host "Produced MSIX: $($pkg.FullName)"
}
