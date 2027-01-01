# CogNexus for Windows PowerToys Command Palette (`CnxCmdPal`)

Out-of-process WinRT/COM Command Palette (`Microsoft.CommandPalette.Extensions`) provider for **CogNexus**.

## Architecture

- **Shared Native Windows Index & Locks**: Invokes native Windows `cnx.exe --json` (`CNX_CLI_PATH`, `PATH`, or `%USERPROFILE%\.cargo\bin\cnx.exe`), sharing the local XDG SQLite WAL cache (`%USERPROFILE%\.cache\cognexus\<vault_id>\` by default; see [`docs/CLI Contract.md`](../../docs/CLI%20Contract.md)), file locks, and atomic sibling `.tmp` writes with `cnx.exe` and `cnx-float.exe`.
- **Vault Configuration**: Set `CNX_VAULT` in your Windows user environment, run `cnx active <vault>`, or open a vault in Obsidian.
- **Trim-Safe JSON Serialization**: Uses `CnxJsonContext` (`System.Text.Json` source generator) so `PublishTrimmed=true` MSIX builds compile with zero reflection serialization warnings.
- **Responsive Async Lookup & Double-Submit Protection**:
  - `CnxSearchPage` (`DynamicListPage`): Coalesces rapid keystrokes behind a trailing debounce window, cancels superseded in-flight lookups with a 5-second timeout (`Process.Kill(entireProcessTree: true)` before handle disposal), and validates `cnx.exe --json` `schema_version`.
  - `CnxConceptDetailPage` (`ContentPage`): Renders the indexed definition summary immediately and loads full Markdown asynchronously via `RaiseItemsChanged`, surfacing ambiguity, concordance fallback, or errors explicitly without retry loops.
  - `CnxCapturePage` shows progress while the CLI appends the capture in the background. It ignores duplicate submissions, reports pending index updates or warnings, and restores the draft and target after a failure. Public writes require fresh consent on every attempt.

## Building & Registering on Windows

Prerequisites:
- Windows 10 (`10.0.19041.0+`) or Windows 11
- .NET 9 SDK (`net9.0-windows10.0.26100.0`)
- Native Windows `cnx.exe` installed on `PATH` (or pointed to by `CNX_CLI_PATH`)

```powershell
dotnet test CnxCmdPal.Tests/CnxCmdPal.Tests.csproj -c Release -p:Platform=x64 -p:GenerateAppxPackageOnBuild=false
pwsh ./scripts/build-msix.ps1 -Platform x64 -Configuration Release
```

Install the generated `.msix` package (signing with a local developer certificate if sideloading) and reload extensions in PowerToys Command Palette.
