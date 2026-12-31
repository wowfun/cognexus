[CmdletBinding()]
param(
    [ValidateSet("all", "cli", "float")]
    [string]$Target = "all"
)

$ErrorActionPreference = "Stop"

function Get-InstallTool([string]$Name) {
    # Select the native executable or .cmd shim even when a .ps1 shim is present.
    $cmd = Get-Command -Name $Name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $cmd) {
        throw "Missing required tool: $Name. Install it and make sure it is on PATH."
    }
    $cmd.Source
}

function Invoke-InstallStep([string]$Tool, [string[]]$Arguments) {
    & $Tool @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Tool $Arguments failed with exit code $LASTEXITCODE."
    }
}

Push-Location -LiteralPath (Split-Path -Parent $PSScriptRoot)
try {
    $cargo = Get-InstallTool "cargo"
    if ($Target -ne "cli") {
        $null = Get-InstallTool "node"
        $pnpm = Get-InstallTool "pnpm"
        if (Get-Process -Name "cnx-float" -ErrorAction SilentlyContinue) {
            throw "cnx-float.exe is currently running. Quit CogNexus Float from the system tray before updating."
        }
    }

    if ($Target -ne "float") {
        Invoke-InstallStep $cargo @("install", "--path", "crates/cnx-cli", "--locked", "--force")
    }

    if ($Target -ne "cli") {
        Push-Location -LiteralPath "apps/cnx-float"
        try {
            Invoke-InstallStep $pnpm @("install", "--frozen-lockfile")
            Invoke-InstallStep $pnpm @("run", "build")
        } finally {
            Pop-Location
        }
        Invoke-InstallStep $cargo @("install", "--path", "apps/cnx-float/src-tauri", "--locked", "--force")
    }
} finally {
    Pop-Location
}
