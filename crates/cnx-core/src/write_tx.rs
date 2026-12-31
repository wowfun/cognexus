use crate::autolink::PatchProposal;
use crate::frontmatter::parse_frontmatter_wikilink;
use crate::normalize::fold_str;
use crate::ofm::{LinkOccurrenceKind, parse_inline_wikilink, parse_wikilink_target};
use crate::path_bridge::{display_clean_path, normalize_vault_rel_path};
use crate::profile::{ResolvedVaultProfile, VaultVisibility};
use crate::query::{lookup_concept_ids_in_db, preview_autolinks};
use crate::resolver::{LinkResolution, basename_stem, ensure_md_ext, strip_md_ext};
use crate::store::{
    SnapshotMeta, StoreError, SyncLockGuard, acquire_sync_lock, atomic_write_bytes, db_file_path,
    has_dirty_rel_paths, mark_dirty_rel_path, now_epoch_ms, open_store_readonly, read_meta_opt,
    try_acquire_sync_lock,
};
use crate::sync::{
    ANY_DEPTH_IGNORED_DIRS, resolve_wikilink_in_db, run_sync_paths_holding_lock,
    should_ignore_rel_path, should_ignore_walk_child, sync_paths,
};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static ATOMIC_TX_COUNTER: AtomicU64 = AtomicU64::new(1);

const EXTRA_PROTECTED_CONTROL_DIRS: &[&str] = &[".github"];

#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    #[error(
        "refusing to write to public vault '{vault_root}' ({vault_id}); pass `--allow-public-write` to confirm intentional mutation"
    )]
    PublicVaultWriteRefused {
        vault_id: String,
        vault_root: String,
    },
    #[error(
        "vault write owner is '{write_owner}' while current host OS is '{host_os}'; execute writes on '{write_owner}'"
    )]
    NonOwningOsReadonly {
        host_os: String,
        write_owner: String,
    },
    #[error("target path '{path}' is outside configured write_roots {write_roots:?}")]
    OutsideWriteRoots {
        path: String,
        write_roots: Vec<String>,
    },
    #[error("note '{rel_path}' already exists")]
    NoteAlreadyExists { rel_path: String },
    #[error(
        "note '{title}' collides with existing note basename: {}",
        conflicting_paths.join(", ")
    )]
    AmbiguousConceptCollision {
        title: String,
        conflicting_paths: Vec<String>,
    },
    #[error(
        "optimistic concurrency conflict on '{rel_path}': {reason} (re-run preview before applying)"
    )]
    StaleSourceConflict { rel_path: String, reason: String },
    #[error(
        "autolink target '{emitted}' in '{source_rel_path}' failed round-trip unique resolution to '{expected_target}'"
    )]
    RoundTripResolutionFailed {
        source_rel_path: String,
        emitted: String,
        expected_target: String,
    },
    #[error(
        "partial multi-file apply failed on '{failed_rel_path}' after modifying {} file(s): {message}",
        applied_files.len()
    )]
    PartialApply {
        applied_files: Vec<AppliedFileSummary>,
        failed_rel_path: String,
        message: String,
    },
    #[error("invalid write input: {message}")]
    InvalidInput { message: String },
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{0}")]
    Store(#[from] StoreError),
}

impl WriteError {
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::PublicVaultWriteRefused { .. } => "public_vault_write_refused",
            Self::NonOwningOsReadonly { .. } => "non_owning_os_readonly",
            Self::OutsideWriteRoots { .. } => "outside_write_roots",
            Self::NoteAlreadyExists { .. } => "note_already_exists",
            Self::AmbiguousConceptCollision { .. } => "ambiguous_concept_collision",
            Self::StaleSourceConflict { .. } => "stale_source_conflict",
            Self::RoundTripResolutionFailed { .. } => "round_trip_resolution_failed",
            Self::PartialApply { .. } => "partial_apply_error",
            Self::InvalidInput { .. } => "invalid_input",
            Self::Io { .. } => "io_error",
            Self::Store(s) => s.error_code(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct WriteGateFlags {
    pub allow_public_write: bool,
    pub allow_foreign_fs_write: bool,
    /// Fault-injection flag enabled only under the `test-hooks` Cargo feature.
    #[cfg(feature = "test-hooks")]
    pub simulate_index_refresh_failure: bool,
}

impl WriteGateFlags {
    pub fn new(allow_public_write: bool, allow_foreign_fs_write: bool) -> Self {
        Self {
            allow_public_write,
            allow_foreign_fs_write,
            #[cfg(feature = "test-hooks")]
            simulate_index_refresh_failure: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct NewNoteInput {
    pub title_or_path: String,
    pub aliases: Vec<String>,
    pub description: Option<String>,
    pub categories: Vec<String>,
    pub body: Option<String>,
    pub gates: WriteGateFlags,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteNoteOutcome {
    pub rel_path: String,
    pub file_blake3: String,
    pub written_index_pending: bool,
    #[serde(skip)]
    pub meta: Option<SnapshotMeta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_warning: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NoteChange {
    Rename { name: String },
    Move { folder: String },
    Delete,
}

#[derive(Debug, Clone)]
pub struct CaptureInput {
    pub text: String,
    pub target_file: Option<String>,
    pub gates: WriteGateFlags,
}

#[derive(Debug, Clone)]
pub struct AppendInput {
    pub target: String,
    /// When true (`file=<name>`), resolves existing notes by filename across the index before
    /// falling back to creating a new note inside `write_roots`.
    pub resolve_by_name: bool,
    pub content: String,
    /// When true, appends verbatim without prepending a newline separator.
    pub inline: bool,
    pub gates: WriteGateFlags,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppendOutcome {
    pub rel_path: String,
    pub bytes_appended: usize,
    pub created: bool,
    pub written_index_pending: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureOutcome {
    pub rel_path: String,
    pub appended_line: String,
    pub bytes_appended: usize,
    pub written_index_pending: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedFileSummary {
    pub rel_path: String,
    pub replacements_applied: usize,
    pub pre_blake3: String,
    pub post_blake3: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyAutolinksOutcome {
    pub files_modified: usize,
    pub total_replacements: usize,
    pub applied_files: Vec<AppliedFileSummary>,
    pub written_index_pending: bool,
    #[serde(skip)]
    pub meta: Option<SnapshotMeta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_warning: Option<String>,
}

fn verify_write_gates(
    profile: &ResolvedVaultProfile,
    gates: &WriteGateFlags,
    permit_foreign_flag: bool,
) -> Result<(), WriteError> {
    if profile.visibility == VaultVisibility::Public && !gates.allow_public_write {
        return Err(WriteError::PublicVaultWriteRefused {
            vault_id: profile.vault_id.clone(),
            vault_root: display_clean_path(&profile.vault_root),
        });
    }
    if let Some(owner) = profile.write_owner
        && owner != profile.host_os
        && !(permit_foreign_flag && gates.allow_foreign_fs_write)
    {
        return Err(WriteError::NonOwningOsReadonly {
            host_os: profile.host_os.as_str().to_string(),
            write_owner: owner.as_str().to_string(),
        });
    }
    Ok(())
}

fn contains_protected_control_dir(rel_path: &str) -> bool {
    rel_path.split('/').any(|seg| {
        ANY_DEPTH_IGNORED_DIRS.contains(&seg) || EXTRA_PROTECTED_CONTROL_DIRS.contains(&seg)
    })
}

fn is_windows_reserved_device_stem(seg: &str) -> bool {
    let base = seg.split('.').next().unwrap_or(seg).trim();
    let upper = base.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn validate_note_path_characters(rel_path: &str) -> Result<(), WriteError> {
    let without_ext = strip_md_ext(rel_path);
    if without_ext.is_empty() {
        return Err(WriteError::InvalidInput {
            message: "note stem cannot be empty".to_string(),
        });
    }

    for seg in rel_path.split('/') {
        let stem = strip_md_ext(seg);
        if seg.is_empty() || stem.is_empty() || stem == "." || stem == ".." {
            return Err(WriteError::InvalidInput {
                message: format!("invalid path segment '{seg}'"),
            });
        }
        if is_windows_reserved_device_stem(seg) {
            return Err(WriteError::InvalidInput {
                message: format!(
                    "note segment '{seg}' uses a Windows-reserved device name (cross-OS incompatible)"
                ),
            });
        }
        if stem.ends_with('.') || stem.ends_with(' ') {
            return Err(WriteError::InvalidInput {
                message: format!(
                    "note segment '{seg}' cannot end with a trailing dot or space (cross-OS incompatible)"
                ),
            });
        }
        for ch in seg.chars() {
            if (ch as u32) < 0x20
                || ch == '\x7f'
                || matches!(
                    ch,
                    '|' | '#' | '^' | '[' | ']' | ':' | '*' | '?' | '"' | '<' | '>' | '\\'
                )
            {
                return Err(WriteError::InvalidInput {
                    message: format!(
                        "note path '{rel_path}' contains illegal wikilink or filesystem character '{ch}'"
                    ),
                });
            }
        }
    }

    Ok(())
}

/// Enumerate real note destinations on demand, including empty folders missing from the index.
pub fn list_note_folders(profile: &ResolvedVaultProfile) -> Result<Vec<String>, StoreError> {
    let mut folders = Vec::new();
    let mut stack = vec![String::new()];
    while let Some(parent) = stack.pop() {
        let path = profile.vault_root.join(&parent);
        let entries = match fs::read_dir(&path) {
            Ok(entries) => entries,
            Err(source) if parent.is_empty() => return Err(StoreError::Io { path, source }),
            Err(_) => continue,
        };
        if profile.is_within_write_roots(&parent) {
            folders.push(parent.clone());
        }
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            // Directory junctions can point outside the vault or back to an ancestor.
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
                if !entry
                    .metadata()
                    .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
                {
                    continue;
                }
            }
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name.starts_with('.')
                || name.trim() != name
                || validate_note_path_characters(&name).is_err()
            {
                continue;
            }
            let rel = if parent.is_empty() {
                name
            } else {
                format!("{parent}/{name}")
            };
            if crate::sync::should_ignore_rel_path(profile, &rel) {
                continue;
            }
            if profile.is_within_write_roots(&rel)
                || profile
                    .write_roots
                    .iter()
                    .any(|root| root.strip_prefix(&rel).is_some_and(|s| s.starts_with('/')))
            {
                stack.push(rel);
            }
        }
    }
    folders.sort_unstable();
    Ok(folders)
}

fn resolve_write_target_rel_path(
    profile: &ResolvedVaultProfile,
    raw_input: &str,
    reuse_existing_folded: bool,
) -> Result<(String, PathBuf), WriteError> {
    let trimmed = raw_input.trim().replace('\\', "/");
    if trimmed.is_empty() {
        return Err(WriteError::InvalidInput {
            message: "target note name or path cannot be empty".to_string(),
        });
    }

    let with_md = ensure_md_ext(trimmed.trim_start_matches('/'));
    let candidate = if !trimmed.contains('/') && !profile.is_within_write_roots(&with_md) {
        match profile.default_note_folder() {
            "" => with_md,
            prefix => format!("{prefix}/{with_md}"),
        }
    } else {
        with_md
    };

    let mut rel_path =
        normalize_vault_rel_path(&candidate).ok_or_else(|| WriteError::OutsideWriteRoots {
            path: raw_input.to_string(),
            write_roots: profile.write_roots.clone(),
        })?;

    if contains_protected_control_dir(&rel_path) || !profile.is_within_write_roots(&rel_path) {
        return Err(WriteError::OutsideWriteRoots {
            path: rel_path,
            write_roots: profile.write_roots.clone(),
        });
    }

    let mut target_abs = profile.vault_root.join(&rel_path);

    // If the exact byte path does not exist yet, optionally match an existing NFD/NFC-equivalent
    // file in the same parent directory (e.g. `Cafe\u{301}.md` on Linux ext4 when caller passed `Café.md`).
    if reuse_existing_folded
        && !target_abs.exists()
        && let (Some(parent), Some(fname)) = (target_abs.parent(), target_abs.file_name())
        && parent.is_dir()
    {
        let target_folded = fold_str(&fname.to_string_lossy());
        if let Ok(entries) = fs::read_dir(parent) {
            let mut matches: Vec<String> = Vec::new();
            for e in entries.flatten() {
                let ename = e.file_name().to_string_lossy().into_owned();
                if fold_str(&ename) == target_folded
                    && e.file_type()
                        .is_ok_and(|ft| ft.is_file() || ft.is_symlink())
                {
                    matches.push(ename);
                }
            }
            if matches.len() == 1 {
                let matched_name = &matches[0];
                let parent_rel = match rel_path.rfind('/') {
                    Some(idx) => format!("{}/{matched_name}", &rel_path[..idx]),
                    None => matched_name.clone(),
                };
                rel_path = parent_rel;
                target_abs = parent.join(matched_name);
            }
        }
    }

    verify_no_symlink_escape(profile, &target_abs, &rel_path)?;
    Ok((rel_path, target_abs))
}

fn verify_no_symlink_escape(
    profile: &ResolvedVaultProfile,
    target_abs: &Path,
    rel_path: &str,
) -> Result<(), WriteError> {
    if fs::symlink_metadata(target_abs).is_ok() {
        let actual_rel = profile
            .resolve_contained_target(target_abs, &profile.write_roots)
            .map_err(|_| WriteError::OutsideWriteRoots {
                path: rel_path.to_string(),
                write_roots: profile.write_roots.clone(),
            })?;
        if contains_protected_control_dir(&actual_rel) {
            return Err(WriteError::OutsideWriteRoots {
                path: rel_path.to_string(),
                write_roots: profile.write_roots.clone(),
            });
        }
        return Ok(());
    }

    let mut missing_tail: Vec<&OsStr> = Vec::new();
    if let Some(fname) = target_abs.file_name() {
        missing_tail.push(fname);
    }
    let mut cursor = target_abs.parent();
    while let Some(dir) = cursor {
        if fs::symlink_metadata(dir).is_ok() {
            let canon = fs::canonicalize(dir).map_err(|source| WriteError::Io {
                path: dir.to_path_buf(),
                source,
            })?;
            let Ok(canon_rel_prefix) = canon.strip_prefix(&profile.vault_root) else {
                return Err(WriteError::OutsideWriteRoots {
                    path: rel_path.to_string(),
                    write_roots: profile.write_roots.clone(),
                });
            };
            let mut real_rel_buf = canon_rel_prefix.to_path_buf();
            for seg in missing_tail.iter().rev() {
                real_rel_buf.push(seg);
            }
            let Some(real_rel) = normalize_vault_rel_path(&real_rel_buf.to_string_lossy()) else {
                return Err(WriteError::OutsideWriteRoots {
                    path: rel_path.to_string(),
                    write_roots: profile.write_roots.clone(),
                });
            };
            if contains_protected_control_dir(&real_rel)
                || !profile.is_within_write_roots(&real_rel)
            {
                return Err(WriteError::OutsideWriteRoots {
                    path: rel_path.to_string(),
                    write_roots: profile.write_roots.clone(),
                });
            }
            return Ok(());
        }
        if let Some(seg) = dir.file_name() {
            missing_tail.push(seg);
        }
        cursor = dir.parent();
    }

    Err(WriteError::OutsideWriteRoots {
        path: rel_path.to_string(),
        write_roots: profile.write_roots.clone(),
    })
}

/// Exclusively creates a new Markdown note (`create_new(true)`) inside `write_roots` (with
/// optional YAML frontmatter when aliases, description, or categories are supplied).
pub fn create_concept_note(
    profile: &ResolvedVaultProfile,
    input: &NewNoteInput,
) -> Result<WriteNoteOutcome, WriteError> {
    create_note(profile, input, false)
}

/// Opens the local read-only SQLite store for write pre-checks, initializing or rebuilding on
/// `IndexNotInitialized`, `SchemaVersionMismatch`, or `CorruptMetadata`.
/// Returns `true` when this call performed a cold full-vault initialization.
fn ensure_store_ready_for_write(profile: &ResolvedVaultProfile) -> Result<bool, WriteError> {
    let cold_before = !crate::store::db_file_path(profile).is_file();
    crate::query::with_snapshot_policy(profile, crate::query::ReadSyncPolicy::Auto, |_, _| Ok(()))?;
    Ok(cold_before)
}

fn stem_matches_folded(stem: &str, folded_stem: &str) -> bool {
    if stem.is_ascii() && folded_stem.is_ascii() {
        stem.eq_ignore_ascii_case(folded_stem)
    } else {
        fold_str(stem) == folded_stem
    }
}

fn collect_on_disk_basename_collisions(
    profile: &ResolvedVaultProfile,
    folded_stem: &str,
) -> Vec<String> {
    let mut hits = Vec::new();
    let mut stack = Vec::new();
    for root_rel in &profile.index_roots {
        if should_ignore_rel_path(profile, root_rel) {
            continue;
        }
        let abs = if root_rel == "." {
            profile.vault_root.clone()
        } else {
            profile.vault_root.join(root_rel)
        };
        if abs.is_dir() {
            let prefix = if root_rel == "." {
                String::new()
            } else {
                root_rel.clone()
            };
            let depth = prefix.split('/').filter(|part| !part.is_empty()).count();
            stack.push((abs, prefix, depth));
        }
    }

    while let Some((dir_abs, rel_prefix, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir_abs) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if rel_prefix.is_empty() {
                name.clone()
            } else {
                format!("{rel_prefix}/{name}")
            };
            if should_ignore_walk_child(profile, &rel, &name, depth, &entry.path()) {
                continue;
            }
            if ft.is_dir() {
                stack.push((entry.path(), rel, depth + 1));
            } else if ft.is_file() {
                if !name
                    .rsplit_once('.')
                    .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("md"))
                {
                    continue;
                }
                let stem = basename_stem(&rel);
                if stem_matches_folded(stem, folded_stem) {
                    hits.push(rel);
                }
            }
        }
    }
    hits
}

/// Creates a new Markdown note (ordinary or concept) inside `write_roots`, holding a single
/// `refresh.lock` across the final uniqueness checks, exclusive creation and targeted sync.
pub fn create_note(
    profile: &ResolvedVaultProfile,
    input: &NewNoteInput,
    overwrite: bool,
) -> Result<WriteNoteOutcome, WriteError> {
    verify_write_gates(profile, &input.gates, false)?;
    let (rel_path, target_abs) =
        resolve_write_target_rel_path(profile, &input.title_or_path, overwrite)?;
    validate_note_path_characters(&rel_path)?;

    let content = render_new_note_markdown(
        &input.aliases,
        input.description.as_deref(),
        &input.categories,
        input.body.as_deref(),
    )?;
    let bytes = content.as_bytes();
    let file_blake3 = blake3::hash(bytes).to_hex().to_string();
    let is_bare_title = !input.title_or_path.trim().replace('\\', "/").contains('/');

    let did_cold_full_sync = ensure_store_ready_for_write(profile)?;
    let folded_stem = is_bare_title.then(|| fold_str(basename_stem(&rel_path)));

    // Short-circuit via the warm SQLite index before touching the filesystem walk; only probe
    // disk for unindexed external files when the index had no collision and wasn't just built.
    let disk_conflicts = if let Some(ref fs_stem) = folded_stem
        && !overwrite
        && !did_cold_full_sync
    {
        let already_indexed_conflict = open_store_readonly(profile).ok().is_some_and(|conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM notes WHERE folded_title = ?1)",
                [fs_stem],
                |r| r.get::<_, bool>(0),
            )
            .unwrap_or(false)
        });
        if already_indexed_conflict {
            Vec::new()
        } else {
            collect_on_disk_basename_collisions(profile, fs_stem)
        }
    } else {
        Vec::new()
    };
    let lock = acquire_sync_lock(profile)?;

    if !overwrite {
        // Guard against case/NFC collisions in the target directory on case-sensitive filesystems.
        if let (Some(parent), Some(fname)) = (target_abs.parent(), target_abs.file_name())
            && parent.is_dir()
        {
            let target_folded = fold_str(&fname.to_string_lossy());
            if let Ok(entries) = fs::read_dir(parent) {
                for e in entries.flatten() {
                    let ename = e.file_name().to_string_lossy().into_owned();
                    if fold_str(&ename) == target_folded {
                        let existing_rel = match rel_path.rfind('/') {
                            Some(idx) => format!("{}/{ename}", &rel_path[..idx]),
                            None => ename,
                        };
                        return Err(WriteError::NoteAlreadyExists {
                            rel_path: existing_rel,
                        });
                    }
                }
            }
        }

        let conn = open_store_readonly(profile)?;
        let folded_rel = fold_str(&rel_path);
        if let Ok(existing_rel) = conn.query_row(
            "SELECT rel_path FROM notes WHERE folded_rel_path = ?1 LIMIT 1",
            [&folded_rel],
            |r| r.get::<_, String>(0),
        ) {
            return Err(WriteError::NoteAlreadyExists {
                rel_path: existing_rel,
            });
        }

        if is_bare_title {
            let stem = basename_stem(&rel_path);
            let folded_stem = fold_str(stem);
            let mut stmt = conn
                .prepare("SELECT rel_path FROM notes WHERE folded_title = ?1 ORDER BY rel_path")
                .map_err(StoreError::Sqlite)?;
            let mut conflicts: Vec<String> = stmt
                .query_map([&folded_stem], |r| r.get::<_, String>(0))
                .map_err(StoreError::Sqlite)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(StoreError::Sqlite)?;
            conflicts.extend(
                disk_conflicts
                    .into_iter()
                    .filter(|path| profile.vault_root.join(path).is_file()),
            );
            conflicts.sort();
            conflicts.dedup();
            if !conflicts.is_empty() {
                return Err(WriteError::AmbiguousConceptCollision {
                    title: stem.to_string(),
                    conflicting_paths: conflicts,
                });
            }
        }
    }

    if let Some(parent) = target_abs.parent() {
        fs::create_dir_all(parent).map_err(|source| WriteError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    if overwrite {
        atomic_write_bytes(&target_abs, "create", bytes)?;
    } else {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target_abs)
            .map_err(|source| {
                if source.kind() == std::io::ErrorKind::AlreadyExists {
                    WriteError::NoteAlreadyExists {
                        rel_path: rel_path.clone(),
                    }
                } else {
                    WriteError::Io {
                        path: target_abs.clone(),
                        source,
                    }
                }
            })?;
        file.write_all(bytes).map_err(|source| WriteError::Io {
            path: target_abs.clone(),
            source,
        })?;
        file.sync_all().map_err(|source| WriteError::Io {
            path: target_abs.clone(),
            source,
        })?;
        if let Some(parent) = target_abs.parent() {
            sync_dir_best_effort(parent);
        }
    }

    let (written_index_pending, meta, index_warning) = refresh_index_after_write_holding_lock(
        profile,
        std::slice::from_ref(&rel_path),
        &input.gates,
        lock,
    );

    Ok(WriteNoteOutcome {
        rel_path,
        file_blake3,
        written_index_pending,
        meta,
        index_warning,
    })
}

/// Change one indexed note without overwriting a destination. Deletion is a
/// move into the vault's private trash, never an arbitrary out-of-scope path.
pub fn change_note(
    profile: &ResolvedVaultProfile,
    id: &str,
    expected_hash: &str,
    change: &NoteChange,
    gates: &WriteGateFlags,
) -> Result<WriteNoteOutcome, WriteError> {
    verify_write_gates(profile, gates, false)?;
    let invalid = |message: &str| WriteError::InvalidInput {
        message: message.into(),
    };
    let stale = || WriteError::StaleSourceConflict {
        rel_path: id.into(),
        reason: "Note changed or moved. Refresh the vault.".into(),
    };
    let lock = acquire_sync_lock(profile)?;
    let conn = open_store_readonly(profile)?;
    let hash = conn
        .query_row(
            "SELECT file_blake3 FROM notes WHERE rel_path = ?1",
            [id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(StoreError::Sqlite)?;
    if hash.as_deref() != Some(expected_hash) {
        return Err(stale());
    }
    validate_note_path_characters(id)?;
    let (source_id, from) = resolve_write_target_rel_path(profile, id, false)?;
    if source_id != id
        || !profile.is_within_index_roots(id)
        || crate::sync::should_ignore_rel_path(profile, id)
        || !from
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= crate::sync::MAX_NOTE_BYTES)
        || profile
            .resolve_contained_target(&from, &profile.write_roots)
            .as_deref()
            .ok()
            != Some(id)
    {
        return Err(stale());
    }
    let (parent, filename) = id.rsplit_once('/').unwrap_or(("", id));
    let trash = matches!(change, NoteChange::Delete);
    let (folder, name) = match change {
        NoteChange::Rename { name } => {
            let name = name.trim();
            if name.is_empty() || name.contains(['/', '\\']) || name.eq_ignore_ascii_case(".md") {
                return Err(invalid("Enter a note name without a folder."));
            }
            (parent, ensure_md_ext(name))
        }
        NoteChange::Move { folder } => (folder.as_str(), filename.to_owned()),
        NoteChange::Delete => (".trash", filename.to_owned()),
    };
    let join = |name: &str| {
        if folder.is_empty() {
            name.to_owned()
        } else {
            format!("{folder}/{name}")
        }
    };
    let mut rel_path = join(&name);
    validate_note_path_characters(&rel_path)?;
    if normalize_vault_rel_path(&rel_path).as_deref() != Some(&rel_path) || rel_path == id {
        return Err(invalid("Choose a different valid name or folder."));
    }
    let dir = profile.vault_root.join(folder);
    if trash {
        if let Err(source) = fs::create_dir(&dir)
            && source.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(WriteError::Io { path: dir, source });
        }
        if !dir.symlink_metadata().is_ok_and(|m| m.is_dir())
            || dir.canonicalize().ok().as_ref() != Some(&dir)
        {
            return Err(invalid("The vault trash must be a local folder."));
        }
        if dir.join(&name).try_exists().unwrap_or(true) {
            rel_path = join(&format!("{}-{}.md", strip_md_ext(&name), now_epoch_ms()));
        }
    } else {
        if !profile.is_within_write_roots(&rel_path)
            || !profile.is_within_index_roots(&rel_path)
            || contains_protected_control_dir(&rel_path)
            || crate::sync::should_ignore_rel_path(profile, &rel_path)
            || !dir.is_dir()
            || dir.canonicalize().ok().as_ref() != Some(&dir)
        {
            return Err(WriteError::OutsideWriteRoots {
                path: rel_path,
                write_roots: profile.write_roots.clone(),
            });
        }
        let folded = fold_str(&name);
        let mut entries = fs::read_dir(&dir).map_err(|source| WriteError::Io {
            path: dir.clone(),
            source,
        })?;
        if entries
            .any(|entry| entry.is_ok_and(|e| fold_str(&e.file_name().to_string_lossy()) == folded))
        {
            return Err(WriteError::NoteAlreadyExists { rel_path });
        }
    }
    drop(conn);
    let to = profile.vault_root.join(&rel_path);
    let bytes = fs::read(&from).map_err(|source| WriteError::Io {
        path: from.clone(),
        source,
    })?;
    if blake3::hash(&bytes).to_hex().as_str() != expected_hash {
        return Err(stale());
    }
    let mut changed = vec![id.to_owned()];
    if !trash {
        changed.push(rel_path.clone());
    }
    for path in &changed {
        mark_dirty_rel_path(profile, path)?;
    }
    // A plain rename can overwrite a file created between the check and the move.
    fs::hard_link(&from, &to).map_err(|source| {
        if source.kind() == std::io::ErrorKind::AlreadyExists {
            WriteError::NoteAlreadyExists {
                rel_path: rel_path.clone(),
            }
        } else {
            WriteError::Io {
                path: to.clone(),
                source,
            }
        }
    })?;
    if let Err(source) = fs::remove_file(&from) {
        let _ = fs::remove_file(&to);
        return Err(WriteError::Io { path: from, source });
    }
    sync_dir_best_effort(&dir);
    sync_dir_best_effort(&profile.vault_root.join(parent));
    let (written_index_pending, meta, index_warning) =
        refresh_index_after_write_holding_lock(profile, &changed, gates, lock);
    Ok(WriteNoteOutcome {
        rel_path,
        file_blake3: expected_hash.into(),
        written_index_pending,
        meta,
        index_warning,
    })
}

/// Appends verbatim Markdown text to an existing or newly created note inside `write_roots`
/// (matching `obsidian append`). Unlike `append_capture`, this preserves multi-line formatting
/// and does not inject a bullet timestamp.
pub fn append_to_note(
    profile: &ResolvedVaultProfile,
    input: &AppendInput,
) -> Result<AppendOutcome, WriteError> {
    verify_write_gates(profile, &input.gates, true)?;
    if input.content.is_empty() {
        return Err(WriteError::InvalidInput {
            message: "append content cannot be empty".to_string(),
        });
    }

    let raw_target = input.target.trim();
    if raw_target.is_empty() {
        return Err(WriteError::InvalidInput {
            message: "target note name or path cannot be empty".to_string(),
        });
    }

    let resolved_name_target = if input.resolve_by_name && !raw_target.contains(['/', '\\']) {
        ensure_store_ready_for_write(profile)?;
        if let Ok(conn) = open_store_readonly(profile) {
            let matches =
                lookup_concept_ids_in_db(&conn, raw_target).map_err(StoreError::Sqlite)?;
            if matches.len() > 1 {
                return Err(WriteError::AmbiguousConceptCollision {
                    title: raw_target.to_string(),
                    conflicting_paths: matches,
                });
            }
            matches.into_iter().next()
        } else {
            None
        }
    } else {
        None
    };

    let target_spec = resolved_name_target.as_deref().unwrap_or(raw_target);
    let (rel_path, target_abs) = resolve_write_target_rel_path(profile, target_spec, true)?;
    let existed_before = target_abs.is_file();
    if !existed_before {
        validate_note_path_characters(&rel_path)?;
    }

    if let Some(parent) = target_abs.parent() {
        fs::create_dir_all(parent).map_err(|source| WriteError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(&target_abs)
        .map_err(|source| WriteError::Io {
            path: target_abs.clone(),
            source,
        })?;

    let pre_len = file
        .metadata()
        .map_err(|source| WriteError::Io {
            path: target_abs.clone(),
            source,
        })?
        .len();

    let (needs_leading_newline, nl) =
        append_style(&mut file, pre_len).map_err(|source| WriteError::Io {
            path: target_abs.clone(),
            source,
        })?;
    let mut payload = String::with_capacity(input.content.len() + 4);
    if needs_leading_newline && !input.inline {
        payload.push_str(nl);
    }
    if nl == "\r\n" {
        payload.push_str(&input.content.replace("\r\n", "\n").replace('\n', "\r\n"));
    } else {
        payload.push_str(&input.content);
    }
    if !input.inline && !payload.ends_with('\n') {
        payload.push_str(nl);
    }
    let payload_bytes = payload.as_bytes();
    let bytes_appended = payload_bytes.len();

    file.write_all(payload_bytes)
        .map_err(|source| WriteError::Io {
            path: target_abs.clone(),
            source,
        })?;
    file.sync_data().map_err(|source| WriteError::Io {
        path: target_abs,
        source,
    })?;
    drop(file);

    let (written_index_pending, index_warning) = sync_or_defer_dirty_path(profile, &rel_path);

    Ok(AppendOutcome {
        rel_path,
        bytes_appended,
        created: !existed_before,
        written_index_pending,
        index_warning,
    })
}

/// Opportunistically indexes `rel_path` immediately when the DB exists and `refresh.lock` is
/// uncontended (avoiding any `dirty_paths.log` round-trip); falls back to recording `dirty_paths.log`
/// and honestly returning `written_index_pending = true` when contended or uninitialized.
fn sync_or_defer_dirty_path(
    profile: &ResolvedVaultProfile,
    rel_path: &str,
) -> (bool, Option<String>) {
    if db_file_path(profile).is_file()
        && let Ok(Some(lock)) = try_acquire_sync_lock(profile)
        && run_sync_paths_holding_lock(profile, std::slice::from_ref(&rel_path.to_string()), lock)
            .is_ok()
    {
        return (false, None);
    }

    match mark_dirty_rel_path(profile, rel_path) {
        Ok(()) => (true, None),
        Err(err) => (
            true,
            Some(format!(
                "file written durably, but dirty-path log append failed ({err}); run `cnx sync`"
            )),
        ),
    }
}

const DEFAULT_DAILY_NOTE_TEMPLATE: &str = "---\ncreated: \"{{date}}\"\ntags:\n  - Daily\n---\n";

/// Appends a capture entry directly on a new line to today's daily note (resolved from
/// `.obsidian/daily-notes.json`, or `Daily/<YYYY>/<YYYY-MM-DD>.md` when unconfigured) or to an
/// explicit `input.target_file` override. When creating a new daily note, renders the configured
/// Obsidian template or falls back to the built-in daily note frontmatter template.
pub fn append_capture(
    profile: &ResolvedVaultProfile,
    input: &CaptureInput,
) -> Result<CaptureOutcome, WriteError> {
    append_capture_at(profile, input, now_epoch_ms())
}

fn append_capture_at(
    profile: &ResolvedVaultProfile,
    input: &CaptureInput,
    epoch_ms: u64,
) -> Result<CaptureOutcome, WriteError> {
    verify_write_gates(profile, &input.gates, true)?;
    if input.text.trim().is_empty() {
        return Err(WriteError::InvalidInput {
            message: "capture text cannot be empty".to_string(),
        });
    }
    let normalized = input.text.replace("\r\n", "\n").replace('\r', "\n");
    let entry_line = normalized.trim_end_matches('\n').to_string();

    let dt = local_datetime_from_epoch_ms(epoch_ms);
    let (raw_target, daily_template_spec) = match input
        .target_file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(explicit) => (explicit.to_string(), None),
        None => {
            let plan = resolve_daily_note_plan(profile, &dt);
            (plan.rel_path, Some(plan.template_spec))
        }
    };

    let (rel_path, target_abs) = resolve_write_target_rel_path(profile, &raw_target, true)?;
    if !target_abs.is_file() {
        validate_note_path_characters(&rel_path)?;
    }

    if let Some(parent) = target_abs.parent() {
        fs::create_dir_all(parent).map_err(|source| WriteError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    // Fast path: try opening an existing non-empty note BEFORE reading any template file from disk.
    let bytes_appended = match OpenOptions::new().read(true).append(true).open(&target_abs) {
        Ok(file) => {
            let pre_len = file
                .metadata()
                .map_err(|source| WriteError::Io {
                    path: target_abs.clone(),
                    source,
                })?
                .len();
            if pre_len > 0 {
                append_capture_to_opened_file(file, &target_abs, pre_len, &entry_line, None)?
            } else {
                let tpl = daily_template_spec.as_ref().map(|spec| {
                    render_daily_note_template(profile, spec.as_deref(), &rel_path, &dt)
                });
                append_capture_to_opened_file(file, &target_abs, 0, &entry_line, tpl.as_deref())?
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if let Some(spec) = daily_template_spec {
                let tpl = render_daily_note_template(profile, spec.as_deref(), &rel_path, &dt);
                match OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&target_abs)
                {
                    Ok(mut file) => {
                        let payload = build_initial_daily_note_payload(&tpl, &entry_line);
                        let payload_bytes = payload.as_bytes();
                        file.write_all(payload_bytes)
                            .map_err(|source| WriteError::Io {
                                path: target_abs.clone(),
                                source,
                            })?;
                        file.sync_data().map_err(|source| WriteError::Io {
                            path: target_abs.clone(),
                            source,
                        })?;
                        payload_bytes.len()
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        append_capture_to_existing_or_empty(
                            &target_abs,
                            &entry_line,
                            Some(tpl.as_str()),
                        )?
                    }
                    Err(source) => {
                        return Err(WriteError::Io {
                            path: target_abs,
                            source,
                        });
                    }
                }
            } else {
                append_capture_to_existing_or_empty(&target_abs, &entry_line, None)?
            }
        }
        Err(source) => {
            return Err(WriteError::Io {
                path: target_abs,
                source,
            });
        }
    };

    #[cfg(feature = "test-hooks")]
    if input.gates.simulate_index_refresh_failure {
        return Ok(CaptureOutcome {
            rel_path,
            appended_line: entry_line,
            bytes_appended,
            written_index_pending: true,
            index_warning: Some(
                "simulated index refresh failure; run `cnx sync` to reconcile index".to_string(),
            ),
        });
    }

    let (written_index_pending, index_warning) = sync_or_defer_dirty_path(profile, &rel_path);

    Ok(CaptureOutcome {
        rel_path,
        appended_line: entry_line,
        bytes_appended,
        written_index_pending,
        index_warning,
    })
}

fn append_capture_to_existing_or_empty(
    target_abs: &Path,
    entry_line: &str,
    empty_file_template: Option<&str>,
) -> Result<usize, WriteError> {
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(target_abs)
        .map_err(|source| WriteError::Io {
            path: target_abs.to_path_buf(),
            source,
        })?;

    let pre_len = file
        .metadata()
        .map_err(|source| WriteError::Io {
            path: target_abs.to_path_buf(),
            source,
        })?
        .len();

    append_capture_to_opened_file(file, target_abs, pre_len, entry_line, empty_file_template)
}

fn append_style(file: &mut File, len: u64) -> std::io::Result<(bool, &'static str)> {
    if len == 0 {
        return Ok((false, "\n"));
    }
    let mut buf = [0u8; 512];
    let tail = &mut buf[..len.min(512) as usize];
    file.seek(SeekFrom::End(-(tail.len() as i64)))?;
    file.read_exact(tail)?;
    let nl = if tail.windows(2).any(|w| w == b"\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    Ok((!tail.ends_with(b"\n"), nl))
}

fn append_capture_to_opened_file(
    mut file: File,
    target_abs: &Path,
    pre_len: u64,
    entry_line: &str,
    empty_file_template: Option<&str>,
) -> Result<usize, WriteError> {
    let payload = if pre_len == 0 {
        if let Some(tpl) = empty_file_template {
            build_initial_daily_note_payload(tpl, entry_line)
        } else {
            format!("{entry_line}\n")
        }
    } else {
        let (needs_nl, nl) = append_style(&mut file, pre_len).map_err(|source| WriteError::Io {
            path: target_abs.to_path_buf(),
            source,
        })?;
        let mut buf = String::with_capacity(entry_line.len() + 4);
        if needs_nl {
            buf.push_str(nl);
        }
        if nl == "\r\n" {
            buf.push_str(&entry_line.replace('\n', "\r\n"));
        } else {
            buf.push_str(entry_line);
        }
        buf.push_str(nl);
        buf
    };

    let payload_bytes = payload.as_bytes();
    file.write_all(payload_bytes)
        .map_err(|source| WriteError::Io {
            path: target_abs.to_path_buf(),
            source,
        })?;
    file.sync_data().map_err(|source| WriteError::Io {
        path: target_abs.to_path_buf(),
        source,
    })?;
    Ok(payload_bytes.len())
}

fn build_initial_daily_note_payload(rendered_template: &str, entry_line: &str) -> String {
    let mut out = String::with_capacity(rendered_template.len() + entry_line.len() + 4);
    out.push_str(rendered_template);
    let nl = if rendered_template.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    if !out.is_empty() && !out.ends_with('\n') {
        out.push_str(nl);
    }
    if nl == "\r\n" {
        out.push_str(&entry_line.replace('\n', "\r\n"));
    } else {
        out.push_str(entry_line);
    }
    out.push_str(nl);
    out
}

/// Previews and applies autolink proposals across `path_filter` (or the vault), verifying
/// `expected_blake3` against on-disk bytes BEFORE running targeted sync so stale byte offsets
/// can never be applied to an externally edited file.
pub fn apply_autolinks(
    profile: &ResolvedVaultProfile,
    path_filter: Option<&str>,
    expected_blake3: Option<&str>,
    gates: &WriteGateFlags,
) -> Result<ApplyAutolinksOutcome, WriteError> {
    verify_write_gates(profile, gates, false)?;

    let proposals = if let Some(exp_hash_raw) = expected_blake3 {
        let exp_hash = exp_hash_raw.trim();
        let Some(filter) = path_filter else {
            return Err(WriteError::InvalidInput {
                message: "--expect-blake3 requires an explicit target note path".to_string(),
            });
        };
        let (rel_path, target_abs) = resolve_write_target_rel_path(profile, filter, true)?;
        if !target_abs.is_file() {
            return Err(WriteError::InvalidInput {
                message: format!(
                    "--expect-blake3 target '{rel_path}' is not an existing note file"
                ),
            });
        }
        let disk = fs::read(&target_abs).map_err(|source| WriteError::Io {
            path: target_abs,
            source,
        })?;
        let actual = blake3::hash(&disk).to_hex().to_string();
        if !actual.eq_ignore_ascii_case(exp_hash) {
            return Err(WriteError::StaleSourceConflict {
                rel_path,
                reason: format!("expected blake3 '{exp_hash}', found '{actual}'"),
            });
        }
        sync_paths(profile, std::slice::from_ref(&rel_path))?;
        let (_, props) = preview_autolinks(profile, Some(&rel_path), false)?;
        props
    } else if let Some(filter) = path_filter
        && let Ok((rel_path, target_abs)) = resolve_write_target_rel_path(profile, filter, true)
        && target_abs.is_file()
    {
        sync_paths(profile, std::slice::from_ref(&rel_path))?;
        let (_, props) = preview_autolinks(profile, Some(&rel_path), false)?;
        props
    } else {
        let (_, props) = preview_autolinks(profile, path_filter, true)?;
        props
    };

    apply_patch_proposals_inner(profile, &proposals, gates, None, false)
}

/// Applies an explicit batch of `PatchProposal` tokens (e.g. from external callers or tests),
/// verifying `vault_id`, `source_blake3`, raw UTF-8 slice equality, and round-trip unique link
/// resolution using atomic sibling `.tmp` + `fsync` + `rename`.
pub fn apply_patch_proposals(
    profile: &ResolvedVaultProfile,
    proposals: &[PatchProposal],
    gates: &WriteGateFlags,
) -> Result<ApplyAutolinksOutcome, WriteError> {
    verify_write_gates(profile, gates, false)?;
    apply_patch_proposals_inner(profile, proposals, gates, None, true)
}

type InternalBeforeFileWriteHook<'a> = &'a dyn Fn(&str) -> std::io::Result<()>;

#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub type BeforeFileWriteHook<'a> = InternalBeforeFileWriteHook<'a>;

#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub fn apply_patch_proposals_with_fault_hook(
    profile: &ResolvedVaultProfile,
    proposals: &[PatchProposal],
    gates: &WriteGateFlags,
    before_file_write: Option<BeforeFileWriteHook<'_>>,
) -> Result<ApplyAutolinksOutcome, WriteError> {
    verify_write_gates(profile, gates, false)?;
    apply_patch_proposals_inner(profile, proposals, gates, before_file_write, true)
}

fn apply_patch_proposals_inner(
    profile: &ResolvedVaultProfile,
    proposals: &[PatchProposal],
    gates: &WriteGateFlags,
    before_file_write: Option<InternalBeforeFileWriteHook<'_>>,
    verify_round_trip_db: bool,
) -> Result<ApplyAutolinksOutcome, WriteError> {
    if proposals.is_empty() {
        let meta = open_store_readonly(profile)
            .ok()
            .and_then(|c| read_meta_opt(&c, profile).ok().flatten());
        return Ok(ApplyAutolinksOutcome {
            files_modified: 0,
            total_replacements: 0,
            applied_files: Vec::new(),
            written_index_pending: false,
            meta,
            index_warning: None,
        });
    }

    let mut by_file: BTreeMap<String, Vec<&PatchProposal>> = BTreeMap::new();
    for p in proposals {
        if p.vault_id != profile.vault_id {
            return Err(WriteError::StaleSourceConflict {
                rel_path: p.source_rel_path.clone(),
                reason: format!(
                    "proposal vault_id '{}' does not match active vault '{}'",
                    p.vault_id, profile.vault_id
                ),
            });
        }
        by_file
            .entry(p.source_rel_path.clone())
            .or_default()
            .push(p);
    }

    struct PreparedFilePatch {
        rel_path: String,
        target_abs: PathBuf,
        post_bytes: Vec<u8>,
        pre_blake3: String,
        post_blake3: String,
        count: usize,
    }

    if has_dirty_rel_paths(profile) {
        let _ = sync_paths(profile, &[]);
    }
    ensure_store_ready_for_write(profile)?;

    let lock = acquire_sync_lock(profile)?;
    let conn = open_store_readonly(profile)?;

    if read_meta_opt(&conn, profile)?.is_none() {
        return Err(WriteError::Store(StoreError::IndexNotInitialized {
            vault_id: profile.vault_id.clone(),
            vault_root: display_clean_path(&profile.vault_root),
        }));
    }

    let mut prepared_writes: Vec<PreparedFilePatch> = Vec::with_capacity(by_file.len());
    // Memoize round-trip unique resolution per `(source_parent_dir, raw_target)` across the batch.
    let mut resolution_cache: HashMap<(String, String), Option<String>> = HashMap::new();

    for (rel_path, mut file_props) in by_file {
        let (checked_rel, target_abs) = resolve_write_target_rel_path(profile, &rel_path, false)?;
        if checked_rel != rel_path {
            return Err(WriteError::StaleSourceConflict {
                rel_path,
                reason: "non-canonical source_rel_path".to_string(),
            });
        }

        let raw_bytes = fs::read(&target_abs).map_err(|source| WriteError::Io {
            path: target_abs.clone(),
            source,
        })?;
        let raw_str =
            std::str::from_utf8(&raw_bytes).map_err(|_| WriteError::StaleSourceConflict {
                rel_path: rel_path.clone(),
                reason: "source note is not valid UTF-8".to_string(),
            })?;
        let pre_blake3 = blake3::hash(&raw_bytes).to_hex().to_string();

        file_props.sort_by_key(|p| p.utf8_start);
        let mut last_end = 0usize;
        let source_parent = rel_path
            .rfind('/')
            .map_or_else(String::new, |idx| rel_path[..idx].to_string());

        for p in &file_props {
            if !p.source_blake3.eq_ignore_ascii_case(&pre_blake3) {
                return Err(WriteError::StaleSourceConflict {
                    rel_path: rel_path.clone(),
                    reason: format!(
                        "source_blake3 mismatch (expected {}, disk is {})",
                        p.source_blake3, pre_blake3
                    ),
                });
            }
            if p.utf8_start < last_end
                || p.utf8_start >= p.utf8_end
                || p.utf8_end > raw_str.len()
                || !raw_str.is_char_boundary(p.utf8_start)
                || !raw_str.is_char_boundary(p.utf8_end)
            {
                return Err(WriteError::StaleSourceConflict {
                    rel_path: rel_path.clone(),
                    reason: format!(
                        "invalid or overlapping byte range {}..{}",
                        p.utf8_start, p.utf8_end
                    ),
                });
            }
            let actual_slice = &raw_str[p.utf8_start..p.utf8_end];
            if actual_slice != p.expected_slice {
                return Err(WriteError::StaleSourceConflict {
                    rel_path: rel_path.clone(),
                    reason: format!(
                        "slice mismatch at {}..{}: expected '{}', found '{}'",
                        p.utf8_start, p.utf8_end, p.expected_slice, actual_slice
                    ),
                });
            }

            let Some(tok) = parse_inline_wikilink(&p.replacement) else {
                return Err(WriteError::RoundTripResolutionFailed {
                    source_rel_path: rel_path.clone(),
                    emitted: p.replacement.clone(),
                    expected_target: p.target_id.clone(),
                });
            };
            if tok.kind != LinkOccurrenceKind::Link
                || tok.token_len != p.replacement.len()
                || tok.display.is_some_and(str::is_empty)
            {
                return Err(WriteError::RoundTripResolutionFailed {
                    source_rel_path: rel_path.clone(),
                    emitted: p.replacement.clone(),
                    expected_target: p.target_id.clone(),
                });
            }

            if verify_round_trip_db {
                let cache_key = (source_parent.clone(), tok.target.to_string());
                let resolved_opt = if let Some(cached) = resolution_cache.get(&cache_key) {
                    cached.clone()
                } else {
                    let parsed_target = parse_wikilink_target(tok.target);
                    let out = match resolve_wikilink_in_db(&conn, &rel_path, &parsed_target)? {
                        LinkResolution::Resolved { target_id } => Some(target_id),
                        _ => None,
                    };
                    resolution_cache.insert(cache_key, out.clone());
                    out
                };

                if resolved_opt.as_deref() != Some(p.target_id.as_str()) {
                    return Err(WriteError::RoundTripResolutionFailed {
                        source_rel_path: rel_path.clone(),
                        emitted: p.replacement.clone(),
                        expected_target: p.target_id.clone(),
                    });
                }
            }

            last_end = p.utf8_end;
        }

        let mut out_str = String::with_capacity(raw_str.len() + file_props.len() * 16);
        let mut cursor = 0usize;
        for p in &file_props {
            out_str.push_str(&raw_str[cursor..p.utf8_start]);
            out_str.push_str(&p.replacement);
            cursor = p.utf8_end;
        }
        out_str.push_str(&raw_str[cursor..]);
        let post_bytes = out_str.into_bytes();
        let post_blake3 = blake3::hash(&post_bytes).to_hex().to_string();

        prepared_writes.push(PreparedFilePatch {
            rel_path,
            target_abs,
            post_bytes,
            pre_blake3,
            post_blake3,
            count: file_props.len(),
        });
    }

    let mut applied_files = Vec::with_capacity(prepared_writes.len());
    let mut total_replacements = 0usize;
    let mut modified_paths = Vec::with_capacity(prepared_writes.len());

    for PreparedFilePatch {
        rel_path,
        target_abs,
        post_bytes,
        pre_blake3,
        post_blake3,
        count,
    } in prepared_writes
    {
        let write_res: Result<(), WriteError> = (|| {
            if let Some(hook) = before_file_write {
                hook(&rel_path).map_err(|source| WriteError::Io {
                    path: target_abs.clone(),
                    source,
                })?;
            }
            let seq = ATOMIC_TX_COUNTER.fetch_add(1, Ordering::Relaxed);
            let tx_id = format!("{}-{:x}-{seq:x}", now_epoch_ms(), std::process::id());
            atomic_write_bytes(&target_abs, &tx_id, &post_bytes)?;
            Ok(())
        })();

        if let Err(err) = write_res {
            drop(conn);
            if modified_paths.is_empty() {
                drop(lock);
                return Err(err);
            }
            // Re-index already-mutated files immediately under the same lock so SQLite stays consistent.
            if run_sync_paths_holding_lock(profile, &modified_paths, lock).is_err() {
                for p in &modified_paths {
                    let _ = mark_dirty_rel_path(profile, p);
                }
            }
            return Err(WriteError::PartialApply {
                applied_files,
                failed_rel_path: rel_path,
                message: err.to_string(),
            });
        }

        total_replacements += count;
        modified_paths.push(rel_path.clone());
        applied_files.push(AppliedFileSummary {
            rel_path,
            replacements_applied: count,
            pre_blake3,
            post_blake3,
        });
    }

    drop(conn);

    let (written_index_pending, meta_after, index_warning) =
        refresh_index_after_write_holding_lock(profile, &modified_paths, gates, lock);

    Ok(ApplyAutolinksOutcome {
        files_modified: applied_files.len(),
        total_replacements,
        applied_files,
        written_index_pending,
        meta: meta_after,
        index_warning,
    })
}

fn sync_dir_best_effort(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

fn refresh_index_after_write_holding_lock(
    profile: &ResolvedVaultProfile,
    changed_paths: &[String],
    gates: &WriteGateFlags,
    lock: SyncLockGuard,
) -> (bool, Option<SnapshotMeta>, Option<String>) {
    #[cfg(feature = "test-hooks")]
    if gates.simulate_index_refresh_failure {
        drop(lock);
        for p in changed_paths {
            let _ = mark_dirty_rel_path(profile, p);
        }
        return (
            true,
            None,
            Some("simulated index refresh failure; run `cnx sync` to reconcile index".to_string()),
        );
    }
    #[cfg(not(feature = "test-hooks"))]
    let _ = gates;

    match run_sync_paths_holding_lock(profile, changed_paths, lock) {
        Ok(out) => (false, Some(out.meta), None),
        Err(err) => {
            for p in changed_paths {
                let _ = mark_dirty_rel_path(profile, p);
            }
            (
                true,
                None,
                Some(format!(
                    "file written durably, but index refresh is pending ({err}); run `cnx sync`"
                )),
            )
        }
    }
}

fn render_new_note_markdown(
    aliases: &[String],
    description: Option<&str>,
    categories: &[String],
    body: Option<&str>,
) -> Result<String, WriteError> {
    let clean_aliases: Vec<String> = aliases
        .iter()
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty())
        .collect();
    let clean_desc = description.map(str::trim).filter(|d| !d.is_empty());
    let mut formatted_cats = Vec::with_capacity(categories.len());
    for raw_c in categories {
        let t = raw_c.trim();
        if t.is_empty() {
            continue;
        }
        let wl = if t.starts_with("[[") && t.ends_with("]]") {
            if parse_frontmatter_wikilink(t).is_none() {
                return Err(WriteError::InvalidInput {
                    message: format!("invalid category wikilink '{t}'"),
                });
            }
            t.to_string()
        } else {
            if t.contains(['[', ']', '\r', '\n']) {
                return Err(WriteError::InvalidInput {
                    message: format!("invalid category target '{t}'"),
                });
            }
            format!("[[{t}]]")
        };
        formatted_cats.push(wl);
    }

    let mut out = String::new();
    if !clean_aliases.is_empty() || clean_desc.is_some() || !formatted_cats.is_empty() {
        out.push_str("---\n");
        if !clean_aliases.is_empty() {
            out.push_str("aliases:\n");
            for a in &clean_aliases {
                out.push_str(&format!("  - {}\n", escape_yaml_double_quoted(a)));
            }
        }
        if let Some(d) = clean_desc {
            out.push_str(&format!("description: {}\n", escape_yaml_double_quoted(d)));
        }
        if !formatted_cats.is_empty() {
            out.push_str("categories:\n");
            for c in &formatted_cats {
                out.push_str(&format!("  - {}\n", escape_yaml_double_quoted(c)));
            }
        }
        out.push_str("---\n");
    }

    if let Some(b) = body {
        let trimmed = b.trim_end_matches(['\r', '\n']);
        if !trimmed.is_empty() {
            out.push_str(trimmed);
            out.push('\n');
        }
    }

    Ok(out)
}

fn escape_yaml_double_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20
                || c == '\x7f'
                || matches!(c, '\u{0085}' | '\u{2028}' | '\u{2029}') =>
            {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LocalDateTime {
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    /// Sunday = 0 .. Saturday = 6.
    weekday_sun0: u32,
}

#[derive(Debug, Default)]
struct ObsidianDailyNotesConfig {
    folder: Option<String>,
    format: Option<String>,
    template: Option<String>,
}

struct DailyNotePlan {
    rel_path: String,
    template_spec: Option<String>,
}

fn read_obsidian_daily_notes_config(vault_root: &Path) -> Option<ObsidianDailyNotesConfig> {
    let cfg_path = vault_root.join(".obsidian").join("daily-notes.json");
    let raw = fs::read_to_string(&cfg_path).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let obj = val.as_object()?;
    let opt_str = |key: &str| -> Option<String> {
        obj.get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    };
    Some(ObsidianDailyNotesConfig {
        folder: opt_str("folder"),
        format: opt_str("format"),
        template: opt_str("template"),
    })
}

fn resolve_daily_note_plan(profile: &ResolvedVaultProfile, dt: &LocalDateTime) -> DailyNotePlan {
    if let Some(cfg) = read_obsidian_daily_notes_config(&profile.vault_root) {
        let fmt = cfg.format.as_deref().unwrap_or("YYYY-MM-DD");
        let formatted = format_moment_pattern(fmt, dt);
        let clean_formatted = formatted.trim().replace('\\', "/");
        let clean_formatted = clean_formatted.trim_start_matches('/');
        let joined = match cfg.folder.as_deref() {
            Some(folder) => {
                let clean_folder = folder.replace('\\', "/");
                let clean_folder = clean_folder.trim_matches('/');
                if clean_folder.is_empty() {
                    clean_formatted.to_string()
                } else {
                    format!("{clean_folder}/{clean_formatted}")
                }
            }
            None => clean_formatted.to_string(),
        };
        return DailyNotePlan {
            rel_path: ensure_md_ext(&joined),
            template_spec: cfg.template,
        };
    }

    let default_rel = format!(
        "Daily/{:04}/{:04}-{:02}-{:02}.md",
        dt.year, dt.year, dt.month, dt.day
    );
    let rel_path = if !profile.is_within_write_roots(&default_rel) {
        match profile.write_roots.first().map(String::as_str) {
            Some("") | None => default_rel,
            Some(prefix) => format!("{prefix}/{default_rel}"),
        }
    } else {
        default_rel
    };
    DailyNotePlan {
        rel_path,
        template_spec: None,
    }
}

fn render_daily_note_template(
    profile: &ResolvedVaultProfile,
    template_spec: Option<&str>,
    note_rel_path: &str,
    dt: &LocalDateTime,
) -> String {
    let raw_tpl = template_spec
        .and_then(|spec| load_vault_template(profile, spec))
        .unwrap_or_else(|| DEFAULT_DAILY_NOTE_TEMPLATE.to_string());
    let title = basename_stem(note_rel_path);
    substitute_obsidian_template_vars(&raw_tpl, title, dt)
}

fn load_vault_template(profile: &ResolvedVaultProfile, template_spec: &str) -> Option<String> {
    let norm = normalize_vault_rel_path(template_spec)?;
    if norm.is_empty() {
        return None;
    }
    let with_md = ensure_md_ext(&norm);
    let candidates = if norm == with_md {
        vec![norm]
    } else {
        vec![with_md, norm]
    };
    for rel in candidates {
        let abs = profile.vault_root.join(&rel);
        if !abs.is_file() {
            continue;
        }
        let Ok(canon) = fs::canonicalize(&abs) else {
            continue;
        };
        if !canon.starts_with(&profile.vault_root) {
            continue;
        }
        if let Ok(content) = fs::read_to_string(&canon) {
            return Some(content);
        }
    }
    None
}

fn substitute_obsidian_template_vars(template: &str, title: &str, dt: &LocalDateTime) -> String {
    let mut out = String::with_capacity(template.len() + 32);
    let mut rest = template;
    while let Some(open_idx) = rest.find("{{") {
        out.push_str(&rest[..open_idx]);
        let after_open = &rest[open_idx + 2..];
        let Some(close_idx) = after_open.find("}}") else {
            out.push_str(&rest[open_idx..]);
            return out;
        };
        let token = after_open[..close_idx].trim();
        let replaced = if token == "date" {
            Some(format!("{:04}-{:02}-{:02}", dt.year, dt.month, dt.day))
        } else if let Some(fmt) = token.strip_prefix("date:") {
            Some(format_moment_pattern(fmt.trim(), dt))
        } else if token == "time" {
            Some(format!("{:02}:{:02}", dt.hour, dt.minute))
        } else if let Some(fmt) = token.strip_prefix("time:") {
            Some(format_moment_pattern(fmt.trim(), dt))
        } else if token == "title" {
            Some(title.to_string())
        } else {
            None
        };
        match replaced {
            Some(val) => out.push_str(&val),
            None => {
                out.push_str("{{");
                out.push_str(&after_open[..close_idx]);
                out.push_str("}}");
            }
        }
        rest = &after_open[close_idx + 2..];
    }
    out.push_str(rest);
    out
}

fn format_moment_pattern(pattern: &str, dt: &LocalDateTime) -> String {
    const MONTHS_FULL: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const MONTHS_SHORT: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    const DAYS_FULL: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const DAYS_SHORT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const DAYS_MIN: [&str; 7] = ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"];

    let mut out = String::with_capacity(pattern.len() + 16);
    let mut rest = pattern;
    while !rest.is_empty() {
        if let Some(after_open) = rest.strip_prefix('[') {
            if let Some(close_idx) = after_open.find(']') {
                out.push_str(&after_open[..close_idx]);
                rest = &after_open[close_idx + 1..];
                continue;
            }
            out.push('[');
            rest = after_open;
            continue;
        }

        let month_idx = dt.month.saturating_sub(1).min(11) as usize;
        let day_idx = (dt.weekday_sun0 % 7) as usize;
        let hour12 = match dt.hour % 12 {
            0 => 12,
            h => h,
        };
        let quarter = ((dt.month.saturating_sub(1)) / 3) + 1;

        if let Some(next) = rest.strip_prefix("YYYY") {
            out.push_str(&format!("{:04}", dt.year));
            rest = next;
        } else if let Some(next) = rest.strip_prefix("GGGG") {
            let (iso_year, _) = iso_week_year_and_number(dt.year, dt.month, dt.day);
            out.push_str(&format!("{iso_year:04}"));
            rest = next;
        } else if let Some(next) = rest.strip_prefix("MMMM") {
            out.push_str(MONTHS_FULL[month_idx]);
            rest = next;
        } else if let Some(next) = rest.strip_prefix("dddd") {
            out.push_str(DAYS_FULL[day_idx]);
            rest = next;
        } else if let Some(next) = rest.strip_prefix("MMM") {
            out.push_str(MONTHS_SHORT[month_idx]);
            rest = next;
        } else if let Some(next) = rest.strip_prefix("ddd") {
            out.push_str(DAYS_SHORT[day_idx]);
            rest = next;
        } else if let Some(next) = rest.strip_prefix("YY") {
            out.push_str(&format!("{:02}", dt.year.rem_euclid(100)));
            rest = next;
        } else if let Some(next) = rest.strip_prefix("MM") {
            out.push_str(&format!("{:02}", dt.month));
            rest = next;
        } else if let Some(next) = rest.strip_prefix("DD") {
            out.push_str(&format!("{:02}", dt.day));
            rest = next;
        } else if let Some(next) = rest.strip_prefix("dd") {
            out.push_str(DAYS_MIN[day_idx]);
            rest = next;
        } else if let Some(next) = rest.strip_prefix("WW") {
            let (_, iso_week) = iso_week_year_and_number(dt.year, dt.month, dt.day);
            out.push_str(&format!("{iso_week:02}"));
            rest = next;
        } else if let Some(next) = rest.strip_prefix("HH") {
            out.push_str(&format!("{:02}", dt.hour));
            rest = next;
        } else if let Some(next) = rest.strip_prefix("hh") {
            out.push_str(&format!("{hour12:02}"));
            rest = next;
        } else if let Some(next) = rest.strip_prefix("mm") {
            out.push_str(&format!("{:02}", dt.minute));
            rest = next;
        } else if let Some(next) = rest.strip_prefix("ss") {
            out.push_str(&format!("{:02}", dt.second));
            rest = next;
        } else if let Some(next) = rest.strip_prefix('M') {
            out.push_str(&dt.month.to_string());
            rest = next;
        } else if let Some(next) = rest.strip_prefix('D') {
            out.push_str(&dt.day.to_string());
            rest = next;
        } else if let Some(next) = rest.strip_prefix('W') {
            let (_, iso_week) = iso_week_year_and_number(dt.year, dt.month, dt.day);
            out.push_str(&iso_week.to_string());
            rest = next;
        } else if let Some(next) = rest.strip_prefix('Q') {
            out.push_str(&quarter.to_string());
            rest = next;
        } else if let Some(next) = rest.strip_prefix('H') {
            out.push_str(&dt.hour.to_string());
            rest = next;
        } else if let Some(next) = rest.strip_prefix('h') {
            out.push_str(&hour12.to_string());
            rest = next;
        } else if let Some(next) = rest.strip_prefix('m') {
            out.push_str(&dt.minute.to_string());
            rest = next;
        } else if let Some(next) = rest.strip_prefix('s') {
            out.push_str(&dt.second.to_string());
            rest = next;
        } else if let Some(next) = rest.strip_prefix('A') {
            out.push_str(if dt.hour < 12 { "AM" } else { "PM" });
            rest = next;
        } else if let Some(next) = rest.strip_prefix('a') {
            out.push_str(if dt.hour < 12 { "am" } else { "pm" });
            rest = next;
        } else {
            let ch = rest.chars().next().unwrap();
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    out
}

fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year as i32, m as u32, d as u32)
}

fn iso_week_year_and_number(year: i32, month: u32, day: u32) -> (i32, u32) {
    let days = days_from_civil(year, month, day);
    // 1970-01-01 was Thursday (ISO dow = 4).
    let iso_dow = (days + 3).rem_euclid(7) + 1;
    let thu_days = days + (4 - iso_dow);
    let (iso_year, _, _) = civil_from_days(thu_days);
    let jan4 = days_from_civil(iso_year, 1, 4);
    let week1_mon = jan4 - (jan4 + 3).rem_euclid(7);
    let week = ((days - week1_mon) / 7) + 1;
    (iso_year, week as u32)
}

/// Resolves epoch milliseconds into local system civil date/time directly via OS libc/Win32
/// thread-safe localtime APIs (zero SQLite instances or heap allocations), falling back to UTC.
fn local_datetime_from_epoch_ms(epoch_ms: u64) -> LocalDateTime {
    os_local_datetime_from_epoch_ms(epoch_ms)
        .unwrap_or_else(|| utc_datetime_from_epoch_ms(epoch_ms))
}

#[cfg(all(unix, target_pointer_width = "64"))]
fn os_local_datetime_from_epoch_ms(epoch_ms: u64) -> Option<LocalDateTime> {
    use std::ffi::c_int;

    #[repr(C)]
    struct PosixTm {
        tm_sec: c_int,
        tm_min: c_int,
        tm_hour: c_int,
        tm_mday: c_int,
        tm_mon: c_int,
        tm_year: c_int,
        tm_wday: c_int,
        tm_yday: c_int,
        tm_isdst: c_int,
        // Generous trailing padding for platform extensions (`tm_gmtoff`, `tm_zone`).
        _pad: [u64; 4],
    }

    unsafe extern "C" {
        fn localtime_r(timep: *const i64, result: *mut PosixTm) -> *mut PosixTm;
    }

    let secs = (epoch_ms / 1000) as i64;
    let mut tm = PosixTm {
        tm_sec: 0,
        tm_min: 0,
        tm_hour: 0,
        tm_mday: 1,
        tm_mon: 0,
        tm_year: 0,
        tm_wday: 0,
        tm_yday: 0,
        tm_isdst: 0,
        _pad: [0; 4],
    };
    let ptr = unsafe { localtime_r(&secs, &mut tm) };
    if ptr.is_null() {
        return None;
    }
    Some(LocalDateTime {
        year: 1900 + tm.tm_year,
        month: (tm.tm_mon + 1).max(1) as u32,
        day: tm.tm_mday.max(1) as u32,
        hour: tm.tm_hour.clamp(0, 23) as u32,
        minute: tm.tm_min.clamp(0, 59) as u32,
        second: tm.tm_sec.clamp(0, 59) as u32,
        weekday_sun0: tm.tm_wday.rem_euclid(7) as u32,
    })
}

#[cfg(windows)]
fn os_local_datetime_from_epoch_ms(epoch_ms: u64) -> Option<LocalDateTime> {
    #[repr(C)]
    struct SystemTimeWin {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SystemTimeToTzSpecificLocalTime(
            lp_time_zone_information: *const std::ffi::c_void,
            lp_universal_time: *const SystemTimeWin,
            lp_local_time: *mut SystemTimeWin,
        ) -> i32;
    }

    let utc = utc_datetime_from_epoch_ms(epoch_ms);
    let utc_win = SystemTimeWin {
        year: u16::try_from(utc.year).ok()?,
        month: utc.month as u16,
        day_of_week: utc.weekday_sun0 as u16,
        day: utc.day as u16,
        hour: utc.hour as u16,
        minute: utc.minute as u16,
        second: utc.second as u16,
        milliseconds: (epoch_ms % 1000) as u16,
    };
    let mut local_win = SystemTimeWin {
        year: 0,
        month: 0,
        day_of_week: 0,
        day: 0,
        hour: 0,
        minute: 0,
        second: 0,
        milliseconds: 0,
    };
    let ok = unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc_win, &mut local_win) };
    if ok == 0 {
        return None;
    }
    Some(LocalDateTime {
        year: i32::from(local_win.year),
        month: u32::from(local_win.month).max(1),
        day: u32::from(local_win.day).max(1),
        hour: u32::from(local_win.hour),
        minute: u32::from(local_win.minute),
        second: u32::from(local_win.second),
        weekday_sun0: u32::from(local_win.day_of_week) % 7,
    })
}

#[cfg(not(any(all(unix, target_pointer_width = "64"), windows)))]
fn os_local_datetime_from_epoch_ms(_epoch_ms: u64) -> Option<LocalDateTime> {
    None
}

fn utc_datetime_from_epoch_ms(epoch_ms: u64) -> LocalDateTime {
    let total_secs = (epoch_ms / 1000) as i64;
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let hour = (secs_of_day / 3_600) as u32;
    let minute = ((secs_of_day % 3_600) / 60) as u32;
    let second = (secs_of_day % 60) as u32;
    let (year, month, day) = civil_from_days(days);
    // 1970-01-01 was Thursday (Sunday=0 -> 4).
    let weekday_sun0 = (days + 4).rem_euclid(7) as u32;
    LocalDateTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
        weekday_sun0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn moment_formatter_and_template_variables_work_accurately() {
        let dt = LocalDateTime {
            year: 2026,
            month: 12,
            day: 19,
            hour: 11,
            minute: 45,
            second: 7,
            weekday_sun0: 6, // Saturday
        };
        assert_eq!(
            format_moment_pattern("YYYY/YYYY-MM-DD", &dt),
            "2026/2026-12-19"
        );
        assert_eq!(
            format_moment_pattern("[Daily]/GGGG/[W]WW/YYYY-MM-DD ddd", &dt),
            "Daily/2026/W51/2026-12-19 Sat"
        );
        assert_eq!(
            substitute_obsidian_template_vars(DEFAULT_DAILY_NOTE_TEMPLATE, "2026-12-19", &dt),
            "---\ncreated: \"2026-12-19\"\ntags:\n  - Daily\n---\n"
        );
        assert_eq!(
            substitute_obsidian_template_vars(
                "# {{title}} ({{date:YYYY/MM/DD}} {{time}})\n",
                "2026-12-19",
                &dt
            ),
            "# 2026-12-19 (2026/12/19 11:45)\n"
        );
    }

    #[test]
    fn capture_routes_to_daily_notes_config_or_default_with_template_fallback() {
        let vault_dir = TempDir::new().unwrap();
        let cache_dir = TempDir::new().unwrap();
        let prof = ResolvedVaultProfile::from_vault_root_with_cache_override(
            vault_dir.path(),
            Some(cache_dir.path()),
        )
        .unwrap();

        // 1. Without `.obsidian/daily-notes.json`: defaults to `Daily/<YYYY>/<YYYY-MM-DD>.md` + built-in template.
        let fixed_ms = 1_797_651_900_000u64; // 2026-12-19 UTC/local
        let dt = local_datetime_from_epoch_ms(fixed_ms);
        let expected_default = format!(
            "Daily/{:04}/{:04}-{:02}-{:02}.md",
            dt.year, dt.year, dt.month, dt.day
        );
        let expected_date = format!("{:04}-{:02}-{:02}", dt.year, dt.month, dt.day);

        let first = append_capture_at(
            &prof,
            &CaptureInput {
                text: "First flash note".to_string(),
                target_file: None,
                gates: WriteGateFlags::default(),
            },
            fixed_ms,
        )
        .unwrap();
        assert_eq!(first.rel_path, expected_default);
        assert_eq!(first.appended_line, "First flash note");
        let content1 = fs::read_to_string(vault_dir.path().join(&expected_default)).unwrap();
        assert_eq!(
            content1,
            format!("---\ncreated: \"{expected_date}\"\ntags:\n  - Daily\n---\nFirst flash note\n")
        );

        // Second capture on the same day appends directly on a new line without duplicating template!
        let second = append_capture_at(
            &prof,
            &CaptureInput {
                text: "Second flash note\nSecond line".to_string(),
                target_file: None,
                gates: WriteGateFlags::default(),
            },
            fixed_ms + 60_000,
        )
        .unwrap();
        assert_eq!(second.rel_path, expected_default);
        let content2 = fs::read_to_string(vault_dir.path().join(&expected_default)).unwrap();
        assert_eq!(
            content2,
            format!(
                "---\ncreated: \"{expected_date}\"\ntags:\n  - Daily\n---\nFirst flash note\nSecond flash note\nSecond line\n"
            )
        );

        // 2. With `.obsidian/daily-notes.json` (custom folder, format, and template):
        fs::create_dir_all(vault_dir.path().join(".obsidian")).unwrap();
        fs::create_dir_all(vault_dir.path().join("Templates")).unwrap();
        fs::write(
            vault_dir.path().join("Templates/Daily.md"),
            "---\ndate: \"{{date}}\"\ntitle: \"{{title}}\"\n---\n## Captures\n",
        )
        .unwrap();
        fs::write(
            vault_dir.path().join(".obsidian/daily-notes.json"),
            r#"{"folder":"Journal","format":"YYYY/MM/YYYY-MM-DD","template":"Templates/Daily"}"#,
        )
        .unwrap();

        let expected_custom = format!(
            "Journal/{:04}/{:02}/{:04}-{:02}-{:02}.md",
            dt.year, dt.month, dt.year, dt.month, dt.day
        );
        let third = append_capture_at(
            &prof,
            &CaptureInput {
                text: "Custom template capture".to_string(),
                target_file: None,
                gates: WriteGateFlags::default(),
            },
            fixed_ms,
        )
        .unwrap();
        assert_eq!(third.rel_path, expected_custom);
        let content3 = fs::read_to_string(vault_dir.path().join(&expected_custom)).unwrap();
        assert_eq!(
            content3,
            format!(
                "---\ndate: \"{expected_date}\"\ntitle: \"{expected_date}\"\n---\n## Captures\nCustom template capture\n"
            )
        );

        // 3. `.obsidian/daily-notes.json` with missing/empty template falls back to built-in template.
        fs::write(
            vault_dir.path().join(".obsidian/daily-notes.json"),
            r#"{"folder":"Logs","format":"YYYY-MM-DD","template":"Templates/Missing"}"#,
        )
        .unwrap();
        let expected_logs = format!("Logs/{expected_date}.md");
        let fourth = append_capture_at(
            &prof,
            &CaptureInput {
                text: "Fallback template capture".to_string(),
                target_file: None,
                gates: WriteGateFlags::default(),
            },
            fixed_ms,
        )
        .unwrap();
        assert_eq!(fourth.rel_path, expected_logs);
        let content4 = fs::read_to_string(vault_dir.path().join(&expected_logs)).unwrap();
        assert_eq!(
            content4,
            format!(
                "---\ncreated: \"{expected_date}\"\ntags:\n  - Daily\n---\nFallback template capture\n"
            )
        );
    }

    #[test]
    fn render_new_note_markdown_has_no_blank_line_after_frontmatter() {
        let rendered = render_new_note_markdown(
            &["Alias One".to_string()],
            Some("Brief definition"),
            &["Core Concept".to_string()],
            Some("Body starts right below frontmatter."),
        )
        .unwrap();
        assert_eq!(
            rendered,
            "---\naliases:\n  - \"Alias One\"\ndescription: \"Brief definition\"\ncategories:\n  - \"[[Core Concept]]\"\n---\nBody starts right below frontmatter.\n"
        );
    }
}
