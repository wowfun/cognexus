---
aliases:
  - cnx CLI
description: Subcommand arguments, global flags, environment variables, versioned JSON output envelope, exit codes, and latency tiers for the cnx CLI.
categories:
  - "[[Contract]]"
---
`cnx` provides the native cross-platform command-line interface for [[CogNexus]], adhering to the invariants in [[Architecture]].

## 1. Global Flags, Obsidian CLI Alignment, Environment Variables, JSON Envelope, and Exit Codes

Global flags (accepted anywhere before `--`, including in `cnx <target...>` shorthand):
- `--vault <dir|name>` / `vault=<dir|name>`: Override target vault by directory path or registered Obsidian vault name/ID.
- `--json` / `format=json` / `--pretty`: Emit structured versioned JSON (compact single-line by default; formatted when `--pretty` is added).
- `--sync` / `--no-sync`: Force or skip incremental synchronization before executing a read or diagnostic command.
- `-v` / `--verbose`: Display internal snapshot generation metadata or verbose vault/link details (`NO_COLOR` disables ANSI styling).

For commands functionally equivalent to official Obsidian CLI, `cnx` generalizes to arbitrary Markdown files (ordinary notes without frontmatter as well as concept cards) and accepts Obsidian-style `key=value` parameters (`vault=`, `file=`, `path=`, `folder=`, `query=`, `name=`, `content=`, `info=`, `limit=`, `depth=`, `format=json`) and bare modifiers (`total`, `counts`, `verbose`, `overwrite`, `open`, `inline`) alongside standard GNU `--flag` syntax and unified short option aliases (`-N` for `--name`, `-A` for `--alias`, `-p` for `--path`, `-D` for `--description`, `-C` for `--category`).

Environment variables:
- `CNX_VAULT`: Override vault root (path or Obsidian vault name) when `--vault` is omitted.
- `CNX_OBSIDIAN_CONFIG`: Override path to Obsidian's `obsidian.json` vault registry (set empty `""` to disable Obsidian registry discovery).
- `CNX_CACHE_DIR`: Override base directory for per-vault SQLite WAL caches (`<CNX_CACHE_DIR>/<vault_id>/`, taking precedence over `XDG_CACHE_HOME`; non-empty values must be absolute paths or fail with `invalid_cache_dir`).
- `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME`: Standard XDG Base Directory v0.8 roots across all platforms using subdirectory `cognexus` (`float.json` under `XDG_CONFIG_HOME/cognexus`, `state.toml` under `XDG_STATE_HOME/cognexus`, and `<vault_id>/` caches under `XDG_CACHE_HOME/cognexus`). Empty or relative `XDG_*` values are ignored in favor of `<home>/.config/cognexus`, `<home>/.local/state/cognexus`, and `<home>/.cache/cognexus` (`%USERPROFILE%\.config\cognexus`, `%USERPROFILE%\.local\state\cognexus`, and `%USERPROFILE%\.cache\cognexus` on Windows), where `<home>` resolves from the first absolute path in `HOME` then `USERPROFILE` on Unix (`USERPROFILE` then `HOME` on Windows), failing closed with `home_dir_unavailable` if neither an absolute override nor `<home>` is available.
- `CNX_OBSIDIAN_BIN`: Override path to the desktop `Obsidian.com` / `obsidian` CLI executable.
- `CNX_CLI_PATH`: Override path to `cnx.exe` used by the Windows PowerToys Command Palette extension (`cnx-cmdpal`).

With `--json`, every snapshot-backed command emits a versioned envelope carrying `meta` (`cnx config --json`, `cnx active --json`, `cnx vaults --json`, `cnx ob --json`, non-blocking `cnx cap --json` / `cnx append --json`, and error envelopes omit `meta` when no index snapshot read occurred):

```json
{
  "schema_version": 1,
  "ok": true,
  "meta": {
    "host_os": "linux",
    "vault_id": "0123456789abcdef",
    "index_generation": 1,
    "committed_at_ms": 1765980000000
  },
  "data": {}
}
```

Exit codes:
- `0`: Query, preview, write, sync, desktop launch, or diagnostic check succeeded cleanly (including non-fatal warnings in `cnx doctor`).
- `1`: Operational, configuration, or invocation error (`JsonErrorEnvelope` with `ok: false` and `error_code` when `--json` is set), or non-success desktop bridge state in `cnx open` / `cnx ob` (`ok: true` with structured `data.state` such as `not_installed`, `cli_disabled`, `exec_failed`, or `timeout_outcome_unknown`).
- `2`: Actionable diagnostic error or ambiguity outcome (`cnx doctor` found hard errors, or a note lookup in `cnx get`, `cnx read`, `cnx file`, `cnx open`, `cnx links`/`rel`, `cnx backlinks`, or `cnx search --category` matched multiple ambiguous candidate files).

## 2. Read, File Inspection, and Diagnostic Commands (M1a)

- `cnx init [path | -p/--path <dir>] [--visibility private|public] [--index-root <dir>] [--write-root <dir>] [--force] [--active]`: Initializes the current directory (or target directory) as a CogNexus vault by creating `.agents/config/cognexus/config.toml` (auto-detecting `.github/jekyll-obsidian.yml` when present unless `website.cognexus: false`), refusing to overwrite an existing `.agents/config/cognexus/config.toml` or `.cnx.toml` unless `--force` is passed, and running an initial sync unless `--no-sync` is set.
- `cnx active [<path|name> | --clear]` shows, switches, or clears the default vault used outside a vault workspace. It accepts directory paths or registered Obsidian vault names. The Float selector updates the same default. Float reads this selection first and falls back to normal discovery if no usable selection exists.
- `cnx vault [info=name|path|files|size|vault_id|visibility|cache]` and `cnx vaults [verbose] [total]`: Inspect active vault summary (TSV or JSON) or list registered Obsidian and configured CogNexus vaults without requiring a local vault directory.
- `cnx files [folder=<dir>] [total]`, `cnx file <target>|file=<name>|-p/--path <p>`, and `cnx read <target>|file=<name>|-p/--path <p>`: List indexed Markdown files, inspect single-file metadata/link counts, or output raw Markdown text verbatim (matching `obsidian files`, `obsidian file`, and `obsidian read`).
- `cnx get <target...>|file=<name>|-p/--path <p> [--full] [--limit <n>]` (and shorthand `cnx <target...>`, default `--limit 20`, clamped to `1..=500`): Returns [[Concept Neighborhood]] / note card plus mention passages when resolved, exits `2` on ambiguous multi-note collisions, or falls back to literal corpus concordance when unmatched.
- `cnx search <query>|query=<q> [-p/--path <dir>] [-C/--category <cat>] [--segments] [--limit <n>|limit=<n>]` (default `--limit 20`, clamped to `1..=500`): Note title/alias bucket ranking and trigram-BM25 segment concordance (`p95 < 20ms` warm native target; `p95 < 80ms` for 1–2 char ASCII substring fallback).
- `cnx links [target|file=<n>|-p/--path <p>] [--depth 1|2|depth=<n>] [total] [--display-graph] [--max-nodes <n>] [--max-edges <n>] [--max-bytes <n>]` (alias `cnx rel`) and `cnx backlinks <target>|file=<n>|-p/--path <p> [counts] [total]`: Outputs `RelationReportV1` preserving direction, origin (`body_link`, `body_embed`, `frontmatter_category`), UTF-8 byte spans, and resolution status, projects a budget-pruned `DisplayGraphPayload`, or lists incoming backlinks cleanly.
- `cnx link [path|-p/--path <p>]` (alias `cnx autolink`): Previews [[Auto Link]] `PatchProposal` entries carrying `source_blake3` and raw UTF-8 byte ranges without modifying files.
- `cnx unresolved [--limit <n>|limit=<n>] [total] [counts] [verbose]` and `cnx orphans [total]`: Lists `Missing` [[Unresolved Term]] targets ordered by inbound reference count (ignoring `OutOfScope` shadow notes and `Attachment` media embeds) or indexed files with zero incoming links.
- `cnx doctor`: Runs an incremental sync by default (pass `--no-sync` to inspect the existing snapshot) and reports `Ambiguous` collisions, `BrokenFragment` anchors, orphan concepts, malformed frontmatter (`categories` wikilinks, non-boolean `corpus_only`), and vault manifest (`.agents/config/cognexus/config.toml` or `.cnx.toml`) vs publish config mismatches.
- `cnx sync [--rebuild] [--verify-hash]`: Runs serialized incremental or full snapshot synchronization and sweeps orphaned `.cnx-*.tmp` files.
- `cnx config`: Prints the full resolved vault profile, `vault_id`, scope roots, optional `write_owner`, exclude patterns, and per-OS SQLite WAL cache directory and storage size.

## 3. Controlled Writes and Desktop Bridge (M1b)

- `cnx create|new <title_or_path>|-N/--name <n>|-p/--path <p> [--body <b>|content=<c>] [-A/--alias <a>] [-D/--description <d>] [-C/--category <c>] [--raw] [overwrite] [open] [--allow-public-write]`: Creates an ordinary Markdown note (zero frontmatter when metadata flags are omitted) or concept note inside `write_roots` with double-quoted `categories` wikilinks while rejecting illegal filename characters, Windows reserved device stems, and unflagged collisions. Content decodes common escape sequences (`\n`, `\r`, `\t`, `\\`, `\"`, `\'`, `\uXXXX`, `\u{...}`) unless `--raw` is passed.
- `cnx append file=<n>|-p/--path <p> content=<c> [inline] [--raw] [--allow-public-write] [--allow-foreign-fs-write]`: Appends verbatim Markdown text (decoding `\n`, `\r`, `\t`, `\\`, `\"`, `\'`, `\uXXXX`, `\u{...}` unless `--raw` is set) to an existing or newly created note inside `write_roots` and refreshes the index incrementally.
- `cnx cap <text>|content=<c> [--file|-p/--path <rel_path>] [--raw] [--allow-public-write] [--allow-foreign-fs-write]`: Routes to the active local private vault (or to the private `cnx active` vault when invoked from outside a vault or inside a public repo), resolves today's daily note from `.obsidian/daily-notes.json` (defaulting to `Daily/<YYYY>/<YYYY-MM-DD>.md` when unconfigured, initializing new daily notes from the configured Obsidian template or built-in `created` / `Daily` frontmatter template), decodes common escape sequences (`\n`, `\r`, `\t`, `\\`, `\"`, `\'`, `\uXXXX`, `\u{...}` unless `--raw` is set), appends the text directly on a new line, and opportunistically drains `<cache_dir>/dirty_paths.log`.
- `cnx link [<path>|-p/--path <p> | --all] --apply [--expect-blake3 <hex>] [--allow-public-write]`: Requires an explicit `<path>` or `--all` scope guard and applies idempotent `PatchProposal` batches via atomic sibling `.tmp` + `fsync` + `rename` writes with pre-sync `source_blake3` CAS and round-trip unique resolution assertions.
- `cnx open <target>|file=<n>|-p/--path <p> [--no-uri-fallback] [--dry-run-uri]` and `cnx ob [--timeout-ms <n>] <args...>` use the [[Obsidian CLI Bridge]]. Vault-bound commands put `vault=<name>` first. For ambiguous names, `cnx open` uses the registered ID. It reports `obsidian_vault_not_registered` when the folder is known to be unregistered. Only idempotent opens can fall back to a URI when the CLI is absent, disabled or fails. A timeout never triggers a retry.
