---
aliases:
  - Boundary Contracts
description: Cross-component invariants covering scope isolation, vault-root path identity, normalized byte mapping, WAL snapshot sync, and atomic writes.
categories:
  - "[[Contract]]"
---
This specification defines how [[CogNexus]] components share vaults, resolve links, map text offsets, and coordinate reads and writes. See [[CLI Contract]] for command arguments and output schemas.

## 1. Profile Discovery, `vault_id`, and Three-Scope Isolation

- **Discovery precedence**: `--vault <path|name>` (or `vault=<path|name>`) / `CNX_VAULT` > nearest ancestor `.agents/config/cognexus/config.toml` (created by `cnx init`) or `.cnx.toml` (symlinked manifests are rejected) > active default vault switched via `cnx active` (`state.toml`) > active/registered Obsidian vault from `obsidian.json` (translating Windows drive paths to WSL mounts automatically; `CNX_OBSIDIAN_CONFIG=""` disables registry fallback). Vault manifests reject unknown keys (`deny_unknown_fields`) to fail closed on scope/visibility typos while global `state.toml` ignores unknown future keys. For `cnx cap`, a local private vault is used directly while public repository vaults automatically reroute to the `cnx active` vault when it is private (and public vaults always enforce `--allow-public-write` regardless of discovery source).
- **Cross-OS `vault_id`**: `path_bridge` strips Windows `\\?\` verbatim prefixes while preserving UNC shares (`win-unc://server/share/...`), normalizes Windows drive paths and WSL `/mnt/<drive>/` mounts into `win-drive://<drive>/...` (`linux-fs:///...` on native ext4), and hashes `"cnx-vault-v1:" + key` with `blake3` (first 16 hex chars) without altering on-disk NFD/NFC byte sequences.
- **Three scopes**: `index_roots` restricts readable subtrees and rejects escaping symlinks (recording `scope_warnings`); path-separator-aware `corpus_only_globs` and per-note `corpus_only: true` frontmatter contribute corpus segments without entering the concept lexicon; `write_roots` (plus protected control-directory blocking) and `visibility = "public"` block writes unless `--allow-public-write` is supplied and cross-check against `.github/jekyll-obsidian.yml` unless `website.cognexus: false` decouples site publication from the vault manifest. Frontmatter `categories` accepts both quoted `[[wikilink]]` relations and plain category names (which group notes and match unique concept titles without creating graph edges).

## 2. Vault-Root Path Namespace and Link Resolution

- **Vault-root-relative identity**: `canonical_rel_path` is always relative to `vault_root` (renames equal delete + create). Non-ignored `.md` files outside `index_roots` populate `shadow_basenames`.
- **Resolution states**: Explicit `/`-containing paths never fall back to basename matching (`Missing` when unmatched); bare names colliding across indexed notes or `shadow_basenames` resolve to `Ambiguous`; bare links matching a single out-of-scope shadow note resolve to `OutOfScope`; embeds or links targeting recognized non-Markdown media/document extensions (`pdf`, `png`, `svg`, `mp3`, `mp4`, `canvas`, `base`, `excalidraw`, etc.) resolve to `Attachment`; missing `#Heading` / `#^block-id` fragments yield `BrokenFragment`; only `Missing` enters [[Unresolved Term]].
- **Writeback dialect**: Unique whole-vault basenames emit `[[Term]]` or `[[Term|Surface]]`; otherwise writeback emits vault-root-relative `[[docs/a/Term|Surface]]`.

## 3. `(folded_text, byte_map)` Offset Mapping and Three Query Contracts

- [[Segment Index]] applies NFC + fullwidth ASCII halfwidth folding + multi-character Unicode case-folding (`ß -> ss`, `Ǆ -> dž`, `և -> եւ`, plus `to_lowercase()`) per grapheme cluster (with a fast identity-offset path for halfwidth ASCII + CRLF notes and leading UTF-8 BOM tolerance), producing `fold_to_raw_byte` so every hit slices back to exact raw on-disk UTF-8 bytes.
- Corpus concordance (bounded trigram-BM25 recall + exact literal range verification), concept mentions (overlapping Aho-Corasick boundary scan retained with segment snippets), and [[Auto Link]] proposals (index-backed document-wide idempotent first-mention selection seeded with existing body links) remain strictly separate.

## 4. SQLite WAL Snapshots and Atomic CAS Writes

- Per-OS disposable local caches live under `$XDG_CACHE_HOME/cnx/<vault_id>/` (`~/.cache/cnx/<vault_id>/` on Linux/macOS, `%LOCALAPPDATA%\cnx\cache\<vault_id>\` on Windows, or `$CNX_CACHE_DIR/<vault_id>/`) in SQLite `WAL` mode, storing indexed segment text (`raw_text`, `folded_plain`, and trigram FTS5 postings—typically ~4–5× raw Markdown byte size in exchange for sub-20 ms offline concordance and snippet hydration) and validating `meta.canonical_key` against vault hash collisions. Filesystem scans run under `refresh.lock` outside write transactions; unchanged files skip re-parsing via `(file_size, mtime_ns)` and `file_blake3` signatures, and readers observe consistent snapshots inside a single read-only transaction.
- **(M1b)** In-place note mutations verify `vault_id`, `source_blake3`, UTF-8 slice equality, and round-trip unique resolution before performing atomic sibling `.tmp` + `fsync` + `rename` replacements inside the target note directory (without write-ahead journal copies in the cache directory). `cnx cap` appends non-blockingly via `O_APPEND`, records `<cache_dir>/dirty_paths.log`, and opportunistically drains dirty paths when `refresh.lock` is uncontended.
