# CogNexus (`cnx`)

English | [简体中文](README.zh-CN.md)

Local-first knowledge infrastructure for concepts, cognition, and terminology, connecting plain-text Obsidian vaults, millisecond CLI and floating lookup, Windows Command Palette quick capture, and static GitHub Pages concept atlases.

## Self-Hosted Knowledge Base & Specifications

The project documents its scope, core concepts, and engineering contracts in plain-text Obsidian notes under [`docs/`](docs/). The vault configuration lives in [`.agents/config/cognexus/config.toml`](.agents/config/cognexus/config.toml) (or `.cnx.toml` at a vault root).

- [`docs/CogNexus.md`](docs/CogNexus.md) covers the product, workflows, and MVP scope.
- [`docs/Core Concept.md`](docs/Core%20Concept.md) links to the notes on storage, lookup, and linking.
- [`docs/Architecture.md`](docs/Architecture.md) defines scope boundaries, path identity, Unicode byte mapping, SQLite WAL snapshots, and atomic CAS writes.
- [`docs/CLI Contract.md`](docs/CLI%20Contract.md) specifies command-line arguments, the JSON envelope, exit codes, and latency tiers.

## Repository Layout

- [`crates/cnx-core`](crates/cnx-core): Indexing engine, CommonMark + OFM scanner, Aho-Corasick boundary lexicon + trigram FTS5 concordance, deterministic autolinker, graph budget pruner, atomic CAS writer, and 6-state Obsidian IPC bridge
- [`crates/cnx-cli`](crates/cnx-cli): `cnx` command-line interface aligned with Obsidian CLI conventions (`init`, `active`, `vault`, `vaults`, `files`, `file`, `read`, `get`, `search`, `links`/`rel`, `backlinks`, `link`/`autolink`, `create`/`new`, `append`, `cap`, `open`, `ob`, `unresolved`, `orphans`, `doctor`, `sync`, `config`)
- [`apps/cnx-float`](apps/cnx-float): Tauri v2 floating quick switcher, instant fuzzy note lookup, note creation, daily quick capture, and customizable shortcut settings powered by `pretty-aui`
- [`extensions/cnx-cmdpal`](extensions/cnx-cmdpal): Windows PowerToys Command Palette (`Microsoft.CommandPalette.Extensions`) out-of-process WinRT/COM provider & MSIX package
- [`.github/jekyll-obsidian.yml`](.github/jekyll-obsidian.yml): Static GitHub Pages publication config using the upstream `jekyll-obsidian` `kb` theme
- [`fixtures/conformance`](fixtures/conformance): Cross-engine conformance vectors shared between Rust (`cnx-core`) and Ruby (`jekyll-obsidian`)

## Quick Start

### Install from source

Install Rust 1.88+ with Cargo and a native C/C++ toolchain (MSVC on Windows). The floating window also needs Node.js 22+, pnpm 12+, and the following platform dependencies.

- On **Windows**, make sure WebView2 Runtime is installed.
- On **Ubuntu, Debian, or WSLg**, install the Tauri development libraries.

  ```bash
  sudo apt-get update && sudo apt-get install -y libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev
  ```

Run the script from the repository root. By default it installs both `cnx` and `cnx-float`, including the embedded frontend.

| Shell | Install both | CLI only | Float only |
| --- | --- | --- | --- |
| Bash (Linux, WSL, Windows Git Bash) | `bash scripts/install.sh` | `bash scripts/install.sh cli` | `bash scripts/install.sh float` |
| Windows PowerShell | `.\scripts\install.ps1` | `.\scripts\install.ps1 cli` | `.\scripts\install.ps1 float` |

If PowerShell blocks local scripts, run `powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File .\scripts\install.ps1` for this invocation.

Make sure Cargo's binary directory is on `PATH`. Git Bash and PowerShell install Windows executables in `%USERPROFILE%\.cargo\bin` by default. WSL installs Linux binaries in `~/.cargo/bin` for fast startup even with vaults under `/mnt/<drive>`. When switching between Windows and WSL in one checkout, pnpm may recreate `apps/cnx-float/node_modules`.

### CLI (`cnx`)

```bash
# Initialize the current folder as a CogNexus vault, or switch the default active vault:
cnx init
cnx active my-notes

cnx vaults
cnx vault
cnx sync
cnx files
cnx read file="Auto Link"
cnx "Auto Link"
cnx search query="example sentences" limit=5
cnx link -p "docs/Synthetic Clippings.md"
# Create or append to notes inside a private vault (or pass `vault=<name>` / `--vault <dir>`):
cnx vault=my-notes create -N "Meeting Notes" content="# Agenda\n- Review milestones"
cnx vault=my-notes append file="Meeting Notes" content="- Follow up next week"
# From outside a vault or inside a public repository vault, `cnx cap` routes to the private vault
# selected with `cnx active <vault>` (or pass `--vault <private-vault>`):
cnx --vault /path/to/private-vault cap "Capture a thought into today's daily note"
cnx doctor
```

### Desktop Floating App (`cnx-float`)

`cnx-float` is a Tauri v2 desktop floating quick switcher for instant fuzzy note lookup, note creation, daily quick capture, and customizable global/local shortcuts, with all frontend assets embedded into the native binary.

Creating a note hides Float without launching Obsidian. To open a note in Obsidian, select it in the search results and press Enter.

The selector to the left of search shows the active vault. Choosing another vault updates the shared `cnx active` default on this system. To add a folder, choose **Manage vaults…** and open it as a vault in Obsidian. The list refreshes when you return to Float.

Use the folder button beside the vault to choose where new notes go. Each time you open it, Float lists the current vault’s allowed folders, including empty ones. Type to filter paths, then use the arrow keys and Enter to select one. Click × beside the path or switch vaults to restore the default. Explicit paths typed into the main search box take precedence. Search and daily capture keep their usual scope.

Hover over a result to read its frontmatter as read-only property rows above the opening text. Click a wiki link to open the target or scroll inside the preview to read long lists. Float reads complete headers within the first 64 KiB and falls back to the indexed description and text for changed files until you refresh the vault index in Settings.

To the right of the search input, choose an online search source (built-in **Google** and English **Wikipedia**, plus custom `%s` URL templates configured in Settings) and click the search button to open the query in your local browser (preferring Google Chrome when installed). The Settings button sits in the bottom-left corner alongside the shortcut hints.

Right-click a result or press **Shift+F10** to rename, move or delete it. Choose an existing folder for a move. Confirming deletion moves the file to the vault’s `.trash` folder. These actions preserve file contents and leave links in other notes unchanged.

When creating a note, you can fill in **Aliases**, **Description**, and **Categories** below search. Separate multiple aliases or categories with commas. Category suggestions prioritize frequent categories in the current vault and also match note titles. Click a suggestion or use the arrow keys and Enter. Categories are saved as `[[wikilinks]]`. Empty fields are omitted.

```bash
# Show Float and return to the shell immediately (cnx-float.exe also works in Git Bash)
cnx-float

# Wait for Float to exit when debugging
cnx-float --foreground
```

On Windows, Float stays off the taskbar whether visible or hidden. Click **×** in the upper right to hide the window and keep your search. Reopen it with the global shortcut (default `Alt+Space`) or the system tray icon.

Installed builds run in the background by default. You can omit the trailing `&`. Running the command again brings the existing window forward. Choose **Quit** from the tray menu to exit. Debug builds run in the foreground by default and accept `--background` to detach.

## Verification

```bash
# Core engine & CLI
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --release --locked -p cnx-cli
cargo run --release --locked -p cnx-core --example bench_1000

# Run the same fixtures against a local Jekyll Obsidian checkout with its bundle installed
BUNDLE_GEMFILE=.references/jekyll-obsidian/website/Gemfile bundle exec ruby fixtures/conformance/jekyll_obsidian_test.rb

# Tauri v2 floating quick switcher (apps/cnx-float)
pnpm --dir apps/cnx-float build
pnpm --dir apps/cnx-float test
cargo test --manifest-path apps/cnx-float/src-tauri/Cargo.toml --locked

# Windows PowerToys Command Palette (.NET 9 SDK)
dotnet test extensions/cnx-cmdpal/CnxCmdPal.Tests/CnxCmdPal.Tests.csproj -c Release -p:Platform=x64 -p:GenerateAppxPackageOnBuild=false
pwsh ./extensions/cnx-cmdpal/scripts/build-msix.ps1 -Platform x64 -Configuration Release
```

Float renders previews directly in the DOM. The optional `cnx-core` feature `html-renderer` is covered by workspace tests.

CI runs the benchmark as a smoke test. Set `CNX_STRICT_BENCH=1` on dedicated hardware to enforce the p95 latency thresholds.

## License

MIT
