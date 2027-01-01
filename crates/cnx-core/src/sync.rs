use crate::autolink::{ProseSegmentSlice, extract_segment_implicit_mentions};
use crate::frontmatter::{CategoryLink, FrontmatterDiagnostic, parse_frontmatter};
use crate::lexicon::ConceptLexicon;
use crate::normalize::fold_str;
use crate::ofm::{
    LinkOccurrenceKind, ParsedWikilinkTarget, ScannedWikilink, SubpathKind, parse_wikilink_target,
    scan_ofm,
};
use crate::path_bridge::normalize_vault_rel_path;
use crate::profile::ResolvedVaultProfile;
use crate::resolver::{
    LinkResolution, NoteSymbol, ResolutionKind, SymbolLookup, VaultSymbolTable, basename_stem,
    extract_folded_link_basename, extract_folded_target_identity, resolve_wikilink_with,
    verify_subpath_sets,
};
use crate::segment::{StructuralSegment, slice_segments};
use crate::store::{
    SnapshotMeta, StoreError, SyncLockGuard, acquire_sync_lock, claim_dirty_rel_paths_under_lock,
    clear_claimed_dirty_rel_paths_under_lock, delete_segments_and_fts_for_note, load_shadow_set,
    now_epoch_ms, open_store_readwrite, read_internal_meta_opt, reset_all_index_tables,
    try_acquire_sync_lock, write_internal_meta,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, params_from_iter};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const LEXICON_CACHE_CAPACITY: usize = 32;
static LEXICON_GEN_NONCE: AtomicU64 = AtomicU64::new(1);
static LEXICON_CACHE_HITS: AtomicU64 = AtomicU64::new(0);

struct CachedLexiconEntry {
    canonical_key: String,
    lexicon_generation: u64,
    autolink_cfg_sig: String,
    lexicon: Arc<ConceptLexicon>,
    hits: u64,
}

fn lexicon_cache() -> &'static Mutex<VecDeque<CachedLexiconEntry>> {
    static CACHE: OnceLock<Mutex<VecDeque<CachedLexiconEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(VecDeque::with_capacity(LEXICON_CACHE_CAPACITY)))
}

fn lookup_cached_lexicon(
    canonical_key: &str,
    lexicon_generation: u64,
    autolink_cfg_sig: &str,
) -> Option<Arc<ConceptLexicon>> {
    if lexicon_generation == 0 {
        return None;
    }
    let mut guard = lexicon_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let pos = guard.iter().position(|e| {
        e.lexicon_generation == lexicon_generation
            && e.canonical_key == canonical_key
            && e.autolink_cfg_sig == autolink_cfg_sig
    })?;
    let mut entry = guard.remove(pos)?;
    entry.hits = entry.hits.saturating_add(1);
    let lex = Arc::clone(&entry.lexicon);
    guard.push_front(entry);
    LEXICON_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
    Some(lex)
}

fn store_cached_lexicon(
    canonical_key: &str,
    lexicon_generation: u64,
    autolink_cfg_sig: &str,
    lexicon: Arc<ConceptLexicon>,
) {
    if lexicon_generation == 0 {
        return;
    }
    let mut guard = lexicon_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let prev_hits = guard
        .iter()
        .find(|e| e.canonical_key == canonical_key)
        .map_or(0, |e| e.hits);
    guard.retain(|e| e.canonical_key != canonical_key);
    if guard.len() >= LEXICON_CACHE_CAPACITY {
        guard.pop_back();
    }
    guard.push_front(CachedLexiconEntry {
        canonical_key: canonical_key.to_string(),
        lexicon_generation,
        autolink_cfg_sig: autolink_cfg_sig.to_string(),
        lexicon,
        hits: prev_hits,
    });
}

fn fresh_lexicon_generation(prev_lexicon_gen: u64) -> u64 {
    let seq = LEXICON_GEN_NONCE.fetch_add(1, Ordering::Relaxed) & 0xFF;
    let pid = u64::from(std::process::id()) & 0xFF;
    let stamped = (now_epoch_ms() << 16) | (pid << 8) | seq;
    prev_lexicon_gen.saturating_add(1).max(stamped).max(1)
}

#[doc(hidden)]
pub fn lexicon_cache_hits() -> u64 {
    LEXICON_CACHE_HITS.load(Ordering::Relaxed)
}

#[doc(hidden)]
pub fn lexicon_cache_hits_for(canonical_key: &str) -> u64 {
    let guard = lexicon_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    guard
        .iter()
        .find(|e| e.canonical_key == canonical_key)
        .map_or(0, |e| e.hits)
}

/// Hard safety cap (16 MiB) preventing multi-hundred-MB files from exhausting process memory.
pub const MAX_NOTE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Default)]
pub struct SyncOptions {
    pub rebuild: bool,
    pub verify_hash: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncOutcome {
    pub meta: SnapshotMeta,
    pub added_notes: usize,
    pub updated_notes: usize,
    pub removed_notes: usize,
    pub unchanged_notes: usize,
    pub panicked_notes: usize,
    pub reindexed_lexicon: bool,
    pub scope_warnings: Vec<String>,
    pub elapsed_ms: u64,
}

struct ParsedNoteFacts {
    rel_path: String,
    folded_rel_path: String,
    title: String,
    folded_title: String,
    file_size: i64,
    mtime_ns: i64,
    file_blake3: String,
    is_corpus_only: bool,
    fm_corpus_only: bool,
    description: Option<String>,
    definition_summary: String,
    folded_definition: String,
    aliases: Vec<String>,
    folded_aliases: Vec<String>,
    categories: Vec<CategoryLink>,
    plain_categories: Vec<String>,
    heading_anchors_json: String,
    block_ids_json: String,
    wikilinks: Vec<ScannedWikilink>,
    protected_spans_json: String,
    diagnostics_json: String,
    segments: Vec<StructuralSegment>,
}

enum DiscoveryMode<'a> {
    FullWalk(SyncOptions),
    TargetedPaths(&'a [String]),
}

struct DiscoveryOutput {
    upserts: Vec<ParsedNoteFacts>,
    touched_mtimes: Vec<(String, i64)>,
    removed_notes: Vec<String>,
    unchanged_count: usize,
    panicked_notes: usize,
    added_shadows: BTreeSet<String>,
    removed_shadows: BTreeSet<String>,
    scope_warnings: Vec<String>,
    is_full_rebuild: bool,
}

struct OldNoteSymbolDigest {
    folded_title: String,
    is_corpus_only: bool,
    heading_anchors_json: String,
    block_ids_json: String,
    folded_aliases: Vec<String>,
}

type ExistingFileSignatures = HashMap<String, (i64, i64, String, bool, bool)>;

pub(crate) const ANY_DEPTH_IGNORED_DIRS: &[&str] = &[
    ".agents",
    ".claude",
    ".obsidian",
    ".trash",
    ".git",
    ".vscode",
    ".jekyll-obsidian-cache",
    "node_modules",
    ".venv",
    "__pycache__",
    "BundleArtifacts",
];

const ROOT_ONLY_IGNORED_DIRS: &[&str] = &[
    "target",
    "build",
    "dist",
    "out",
    "vendor",
    ".references",
    ".local",
    ".github",
    ".cache",
];

const NESTED_BUILD_ARTIFACT_DIRS: &[&str] = &["target", "build", "dist", "obj", "bin", "out"];

/// Synchronizes the vault into the per-OS local SQLite WAL store.
/// Filesystem traversal and Markdown parsing execute outside the SQLite write transaction under
/// `refresh.lock` so concurrent readers never stall on filesystem I/O.
pub fn sync_vault(
    profile: &ResolvedVaultProfile,
    opts: SyncOptions,
) -> Result<SyncOutcome, StoreError> {
    run_sync(profile, DiscoveryMode::FullWalk(opts))
}

/// Synchronizes a known set of mutated vault-relative paths (plus any deferred `dirty_paths.log`
/// entries) using the same discovery and transactional invalidation rules as `sync_vault`.
pub fn sync_paths(
    profile: &ResolvedVaultProfile,
    changed_rel_paths: &[String],
) -> Result<SyncOutcome, StoreError> {
    let lock_guard = acquire_sync_lock(profile)?;
    run_sync_with_lock(
        profile,
        DiscoveryMode::TargetedPaths(changed_rel_paths),
        lock_guard,
    )
}

/// Opportunistically drains deferred `dirty_paths.log` entries without blocking if another
/// sync or write transaction currently holds `refresh.lock`.
pub fn try_sync_dirty_paths_nonblocking(
    profile: &ResolvedVaultProfile,
) -> Result<bool, StoreError> {
    try_sync_paths_nonblocking(profile, &[])
}

/// Synchronizes a known set of mutated vault-relative paths while the caller already holds
/// `refresh.lock`, eliminating lock drop/re-acquire races after controlled writes.
pub(crate) fn run_sync_paths_holding_lock(
    profile: &ResolvedVaultProfile,
    changed_rel_paths: &[String],
    lock_guard: SyncLockGuard,
) -> Result<SyncOutcome, StoreError> {
    run_sync_with_lock(
        profile,
        DiscoveryMode::TargetedPaths(changed_rel_paths),
        lock_guard,
    )
}

/// Non-blocking targeted path synchronization used by latency-critical hover previews:
/// returns `Ok(false)` immediately instead of stalling 10s when another writer holds `refresh.lock`.
pub fn try_sync_paths_nonblocking(
    profile: &ResolvedVaultProfile,
    changed_rel_paths: &[String],
) -> Result<bool, StoreError> {
    let Some(lock_guard) = try_acquire_sync_lock(profile)? else {
        return Ok(false);
    };
    run_sync_with_lock(
        profile,
        DiscoveryMode::TargetedPaths(changed_rel_paths),
        lock_guard,
    )?;
    Ok(true)
}

fn run_sync(
    profile: &ResolvedVaultProfile,
    mode: DiscoveryMode<'_>,
) -> Result<SyncOutcome, StoreError> {
    let lock_guard = acquire_sync_lock(profile)?;
    run_sync_with_lock(profile, mode, lock_guard)
}

fn run_sync_with_lock(
    profile: &ResolvedVaultProfile,
    mode: DiscoveryMode<'_>,
    _lock_guard: SyncLockGuard,
) -> Result<SyncOutcome, StoreError> {
    let started = Instant::now();
    let claimed_dirty = claim_dirty_rel_paths_under_lock(profile)?;

    let mut conn = open_store_readwrite(profile)?;

    let rebuild_requested = matches!(mode, DiscoveryMode::FullWalk(opts) if opts.rebuild);
    let prev_meta = match read_internal_meta_opt(&conn, profile) {
        Ok(meta) => meta,
        Err(StoreError::CorruptMetadata { .. } | StoreError::SchemaVersionMismatch { .. }) => None,
        Err(err) => return Err(err),
    };

    let merged_targeted: Vec<String> = match mode {
        DiscoveryMode::TargetedPaths(paths) => {
            let mut combined = Vec::with_capacity(paths.len() + claimed_dirty.len());
            combined.extend(paths.iter().cloned());
            combined.extend(claimed_dirty);
            combined
        }
        DiscoveryMode::FullWalk(_) => Vec::new(),
    };

    let effective_full_opts = match mode {
        DiscoveryMode::FullWalk(opts) => Some(opts),
        DiscoveryMode::TargetedPaths(_) if prev_meta.is_none() => Some(SyncOptions::default()),
        DiscoveryMode::TargetedPaths(_) => None,
    };

    let is_full_rebuild = rebuild_requested || prev_meta.is_none();

    if effective_full_opts.is_none()
        && merged_targeted.is_empty()
        && let Some(ref prev) = prev_meta
    {
        let note_count: usize = conn
            .query_row("SELECT COUNT(*) FROM notes", [], |r| {
                Ok(r.get::<_, i64>(0)? as usize)
            })
            .unwrap_or(0);
        clear_claimed_dirty_rel_paths_under_lock(profile)?;
        return Ok(SyncOutcome {
            meta: prev.public.clone(),
            added_notes: 0,
            updated_notes: 0,
            removed_notes: 0,
            unchanged_notes: note_count,
            panicked_notes: 0,
            reindexed_lexicon: false,
            scope_warnings: Vec::new(),
            elapsed_ms: started.elapsed().as_millis() as u64,
        });
    }

    let discovery = match effective_full_opts {
        Some(opts) => {
            let existing_files = if is_full_rebuild {
                HashMap::new()
            } else {
                load_existing_file_signatures(&conn)?
            };
            let prev_shadows = if is_full_rebuild {
                BTreeSet::new()
            } else {
                load_shadow_set(&conn)?
            };
            discover_full_walk(
                profile,
                &existing_files,
                &prev_shadows,
                opts,
                is_full_rebuild,
            )?
        }
        None => {
            let mut normalized_targets: Vec<String> = merged_targeted
                .iter()
                .filter_map(|p| normalize_vault_rel_path(p))
                .filter(|p| p.to_ascii_lowercase().ends_with(".md"))
                .collect();
            normalized_targets.sort();
            normalized_targets.dedup();

            let total_existing: usize = conn
                .query_row("SELECT COUNT(*) FROM notes", [], |r| {
                    Ok(r.get::<_, i64>(0)? as usize)
                })
                .unwrap_or(0);
            let existing_files = load_targeted_file_signatures(&conn, &normalized_targets)?;
            let prev_shadows = load_targeted_shadow_set(&conn, &normalized_targets)?;
            discover_targeted_paths(
                profile,
                &existing_files,
                &prev_shadows,
                total_existing,
                &normalized_targets,
            )?
        }
    };

    let current_cfg_sig = profile.autolink.serialized_key();
    let shadows_changed =
        !discovery.added_shadows.is_empty() || !discovery.removed_shadows.is_empty();

    // Only a true no-op can reuse the snapshot token. A touch changes the
    // switcher's mtime ordering even if no Markdown needs to be parsed.
    if !discovery.is_full_rebuild
        && discovery.touched_mtimes.is_empty()
        && discovery.upserts.is_empty()
        && discovery.removed_notes.is_empty()
        && !shadows_changed
        && let Some(ref prev) = prev_meta
        && prev.autolink_cfg_sig == current_cfg_sig
    {
        clear_claimed_dirty_rel_paths_under_lock(profile)?;
        return Ok(SyncOutcome {
            meta: prev.public.clone(),
            added_notes: 0,
            updated_notes: 0,
            removed_notes: 0,
            unchanged_notes: discovery.unchanged_count,
            panicked_notes: discovery.panicked_notes,
            reindexed_lexicon: false,
            scope_warnings: discovery.scope_warnings,
            elapsed_ms: started.elapsed().as_millis() as u64,
        });
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    if discovery.is_full_rebuild {
        reset_all_index_tables(&tx)?;
    }

    let mut dirty_link_basenames: HashSet<String> = HashSet::new();
    let mut degree_dirty_targets: HashSet<String> = HashSet::new();
    let mut lexicon_symbols_changed = discovery.is_full_rebuild || shadows_changed;

    if !discovery.is_full_rebuild {
        for rem_path in &discovery.removed_notes {
            collect_outgoing_resolved_targets(&tx, rem_path, &mut degree_dirty_targets)?;
            if let Some(old) = load_old_note_digest(&tx, rem_path)? {
                dirty_link_basenames.insert(old.folded_title);
                dirty_link_basenames.extend(old.folded_aliases);
                if !old.is_corpus_only {
                    lexicon_symbols_changed = true;
                }
            }
        }
        for sh in discovery
            .added_shadows
            .iter()
            .chain(discovery.removed_shadows.iter())
        {
            dirty_link_basenames.insert(fold_str(basename_stem(sh)));
        }
    }

    if !discovery.touched_mtimes.is_empty() {
        let mut upd_mt = tx.prepare_cached("UPDATE notes SET mtime_ns = ?1 WHERE rel_path = ?2")?;
        for (rel_path, mtime_ns) in &discovery.touched_mtimes {
            upd_mt.execute(params![mtime_ns, rel_path])?;
        }
    }

    if !discovery.removed_notes.is_empty() {
        let mut del_mentions =
            tx.prepare_cached("DELETE FROM implicit_mentions WHERE source_rel_path = ?1")?;
        let mut del_links = tx.prepare_cached("DELETE FROM links WHERE source_rel_path = ?1")?;
        let mut del_note = tx.prepare_cached("DELETE FROM notes WHERE rel_path = ?1")?;
        for rem in &discovery.removed_notes {
            del_mentions.execute([rem])?;
            del_links.execute([rem])?;
            delete_segments_and_fts_for_note(&tx, rem)?;
            del_note.execute([rem])?;
        }
    }

    let mut added_notes = 0usize;
    let mut updated_notes = 0usize;
    let removed_notes = discovery.removed_notes.len();
    let mut changed_note_paths: HashSet<String> = HashSet::new();

    for facts in &discovery.upserts {
        if !discovery.is_full_rebuild {
            collect_outgoing_resolved_targets(&tx, &facts.rel_path, &mut degree_dirty_targets)?;
            if let Some(old) = load_old_note_digest(&tx, &facts.rel_path)? {
                updated_notes += 1;
                if collect_updated_link_dirty_basenames(&old, facts, &mut dirty_link_basenames) {
                    lexicon_symbols_changed = true;
                }
            } else {
                added_notes += 1;
                dirty_link_basenames.insert(facts.folded_title.clone());
                dirty_link_basenames.extend(facts.folded_aliases.iter().cloned());
                if !facts.is_corpus_only {
                    lexicon_symbols_changed = true;
                }
            }
        } else {
            added_notes += 1;
        }

        changed_note_paths.insert(facts.rel_path.clone());
        degree_dirty_targets.insert(facts.rel_path.clone());
        upsert_note_segments_and_raw_links(&tx, facts)?;
    }

    if shadows_changed {
        if !discovery.removed_shadows.is_empty() {
            let mut del_sh = tx.prepare_cached("DELETE FROM shadow_files WHERE rel_path = ?1")?;
            for sh in &discovery.removed_shadows {
                del_sh.execute([sh])?;
            }
        }
        if !discovery.added_shadows.is_empty() {
            let mut ins_sh = tx.prepare_cached(
                "INSERT OR REPLACE INTO shadow_files (rel_path, folded_basename) VALUES (?1, ?2)",
            )?;
            for sh in &discovery.added_shadows {
                ins_sh.execute(params![sh, fold_str(basename_stem(sh))])?;
            }
        }
    }

    let cfg_changed = prev_meta
        .as_ref()
        .is_none_or(|m| m.autolink_cfg_sig != current_cfg_sig);
    if cfg_changed {
        lexicon_symbols_changed = true;
    }

    let symbols = lexicon_symbols_changed
        .then(|| load_symbol_table_from_db(&tx))
        .transpose()?;
    if let (true, Some(table)) = (discovery.is_full_rebuild, &symbols) {
        resolve_stored_links(&tx, table, None)?;
    } else {
        let mut sources = changed_note_paths.clone();
        let mut citing = tx.prepare_cached(
            "SELECT DISTINCT source_rel_path FROM links WHERE folded_basename = ?1",
        )?;
        for basename in dirty_link_basenames.iter().filter(|name| !name.is_empty()) {
            for row in citing.query_map([basename], |row| row.get::<_, String>(0))? {
                sources.insert(row?);
            }
        }
        // Upserts already recorded their previous targets. Referencing notes
        // that were not edited need both sides of the resolution change.
        for source in sources.difference(&changed_note_paths) {
            collect_outgoing_resolved_targets(&tx, source, &mut degree_dirty_targets)?;
        }
        if !sources.is_empty() {
            if let Some(table) = &symbols {
                resolve_stored_links(&tx, table, Some(&sources))?;
            } else {
                resolve_stored_links(&tx, &SqliteSymbolLookup::new(&tx), Some(&sources))?;
            }
            for source in &sources {
                collect_outgoing_resolved_targets(&tx, source, &mut degree_dirty_targets)?;
            }
        }
    }

    let prev_lexicon_gen = prev_meta.as_ref().map_or(0, |m| m.lexicon_generation);
    let mut lexicon_generation = prev_lexicon_gen;
    let reindexed_lexicon;
    if let Some(symbols) = &symbols {
        let lexicon = Arc::new(ConceptLexicon::build(symbols, &profile.autolink));

        let empty_terms = BTreeMap::new();
        let new_effective_terms = if profile.autolink.enabled {
            &lexicon.unambiguous_map
        } else {
            &empty_terms
        };

        let prev_lexicon_terms = if discovery.is_full_rebuild {
            BTreeMap::new()
        } else {
            load_lexicon_terms_map(&tx)?
        };
        let terms_changed = prev_lexicon_terms != *new_effective_terms;
        reindexed_lexicon = discovery.is_full_rebuild || terms_changed || cfg_changed;

        if discovery.is_full_rebuild {
            let all_notes: HashSet<String> = symbols.notes_by_rel_path.keys().cloned().collect();
            scan_and_store_implicit_mentions(&tx, &lexicon, &all_notes)?;
            replace_lexicon_terms_table(&tx, new_effective_terms)?;
            lexicon_generation = fresh_lexicon_generation(prev_lexicon_gen);
        } else if terms_changed || cfg_changed {
            let (delta_terms, removed_or_retargeted_targets) =
                diff_lexicon_maps(&prev_lexicon_terms, new_effective_terms);

            let large_delta = delta_terms.len() > 32
                || (!new_effective_terms.is_empty()
                    && delta_terms.len() * 4 > new_effective_terms.len());

            if large_delta {
                let all_notes: HashSet<String> =
                    symbols.notes_by_rel_path.keys().cloned().collect();
                scan_and_store_implicit_mentions(&tx, &lexicon, &all_notes)?;
            } else {
                let mut mentions_dirty_notes = changed_note_paths.clone();
                for term in &delta_terms {
                    for note_rel in find_notes_containing_folded_term(&tx, term)? {
                        mentions_dirty_notes.insert(note_rel);
                    }
                }
                if !removed_or_retargeted_targets.is_empty() {
                    let mut sel_prev_ment = tx.prepare_cached(
                        "SELECT DISTINCT source_rel_path FROM implicit_mentions WHERE target_rel_path = ?1",
                    )?;
                    for old_target in &removed_or_retargeted_targets {
                        let rows =
                            sel_prev_ment.query_map([old_target], |r| r.get::<_, String>(0))?;
                        for r in rows {
                            mentions_dirty_notes.insert(r?);
                        }
                    }
                }
                if !mentions_dirty_notes.is_empty() {
                    scan_and_store_implicit_mentions(&tx, &lexicon, &mentions_dirty_notes)?;
                }
            }
            replace_lexicon_terms_table(&tx, new_effective_terms)?;
            lexicon_generation = fresh_lexicon_generation(prev_lexicon_gen);
        } else {
            if lexicon_generation == 0 {
                lexicon_generation = fresh_lexicon_generation(0);
            }
            if !changed_note_paths.is_empty() {
                scan_and_store_implicit_mentions(&tx, &lexicon, &changed_note_paths)?;
            }
        }
        store_cached_lexicon(
            &profile.canonical_key,
            lexicon_generation,
            &current_cfg_sig,
            lexicon,
        );
    } else {
        reindexed_lexicon = false;
        let mut loaded_for_cache: Option<Arc<ConceptLexicon>> = None;
        if !changed_note_paths.is_empty() {
            let lexicon = match lookup_cached_lexicon(
                &profile.canonical_key,
                lexicon_generation,
                &current_cfg_sig,
            ) {
                Some(cached) => cached,
                None => {
                    let built = Arc::new(ConceptLexicon::from_unambiguous_map(
                        load_lexicon_terms_map(&tx)?,
                        profile.autolink.enabled,
                    ));
                    loaded_for_cache = Some(Arc::clone(&built));
                    built
                }
            };
            scan_and_store_implicit_mentions(&tx, &lexicon, &changed_note_paths)?;
        }
        if lexicon_generation == 0 {
            lexicon_generation = fresh_lexicon_generation(0);
        }
        if let Some(built) = loaded_for_cache {
            store_cached_lexicon(
                &profile.canonical_key,
                lexicon_generation,
                &current_cfg_sig,
                built,
            );
        }
    }

    refresh_persisted_inbound_degrees(&tx, discovery.is_full_rebuild, &degree_dirty_targets)?;

    let prev_index_gen = prev_meta.as_ref().map_or(0, |m| m.public.index_generation);
    let index_generation = prev_index_gen + 1;
    let committed_at_ms = now_epoch_ms();

    write_internal_meta(
        &tx,
        profile,
        index_generation,
        lexicon_generation,
        &current_cfg_sig,
        committed_at_ms,
    )?;

    tx.commit()?;
    clear_claimed_dirty_rel_paths_under_lock(profile)?;

    Ok(SyncOutcome {
        meta: SnapshotMeta {
            host_os: profile.host_os.as_str().to_string(),
            vault_id: profile.vault_id.clone(),
            index_generation,
            committed_at_ms,
        },
        added_notes,
        updated_notes,
        removed_notes,
        unchanged_notes: discovery.unchanged_count,
        panicked_notes: discovery.panicked_notes,
        reindexed_lexicon,
        scope_warnings: discovery.scope_warnings,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

fn is_dir_relevant_to_index_roots(profile: &ResolvedVaultProfile, dir_rel: &str) -> bool {
    if profile.is_within_index_roots(dir_rel) {
        return true;
    }
    let prefix = format!("{dir_rel}/");
    profile
        .index_roots
        .iter()
        .any(|r| r.is_empty() || r.starts_with(&prefix))
}

/// Targeted paths must respect every ancestor the recursive walk would skip.
pub(crate) fn should_ignore_rel_path(profile: &ResolvedVaultProfile, rel_path: &str) -> bool {
    let mut abs = profile.vault_root.clone();
    let mut end = 0;
    for (depth, seg) in rel_path.split('/').enumerate() {
        abs.push(seg);
        end += seg.len();
        if should_ignore_walk_child(profile, &rel_path[..end], seg, depth, &abs) {
            return true;
        }
        end += 1;
    }
    false
}

/// Single-segment ignore check used during recursive `discover_full_walk` (whose ancestor
/// directories were already validated on entry), avoiding redundant ancestor-path stat probes.
pub(crate) fn should_ignore_walk_child(
    profile: &ResolvedVaultProfile,
    child_rel: &str,
    seg: &str,
    depth: usize,
    child_abs: &Path,
) -> bool {
    if profile.is_excluded_by_glob(child_rel) {
        return true;
    }
    if ANY_DEPTH_IGNORED_DIRS.contains(&seg) {
        return true;
    }
    if depth == 0 && ROOT_ONLY_IGNORED_DIRS.contains(&seg) {
        return true;
    }
    if depth > 0 && NESTED_BUILD_ARTIFACT_DIRS.contains(&seg) {
        if !is_dir_relevant_to_index_roots(profile, child_rel) {
            return true;
        }
        if seg == "target"
            && (child_abs.join("CACHEDIR.TAG").is_file()
                || child_abs.join(".rustc_info.json").is_file())
        {
            return true;
        }
    }
    false
}

fn discover_full_walk(
    profile: &ResolvedVaultProfile,
    existing: &ExistingFileSignatures,
    prev_shadows: &BTreeSet<String>,
    opts: SyncOptions,
    is_full_rebuild: bool,
) -> Result<DiscoveryOutput, StoreError> {
    let mut discovered_indexed = BTreeSet::new();
    let mut discovered_shadows = BTreeSet::new();
    let mut scope_warnings = Vec::new();
    let mut upserts = Vec::new();
    let mut touched_mtimes = Vec::new();
    let mut unchanged_count = 0usize;

    let mut panicked_notes = 0usize;
    let stale_tmp_cutoff = SystemTime::now().checked_sub(Duration::from_secs(60));

    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    visited_dirs.insert(profile.vault_root.clone());
    // Stack item: `(abs_dir, rel_dir, is_symlink_branch)`. Real directories are pushed above symlink
    // branches so real canonical paths always take precedence over in-vault directory symlinks.
    let mut stack: Vec<(PathBuf, String, bool)> =
        vec![(profile.vault_root.clone(), String::new(), false)];

    while let Some((dir_abs, dir_rel, under_symlink)) = stack.pop() {
        let child_depth = if dir_rel.is_empty() {
            0
        } else {
            dir_rel.bytes().filter(|&b| b == b'/').count() + 1
        };
        let sweep_tmp_here = profile.is_within_write_roots(&dir_rel);
        let read_dir = match fs::read_dir(&dir_abs) {
            Ok(rd) => rd,
            Err(err) => {
                if dir_abs == profile.vault_root {
                    return Err(StoreError::Io {
                        path: dir_abs,
                        source: err,
                    });
                }
                scope_warnings.push(format!(
                    "unreadable directory skipped ({err}): {}",
                    dir_abs.display()
                ));
                let prefix = if dir_rel.is_empty() {
                    String::new()
                } else {
                    format!("{dir_rel}/")
                };
                for k in existing.keys() {
                    if (k == &dir_rel || (!prefix.is_empty() && k.starts_with(&prefix)))
                        && discovered_indexed.insert(k.clone())
                    {
                        unchanged_count += 1;
                    }
                }
                for s in prev_shadows {
                    if s == &dir_rel || (!prefix.is_empty() && s.starts_with(&prefix)) {
                        discovered_shadows.insert(s.clone());
                    }
                }
                continue;
            }
        };

        let mut entries: Vec<_> = read_dir.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());

        let mut real_subdirs: Vec<(PathBuf, String, bool)> = Vec::new();
        let mut symlink_subdirs: Vec<(PathBuf, String, bool)> = Vec::new();

        for entry in entries {
            let fname = entry.file_name();
            let fname_str = fname.to_string_lossy();
            if sweep_tmp_here
                && fname_str.starts_with('.')
                && fname_str.contains(".cnx-")
                && fname_str.ends_with(".tmp")
                && let Ok(meta) = entry.metadata()
                && meta.is_file()
            {
                let is_old = match (stale_tmp_cutoff, meta.modified().ok()) {
                    (Some(c), Some(m)) => m <= c,
                    _ => true,
                };
                if is_old {
                    let _ = fs::remove_file(entry.path());
                }
                continue;
            }
            let child_rel_raw = if dir_rel.is_empty() {
                fname_str.to_string()
            } else {
                format!("{dir_rel}/{fname_str}")
            };
            let Some(rel_path) = normalize_vault_rel_path(&child_rel_raw) else {
                continue;
            };
            let path = entry.path();
            if should_ignore_walk_child(profile, &rel_path, &fname_str, child_depth, &path) {
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };

            if ft.is_dir() {
                let canon_dir = if under_symlink {
                    match fs::canonicalize(&path) {
                        Ok(c) => c,
                        Err(_) => continue,
                    }
                } else {
                    path.clone()
                };
                if visited_dirs.insert(canon_dir) {
                    real_subdirs.push((path, rel_path, under_symlink));
                }
                continue;
            }

            if ft.is_symlink() {
                let Ok(canon) = fs::canonicalize(&path) else {
                    scope_warnings.push(format!("broken symlink ignored: {}", path.display()));
                    continue;
                };
                let Ok(canon_rel_os) = canon.strip_prefix(&profile.vault_root) else {
                    scope_warnings.push(format!(
                        "escaping symlink rejected: {} -> {}",
                        path.display(),
                        canon.display()
                    ));
                    continue;
                };
                let Some(canon_rel) = normalize_vault_rel_path(&canon_rel_os.to_string_lossy())
                else {
                    continue;
                };

                if canon.is_dir() {
                    if profile.is_within_index_roots(&rel_path)
                        && !profile.is_within_index_roots(&canon_rel)
                    {
                        scope_warnings.push(format!(
                            "symlink crossing index_roots boundary rejected: {rel_path}"
                        ));
                        continue;
                    }
                    // If the target directory is already inside `index_roots`, its real path will
                    // be walked directly — skip the directory alias cleanly without warning.
                    if profile.is_within_index_roots(&canon_rel) {
                        continue;
                    }
                    if visited_dirs.insert(canon) {
                        symlink_subdirs.push((path, rel_path, true));
                    }
                    continue;
                }

                if !fname_str.to_ascii_lowercase().ends_with(".md") {
                    continue;
                }
                if !profile.is_within_index_roots(&rel_path) {
                    discovered_shadows.insert(rel_path);
                    continue;
                }
                if !profile.is_within_index_roots(&canon_rel) {
                    scope_warnings.push(format!(
                        "symlink crossing index_roots boundary rejected: {rel_path}"
                    ));
                    continue;
                }
                if canon_rel != rel_path && !should_ignore_rel_path(profile, &canon_rel) {
                    scope_warnings.push(format!(
                        "in-vault file symlink skipped (canonical target '{canon_rel}' is already indexed): {rel_path}"
                    ));
                    continue;
                }

                inspect_markdown_candidate(
                    &canon,
                    rel_path,
                    profile,
                    existing,
                    opts,
                    is_full_rebuild,
                    &mut discovered_indexed,
                    &mut scope_warnings,
                    &mut upserts,
                    &mut touched_mtimes,
                    &mut unchanged_count,
                    &mut panicked_notes,
                )?;
                continue;
            }

            if !fname_str.to_ascii_lowercase().ends_with(".md") {
                continue;
            }
            if !profile.is_within_index_roots(&rel_path) {
                discovered_shadows.insert(rel_path);
                continue;
            }

            inspect_markdown_candidate(
                &path,
                rel_path,
                profile,
                existing,
                opts,
                is_full_rebuild,
                &mut discovered_indexed,
                &mut scope_warnings,
                &mut upserts,
                &mut touched_mtimes,
                &mut unchanged_count,
                &mut panicked_notes,
            )?;
        }

        // Push symlink subdirs first so real subdirs are popped (and visited) BEFORE symlink branches.
        for sub in symlink_subdirs.into_iter().rev() {
            stack.push(sub);
        }
        for sub in real_subdirs.into_iter().rev() {
            stack.push(sub);
        }
    }

    let removed_notes: Vec<String> = existing
        .keys()
        .filter(|k| !discovered_indexed.contains(*k))
        .cloned()
        .collect();

    let (added_shadows, removed_shadows) = if is_full_rebuild {
        (discovered_shadows, BTreeSet::new())
    } else {
        let added = discovered_shadows
            .difference(prev_shadows)
            .cloned()
            .collect();
        let removed = prev_shadows
            .difference(&discovered_shadows)
            .cloned()
            .collect();
        (added, removed)
    };

    Ok(DiscoveryOutput {
        upserts,
        touched_mtimes,
        removed_notes,
        unchanged_count,
        panicked_notes,
        added_shadows,
        removed_shadows,
        scope_warnings,
        is_full_rebuild,
    })
}

fn discover_targeted_paths(
    profile: &ResolvedVaultProfile,
    existing: &ExistingFileSignatures,
    prev_shadows: &BTreeSet<String>,
    total_existing_notes: usize,
    changed_rel_paths: &[String],
) -> Result<DiscoveryOutput, StoreError> {
    let mut seen = BTreeSet::new();
    let mut upserts = Vec::new();
    let mut touched_mtimes = Vec::new();
    let mut removed_notes = Vec::new();
    let mut added_shadows = BTreeSet::new();
    let mut removed_shadows = BTreeSet::new();
    let mut scope_warnings = Vec::new();
    let mut touched_existing = 0usize;
    let mut panicked_notes = 0usize;

    for raw_rel in changed_rel_paths {
        let Some(rel_path) = normalize_vault_rel_path(raw_rel) else {
            continue;
        };
        if !rel_path.to_ascii_lowercase().ends_with(".md") || !seen.insert(rel_path.clone()) {
            continue;
        }
        if should_ignore_rel_path(profile, &rel_path) {
            if existing.contains_key(&rel_path) {
                removed_notes.push(rel_path);
                touched_existing += 1;
            } else if prev_shadows.contains(&rel_path) {
                removed_shadows.insert(rel_path);
            }
            continue;
        }

        let full = profile.vault_root.join(&rel_path);
        let Ok(sym) = fs::symlink_metadata(&full) else {
            if profile.is_within_index_roots(&rel_path) {
                if existing.contains_key(&rel_path) {
                    removed_notes.push(rel_path);
                    touched_existing += 1;
                }
            } else if prev_shadows.contains(&rel_path) {
                removed_shadows.insert(rel_path);
            }
            continue;
        };

        let read_target = if sym.file_type().is_symlink() {
            let Ok(canon) = fs::canonicalize(&full) else {
                scope_warnings.push(format!("broken symlink ignored: {}", full.display()));
                if existing.contains_key(&rel_path) {
                    removed_notes.push(rel_path);
                    touched_existing += 1;
                }
                continue;
            };
            let Ok(canon_rel_os) = canon.strip_prefix(&profile.vault_root) else {
                scope_warnings.push(format!(
                    "escaping symlink rejected: {} -> {}",
                    full.display(),
                    canon.display()
                ));
                if existing.contains_key(&rel_path) {
                    removed_notes.push(rel_path);
                    touched_existing += 1;
                }
                continue;
            };
            let Some(canon_rel) = normalize_vault_rel_path(&canon_rel_os.to_string_lossy()) else {
                continue;
            };
            if !canon.is_file() {
                continue;
            }
            if profile.is_within_index_roots(&rel_path)
                && !profile.is_within_index_roots(&canon_rel)
            {
                scope_warnings.push(format!(
                    "symlink crossing index_roots boundary rejected: {rel_path}"
                ));
                if existing.contains_key(&rel_path) {
                    removed_notes.push(rel_path);
                    touched_existing += 1;
                }
                continue;
            }
            if profile.is_within_index_roots(&rel_path)
                && canon_rel != rel_path
                && !should_ignore_rel_path(profile, &canon_rel)
            {
                scope_warnings.push(format!(
                    "in-vault file symlink skipped (canonical target '{canon_rel}' is already indexed): {rel_path}"
                ));
                if existing.contains_key(&rel_path) {
                    removed_notes.push(rel_path);
                    touched_existing += 1;
                }
                continue;
            }
            canon
        } else if sym.is_file() {
            full
        } else {
            continue;
        };

        if !profile.is_within_index_roots(&rel_path) {
            if !prev_shadows.contains(&rel_path) {
                added_shadows.insert(rel_path);
            }
            continue;
        }

        let was_existing = existing.contains_key(&rel_path);
        let mut discovered_here = BTreeSet::new();
        let mut local_unchanged = 0usize;

        inspect_markdown_candidate(
            &read_target,
            rel_path.clone(),
            profile,
            existing,
            SyncOptions::default(),
            false,
            &mut discovered_here,
            &mut scope_warnings,
            &mut upserts,
            &mut touched_mtimes,
            &mut local_unchanged,
            &mut panicked_notes,
        )?;

        if was_existing {
            if discovered_here.contains(&rel_path) {
                if local_unchanged == 0 {
                    touched_existing += 1;
                }
            } else {
                removed_notes.push(rel_path);
                touched_existing += 1;
            }
        }
    }

    let unchanged_count = total_existing_notes.saturating_sub(touched_existing);

    Ok(DiscoveryOutput {
        upserts,
        touched_mtimes,
        removed_notes,
        unchanged_count,
        panicked_notes,
        added_shadows,
        removed_shadows,
        scope_warnings,
        is_full_rebuild: false,
    })
}

pub(crate) fn note_file_signature(meta: &fs::Metadata) -> (i64, i64) {
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0i64, |d| d.as_nanos().min(i64::MAX as u128) as i64);
    (meta.len() as i64, mtime_ns)
}

#[allow(clippy::too_many_arguments)]
fn inspect_markdown_candidate(
    read_path: &Path,
    rel_path: String,
    profile: &ResolvedVaultProfile,
    existing: &ExistingFileSignatures,
    opts: SyncOptions,
    is_full_rebuild: bool,
    discovered_indexed: &mut BTreeSet<String>,
    scope_warnings: &mut Vec<String>,
    upserts: &mut Vec<ParsedNoteFacts>,
    touched_mtimes: &mut Vec<(String, i64)>,
    unchanged_count: &mut usize,
    panicked_notes: &mut usize,
) -> Result<(), StoreError> {
    let Ok(meta) = fs::metadata(read_path) else {
        return Ok(());
    };
    if meta.len() > MAX_NOTE_BYTES {
        scope_warnings.push(format!(
            "oversized note skipped ({} bytes > {} byte limit): {rel_path}",
            meta.len(),
            MAX_NOTE_BYTES
        ));
        return Ok(());
    }

    let (file_size, mtime_ns) = note_file_signature(&meta);
    let glob_corpus_only = profile.is_corpus_only(&rel_path);

    if !is_full_rebuild
        && !opts.verify_hash
        && let Some(&(old_size, old_mtime, _, old_corpus, old_fm_corpus)) = existing.get(&rel_path)
        && old_size == file_size
        && old_mtime == mtime_ns
        && old_corpus == (glob_corpus_only || old_fm_corpus)
    {
        discovered_indexed.insert(rel_path);
        *unchanged_count += 1;
        return Ok(());
    }

    let bytes = match fs::read(read_path) {
        Ok(b) => b,
        Err(err) => {
            scope_warnings.push(format!("unreadable note skipped ({err}): {rel_path}"));
            if existing.contains_key(&rel_path) {
                discovered_indexed.insert(rel_path);
                *unchanged_count += 1;
            }
            return Ok(());
        }
    };
    discovered_indexed.insert(rel_path.clone());
    let file_blake3 = blake3::hash(&bytes).to_hex().to_string();

    if !is_full_rebuild
        && let Some(&(_, old_mtime, ref old_hash, old_corpus, old_fm_corpus)) =
            existing.get(&rel_path)
        && old_hash == &file_blake3
        && old_corpus == (glob_corpus_only || old_fm_corpus)
    {
        if old_mtime != mtime_ns {
            touched_mtimes.push((rel_path, mtime_ns));
        }
        *unchanged_count += 1;
        return Ok(());
    }

    let facts = match String::from_utf8(bytes) {
        Ok(raw_content) => {
            let rel_for_panic = rel_path.clone();
            let hash_for_panic = file_blake3.clone();
            match catch_unwind(AssertUnwindSafe(|| {
                parse_note_facts(
                    rel_path,
                    file_size,
                    mtime_ns,
                    file_blake3,
                    glob_corpus_only,
                    &raw_content,
                )
            })) {
                Ok(res) => res?,
                Err(payload) => {
                    *panicked_notes += 1;
                    let panic_msg = payload
                        .downcast_ref::<&str>()
                        .copied()
                        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                        .unwrap_or("unknown panic payload");
                    scope_warnings.push(format!(
                        "internal parser bug (please report) while scanning note '{rel_for_panic}': {panic_msg}"
                    ));
                    // Store a sentinel hash so a future parser upgrade retries this file instead of
                    // permanently caching the empty diagnostic record on unchanged mtime/blake3.
                    empty_diagnostic_note(
                        &rel_for_panic,
                        file_size,
                        mtime_ns,
                        format!("panic:{hash_for_panic}"),
                        glob_corpus_only,
                        "parser_panic",
                        &format!("internal parser bug (please report): {panic_msg}"),
                    )?
                }
            }
        }
        Err(err) => empty_diagnostic_note(
            &rel_path,
            file_size,
            mtime_ns,
            file_blake3,
            glob_corpus_only,
            "invalid_utf8",
            &format!("note is not valid UTF-8: {err}"),
        )?,
    };

    upserts.push(facts);
    Ok(())
}

fn parse_note_facts(
    rel_path: String,
    file_size: i64,
    mtime_ns: i64,
    file_blake3: String,
    glob_corpus_only: bool,
    raw_content: &str,
) -> Result<ParsedNoteFacts, StoreError> {
    let folded_rel_path = fold_str(&rel_path);
    let title = basename_stem(&rel_path).to_string();
    let folded_title = fold_str(&title);
    let fm = parse_frontmatter(raw_content);
    let fm_corpus_only = fm.corpus_only == Some(true);
    let is_corpus_only = glob_corpus_only || fm_corpus_only;
    let ofm = scan_ofm(raw_content, fm.byte_end);
    let seg_doc = slice_segments(&title, raw_content, &fm, &ofm);
    let folded_definition = fold_str(&seg_doc.definition_summary);
    let folded_aliases: Vec<String> = fm.aliases.iter().map(|a| fold_str(a)).collect();

    // Persist position-independent anchor sets so edits above headings do not trigger false invalidation.
    let mut heading_anchors: Vec<(String, String)> = ofm
        .headings
        .iter()
        .map(|h| (fold_str(&h.title), h.slug.clone()))
        .collect();
    heading_anchors.sort();
    heading_anchors.dedup();

    let mut block_ids: Vec<String> = ofm.block_ids.into_iter().map(|b| b.id).collect();
    block_ids.sort();
    block_ids.dedup();

    Ok(ParsedNoteFacts {
        rel_path,
        folded_rel_path,
        title,
        folded_title,
        file_size,
        mtime_ns,
        file_blake3,
        is_corpus_only,
        fm_corpus_only,
        description: fm.description,
        definition_summary: seg_doc.definition_summary,
        folded_definition,
        aliases: fm.aliases,
        folded_aliases,
        categories: fm.categories,
        plain_categories: fm.plain_categories,
        heading_anchors_json: serde_json::to_string(&heading_anchors)?,
        block_ids_json: serde_json::to_string(&block_ids)?,
        wikilinks: ofm.wikilinks,
        protected_spans_json: serde_json::to_string(&ofm.protected_spans)?,
        diagnostics_json: serde_json::to_string(&fm.diagnostics)?,
        segments: seg_doc.segments,
    })
}

fn empty_diagnostic_note(
    rel_path: &str,
    file_size: i64,
    mtime_ns: i64,
    file_blake3: String,
    is_corpus_only: bool,
    code: &str,
    msg: &str,
) -> Result<ParsedNoteFacts, StoreError> {
    let title = basename_stem(rel_path).to_string();
    let diag = vec![FrontmatterDiagnostic {
        severity: "error".to_string(),
        code: code.to_string(),
        property: None,
        message: msg.to_string(),
    }];
    Ok(ParsedNoteFacts {
        rel_path: rel_path.to_string(),
        folded_rel_path: fold_str(rel_path),
        folded_title: fold_str(&title),
        title,
        file_size,
        mtime_ns,
        file_blake3,
        is_corpus_only,
        fm_corpus_only: false,
        description: None,
        definition_summary: String::new(),
        folded_definition: String::new(),
        aliases: Vec::new(),
        folded_aliases: Vec::new(),
        categories: Vec::new(),
        plain_categories: Vec::new(),
        heading_anchors_json: "[]".to_string(),
        block_ids_json: "[]".to_string(),
        wikilinks: Vec::new(),
        protected_spans_json: "[]".to_string(),
        diagnostics_json: serde_json::to_string(&diag)?,
        segments: Vec::new(),
    })
}

/// Collects link basenames invalidated by updating an existing note and returns `true` only when
/// concept lexicon symbols (`is_corpus_only`, `folded_title`, or `folded_aliases`) changed.
fn collect_updated_link_dirty_basenames(
    old: &OldNoteSymbolDigest,
    new_facts: &ParsedNoteFacts,
    dirty_link_basenames: &mut HashSet<String>,
) -> bool {
    let mut lexicon_changed = false;
    if old.is_corpus_only != new_facts.is_corpus_only || old.folded_title != new_facts.folded_title
    {
        dirty_link_basenames.insert(old.folded_title.clone());
        dirty_link_basenames.insert(new_facts.folded_title.clone());
        dirty_link_basenames.extend(old.folded_aliases.iter().cloned());
        dirty_link_basenames.extend(new_facts.folded_aliases.iter().cloned());
        if !old.is_corpus_only || !new_facts.is_corpus_only {
            lexicon_changed = true;
        }
    } else {
        let old_set: HashSet<&str> = old.folded_aliases.iter().map(String::as_str).collect();
        let new_set: HashSet<&str> = new_facts
            .folded_aliases
            .iter()
            .map(String::as_str)
            .collect();
        for fa in &old.folded_aliases {
            if !new_set.contains(fa.as_str()) {
                dirty_link_basenames.insert(fa.clone());
                if !old.is_corpus_only {
                    lexicon_changed = true;
                }
            }
        }
        for fa in &new_facts.folded_aliases {
            if !old_set.contains(fa.as_str()) {
                dirty_link_basenames.insert(fa.clone());
                if !new_facts.is_corpus_only {
                    lexicon_changed = true;
                }
            }
        }
    }

    if old.heading_anchors_json != new_facts.heading_anchors_json
        || old.block_ids_json != new_facts.block_ids_json
    {
        dirty_link_basenames.insert(new_facts.folded_title.clone());
    }
    lexicon_changed
}

fn load_old_note_digest(
    conn: &Connection,
    rel_path: &str,
) -> Result<Option<OldNoteSymbolDigest>, rusqlite::Error> {
    let Some((folded_title, is_corpus_only, heading_anchors_json, block_ids_json)) = conn
        .prepare_cached(
            "SELECT folded_title, is_corpus_only, heading_anchors_json, block_ids_json
             FROM notes WHERE rel_path = ?1",
        )?
        .query_row([rel_path], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i32>(1)? != 0,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .optional()?
    else {
        return Ok(None);
    };

    let mut stmt = conn.prepare_cached(
        "SELECT folded_alias FROM note_aliases WHERE note_rel_path = ?1 ORDER BY ordinal",
    )?;
    let folded_aliases = stmt
        .query_map([rel_path], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(Some(OldNoteSymbolDigest {
        folded_title,
        is_corpus_only,
        heading_anchors_json,
        block_ids_json,
        folded_aliases,
    }))
}

fn load_existing_file_signatures(
    conn: &Connection,
) -> Result<ExistingFileSignatures, rusqlite::Error> {
    let mut stmt = conn.prepare_cached(
        "SELECT rel_path, file_size, mtime_ns, file_blake3, is_corpus_only, fm_corpus_only FROM notes",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            (
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i32>(4)? != 0,
                r.get::<_, i32>(5)? != 0,
            ),
        ))
    })?;
    let mut map = HashMap::new();
    for row in rows {
        let (k, v) = row?;
        map.insert(k, v);
    }
    Ok(map)
}

fn load_targeted_file_signatures(
    conn: &Connection,
    rel_paths: &[String],
) -> Result<ExistingFileSignatures, rusqlite::Error> {
    let mut map = HashMap::with_capacity(rel_paths.len());
    for chunk in rel_paths.chunks(400) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT rel_path, file_size, mtime_ns, file_blake3, is_corpus_only, fm_corpus_only
             FROM notes WHERE rel_path IN ({placeholders})"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(chunk.iter()), |r| {
            Ok((
                r.get::<_, String>(0)?,
                (
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i32>(4)? != 0,
                    r.get::<_, i32>(5)? != 0,
                ),
            ))
        })?;
        for row in rows {
            let (k, v) = row?;
            map.insert(k, v);
        }
    }
    Ok(map)
}

fn load_targeted_shadow_set(
    conn: &Connection,
    rel_paths: &[String],
) -> Result<BTreeSet<String>, rusqlite::Error> {
    let mut set = BTreeSet::new();
    for chunk in rel_paths.chunks(400) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!("SELECT rel_path FROM shadow_files WHERE rel_path IN ({placeholders})");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(chunk.iter()), |r| r.get::<_, String>(0))?;
        for r in rows {
            set.insert(r?);
        }
    }
    Ok(set)
}

fn collect_outgoing_resolved_targets(
    conn: &Connection,
    source_rel_path: &str,
    targets: &mut HashSet<String>,
) -> Result<(), rusqlite::Error> {
    let mut stmt = conn.prepare_cached(
        "SELECT DISTINCT resolved_rel_path FROM links
         WHERE source_rel_path = ?1 AND resolved_rel_path IS NOT NULL",
    )?;
    let rows = stmt.query_map([source_rel_path], |r| r.get::<_, String>(0))?;
    for r in rows {
        targets.insert(r?);
    }
    Ok(())
}

fn refresh_persisted_inbound_degrees(
    conn: &Connection,
    is_full_rebuild: bool,
    dirty_targets: &HashSet<String>,
) -> Result<(), rusqlite::Error> {
    if is_full_rebuild {
        conn.execute(
            "UPDATE notes
             SET inbound_degree = (
                 SELECT COUNT(DISTINCT l.source_rel_path)
                 FROM links l
                 WHERE l.resolved_rel_path = notes.rel_path
                   AND l.source_rel_path != notes.rel_path
             )",
            [],
        )?;
    } else if !dirty_targets.is_empty() {
        let mut stmt = conn.prepare_cached(
            "UPDATE notes
             SET inbound_degree = (
                 SELECT COUNT(DISTINCT l.source_rel_path)
                 FROM links l
                 WHERE l.resolved_rel_path = ?1
                   AND l.source_rel_path != ?1
             )
             WHERE rel_path = ?1",
        )?;
        for target in dirty_targets {
            stmt.execute([target])?;
        }
    }
    Ok(())
}

fn upsert_note_segments_and_raw_links(
    conn: &Connection,
    facts: &ParsedNoteFacts,
) -> Result<(), StoreError> {
    {
        let mut ins_note = conn.prepare_cached(
            "INSERT INTO notes (
                rel_path, folded_rel_path, title, folded_title, file_size, mtime_ns, file_blake3,
                is_corpus_only, fm_corpus_only, description, definition_summary, folded_definition,
                heading_anchors_json, block_ids_json, protected_spans_json, diagnostics_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
             ON CONFLICT(rel_path) DO UPDATE SET
                folded_rel_path = excluded.folded_rel_path,
                title = excluded.title,
                folded_title = excluded.folded_title,
                file_size = excluded.file_size,
                mtime_ns = excluded.mtime_ns,
                file_blake3 = excluded.file_blake3,
                is_corpus_only = excluded.is_corpus_only,
                fm_corpus_only = excluded.fm_corpus_only,
                description = excluded.description,
                definition_summary = excluded.definition_summary,
                folded_definition = excluded.folded_definition,
                heading_anchors_json = excluded.heading_anchors_json,
                block_ids_json = excluded.block_ids_json,
                protected_spans_json = excluded.protected_spans_json,
                diagnostics_json = excluded.diagnostics_json",
        )?;
        ins_note.execute(params![
            facts.rel_path,
            facts.folded_rel_path,
            facts.title,
            facts.folded_title,
            facts.file_size,
            facts.mtime_ns,
            facts.file_blake3,
            i32::from(facts.is_corpus_only),
            i32::from(facts.fm_corpus_only),
            facts.description,
            facts.definition_summary,
            facts.folded_definition,
            facts.heading_anchors_json,
            facts.block_ids_json,
            facts.protected_spans_json,
            facts.diagnostics_json,
        ])?;
    }

    {
        let mut del_alias =
            conn.prepare_cached("DELETE FROM note_aliases WHERE note_rel_path = ?1")?;
        del_alias.execute([&facts.rel_path])?;
    }
    if !facts.aliases.is_empty() {
        let mut ins_alias = conn.prepare_cached(
            "INSERT INTO note_aliases (note_rel_path, ordinal, alias, folded_alias)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        for (ord, (alias, folded)) in facts
            .aliases
            .iter()
            .zip(facts.folded_aliases.iter())
            .enumerate()
        {
            ins_alias.execute(params![facts.rel_path, ord as i64, alias, folded])?;
        }
    }

    {
        let mut del_pcat =
            conn.prepare_cached("DELETE FROM note_plain_categories WHERE note_rel_path = ?1")?;
        del_pcat.execute([&facts.rel_path])?;
    }
    if !facts.plain_categories.is_empty() {
        let mut ins_pcat = conn.prepare_cached(
            "INSERT INTO note_plain_categories (note_rel_path, ordinal, category_name, folded_category)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        for (ord, cat_name) in facts.plain_categories.iter().enumerate() {
            let folded_cat = fold_str(cat_name);
            ins_pcat.execute(params![facts.rel_path, ord as i64, cat_name, folded_cat])?;
        }
    }

    // Delete dependent links and implicit mentions BEFORE segments so no stale segment_id rows exist.
    {
        let mut del_mentions =
            conn.prepare_cached("DELETE FROM implicit_mentions WHERE source_rel_path = ?1")?;
        del_mentions.execute([&facts.rel_path])?;
    }
    {
        let mut del_links = conn.prepare_cached("DELETE FROM links WHERE source_rel_path = ?1")?;
        del_links.execute([&facts.rel_path])?;
    }

    delete_segments_and_fts_for_note(conn, &facts.rel_path)?;
    let mut inserted_seg_spans: Vec<(usize, usize, i64)> = Vec::with_capacity(facts.segments.len());
    if !facts.segments.is_empty() {
        let mut ins_seg = conn.prepare_cached(
            "INSERT INTO segments (
                note_rel_path, ordinal, kind, heading_path_json, heading_anchor, block_id,
                start_line, end_line, utf8_start, utf8_end, raw_text, folded_plain
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        )?;
        let mut ins_tri = conn
            .prepare_cached("INSERT INTO segments_trigram(rowid, folded_plain) VALUES (?1, ?2)")?;

        for seg in &facts.segments {
            let folded_plain = fold_str(&seg.plain_text);
            ins_seg.execute(params![
                facts.rel_path,
                seg.ordinal as i64,
                seg.kind.as_str(),
                serde_json::to_string(&seg.heading_path)?,
                seg.heading_anchor,
                seg.block_id,
                seg.start_line,
                seg.end_line,
                seg.utf8_start as i64,
                seg.utf8_end as i64,
                seg.raw_text,
                folded_plain,
            ])?;
            let seg_id = conn.last_insert_rowid();
            ins_tri.execute(params![seg_id, &folded_plain])?;
            inserted_seg_spans.push((seg.utf8_start, seg.utf8_end, seg_id));
        }
    }

    if !facts.categories.is_empty() || !facts.wikilinks.is_empty() {
        let mut ins_link = conn.prepare_cached(
            "INSERT INTO links (
                source_rel_path, segment_id, origin, raw_target, folded_target, folded_basename,
                display_text, subpath_kind, subpath, line, utf8_start, utf8_end, resolution_kind,
                resolved_rel_path, alias_hint_target, candidates_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, NULL, NULL, NULL)",
        )?;
        let initial_missing = ResolutionKind::Missing.as_str();

        for cat in &facts.categories {
            let parsed = parse_wikilink_target(&cat.raw_target);
            let folded_target = extract_folded_target_identity(&facts.rel_path, &cat.raw_target);
            let folded_basename = extract_folded_link_basename(&cat.raw_target);
            ins_link.execute(params![
                facts.rel_path,
                Option::<i64>::None,
                "frontmatter_category",
                cat.raw_target,
                folded_target,
                folded_basename,
                cat.display,
                subpath_kind_str(parsed.subpath_kind),
                parsed.subpath,
                cat.line as i64,
                cat.utf8_start as i64,
                cat.utf8_end as i64,
                initial_missing,
            ])?;
        }

        for wl in &facts.wikilinks {
            let origin = match wl.kind {
                LinkOccurrenceKind::Link => "body_link",
                LinkOccurrenceKind::Embed => "body_embed",
            };
            let idx = inserted_seg_spans.partition_point(|&(s, _, _)| s <= wl.utf8_start);
            let seg_id = if idx > 0 && inserted_seg_spans[idx - 1].1 >= wl.utf8_end {
                Some(inserted_seg_spans[idx - 1].2)
            } else {
                None
            };
            let folded_target = extract_folded_target_identity(&facts.rel_path, &wl.raw_target);
            let folded_basename = extract_folded_link_basename(&wl.raw_target);
            ins_link.execute(params![
                facts.rel_path,
                seg_id,
                origin,
                wl.raw_target,
                folded_target,
                folded_basename,
                wl.display_or_param,
                subpath_kind_str(wl.parsed.subpath_kind),
                wl.parsed.subpath,
                wl.line as i64,
                wl.utf8_start as i64,
                wl.utf8_end as i64,
                initial_missing,
            ])?;
        }
    }

    Ok(())
}

pub fn load_symbol_table_from_db(conn: &Connection) -> Result<VaultSymbolTable, StoreError> {
    let mut aliases_by_note: HashMap<String, (Vec<String>, Vec<String>)> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT note_rel_path, alias, folded_alias
             FROM note_aliases ORDER BY note_rel_path, ordinal",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for r in rows {
            let (note_rel, alias, folded) = r?;
            let entry = aliases_by_note.entry(note_rel).or_default();
            entry.0.push(alias);
            entry.1.push(folded);
        }
    }

    let mut stmt = conn.prepare(
        "SELECT rel_path, title, folded_title, is_corpus_only, heading_anchors_json, block_ids_json
         FROM notes ORDER BY rel_path",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i32>(3)? != 0,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
        ))
    })?;

    let mut note_symbols = Vec::new();
    for r in rows {
        let (rel_path, title, folded_title, is_corpus_only, anchors_j, blocks_j) = r?;
        let (aliases, folded_aliases) = aliases_by_note.remove(&rel_path).unwrap_or_default();
        let heading_anchors: Vec<(String, String)> = serde_json::from_str(&anchors_j)?;
        let block_ids: Vec<String> = serde_json::from_str(&blocks_j)?;

        let mut heading_titles_folded = HashSet::with_capacity(heading_anchors.len());
        let mut heading_slugs = HashSet::with_capacity(heading_anchors.len());
        for (ft, slug) in heading_anchors {
            heading_titles_folded.insert(ft);
            if !slug.is_empty() {
                heading_slugs.insert(slug);
            }
        }

        note_symbols.push(NoteSymbol {
            rel_path,
            title,
            folded_title,
            is_corpus_only,
            aliases,
            folded_aliases,
            heading_titles_folded,
            heading_slugs,
            block_ids: block_ids.into_iter().collect(),
        });
    }

    let shadow_paths = load_shadow_set(conn)?;
    Ok(VaultSymbolTable::build(note_symbols, shadow_paths))
}

type CachedSubpathSets = (HashSet<String>, HashSet<String>, HashSet<String>);

struct SqliteSymbolLookup<'a> {
    conn: &'a Connection,
    anchor_cache: RefCell<HashMap<String, Option<Arc<CachedSubpathSets>>>>,
}

impl<'a> SqliteSymbolLookup<'a> {
    fn new(conn: &'a Connection) -> Self {
        Self {
            conn,
            anchor_cache: RefCell::new(HashMap::new()),
        }
    }

    fn load_subpath_sets(
        &self,
        rel_path: &str,
    ) -> Result<Option<Arc<CachedSubpathSets>>, StoreError> {
        if let Some(cached) = self.anchor_cache.borrow().get(rel_path) {
            return Ok(cached.clone());
        }
        let raw_pair = self
            .conn
            .prepare_cached(
                "SELECT heading_anchors_json, block_ids_json FROM notes WHERE rel_path = ?1",
            )?
            .query_row([rel_path], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .optional()?;
        let parsed = match raw_pair {
            Some((anchors_j, blocks_j)) => {
                let heading_anchors: Vec<(String, String)> = serde_json::from_str(&anchors_j)?;
                let block_ids: HashSet<String> = serde_json::from_str(&blocks_j)?;
                let mut heading_titles_folded = HashSet::with_capacity(heading_anchors.len());
                let mut heading_slugs = HashSet::with_capacity(heading_anchors.len());
                for (ft, slug) in heading_anchors {
                    heading_titles_folded.insert(ft);
                    if !slug.is_empty() {
                        heading_slugs.insert(slug);
                    }
                }
                Some(Arc::new((heading_titles_folded, heading_slugs, block_ids)))
            }
            None => None,
        };
        self.anchor_cache
            .borrow_mut()
            .insert(rel_path.to_string(), parsed.clone());
        Ok(parsed)
    }

    fn verify_target_subpath(
        &self,
        target_rel_path: &str,
        parsed: &ParsedWikilinkTarget,
    ) -> Result<Option<LinkResolution>, StoreError> {
        if parsed.subpath_kind == SubpathKind::None {
            let exists = self
                .conn
                .prepare_cached("SELECT 1 FROM notes WHERE rel_path = ?1")?
                .query_row([target_rel_path], |_| Ok(()))
                .optional()?
                .is_some();
            return Ok(exists.then(|| LinkResolution::Resolved {
                target_id: target_rel_path.to_string(),
            }));
        }
        let Some(sets) = self.load_subpath_sets(target_rel_path)? else {
            return Ok(None);
        };
        Ok(Some(verify_subpath_sets(
            target_rel_path,
            &sets.0,
            &sets.1,
            &sets.2,
            parsed,
        )))
    }
}

impl SymbolLookup for SqliteSymbolLookup<'_> {
    type Error = StoreError;

    fn verify_exact_rel_path(
        &self,
        rel_path: &str,
        parsed: &ParsedWikilinkTarget,
    ) -> Result<Option<LinkResolution>, Self::Error> {
        self.verify_target_subpath(rel_path, parsed)
    }

    fn resolve_by_folded_rel_path(
        &self,
        folded_rel_path: &str,
        parsed: &ParsedWikilinkTarget,
    ) -> Result<Option<LinkResolution>, Self::Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT rel_path FROM notes WHERE folded_rel_path = ?1 ORDER BY rel_path",
        )?;
        let matches: Vec<String> = stmt
            .query_map([folded_rel_path], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        if matches.len() == 1 {
            self.verify_target_subpath(&matches[0], parsed)
        } else if matches.len() > 1 {
            Ok(Some(LinkResolution::Ambiguous {
                candidates: matches,
            }))
        } else {
            Ok(None)
        }
    }

    // Indexed titles come from basename_stem(rel_path), including diagnostic
    // notes. Frontmatter aliases are resolved separately.
    fn find_notes_by_folded_basename(&self, folded_stem: &str) -> Result<Vec<String>, Self::Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT rel_path FROM notes WHERE folded_title = ?1 ORDER BY rel_path",
        )?;
        let rows = stmt.query_map([folded_stem], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    fn find_shadows_by_folded_basename(
        &self,
        folded_stem: &str,
    ) -> Result<Vec<String>, Self::Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT rel_path FROM shadow_files WHERE folded_basename = ?1 ORDER BY rel_path",
        )?;
        let rows = stmt.query_map([folded_stem], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    fn unique_alias_hint(&self, folded_stem: &str) -> Result<Option<String>, Self::Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT DISTINCT n.rel_path
             FROM note_aliases a
             JOIN notes n ON n.rel_path = a.note_rel_path
             WHERE a.folded_alias = ?1 AND n.is_corpus_only = 0
             ORDER BY n.rel_path
             LIMIT 2",
        )?;
        let hits: Vec<String> = stmt
            .query_map([folded_stem], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok((hits.len() == 1).then(|| hits[0].clone()))
    }
}

/// Resolves a single wikilink directly against indexed SQLite tables using the shared
/// `resolve_wikilink_with` algorithm.
pub(crate) fn resolve_wikilink_in_db(
    conn: &Connection,
    source_rel_path: &str,
    parsed: &ParsedWikilinkTarget,
) -> Result<LinkResolution, StoreError> {
    resolve_wikilink_with(&SqliteSymbolLookup::new(conn), source_rel_path, parsed)
}

fn resolve_stored_links<L>(
    conn: &Connection,
    lookup: &L,
    target_notes: Option<&HashSet<String>>,
) -> Result<(), StoreError>
where
    L: SymbolLookup,
    StoreError: From<L::Error>,
{
    let mut upd_stmt = conn.prepare_cached(
        "UPDATE links
         SET resolution_kind = ?1, resolved_rel_path = ?2, alias_hint_target = ?3, candidates_json = ?4
         WHERE link_id = ?5",
    )?;

    let mut resolve =
        |link_id: i64, source_path: &str, raw_target: &str| -> Result<(), StoreError> {
            let parsed = parse_wikilink_target(raw_target);
            let res = resolve_wikilink_with(lookup, source_path, &parsed)?;
            let (res_kind, resolved_id, alias_hint, cands_json) = unpack_resolution(&res)?;
            upd_stmt.execute(params![
                res_kind.as_str(),
                resolved_id,
                alias_hint,
                cands_json,
                link_id
            ])?;
            Ok(())
        };

    if let Some(sources) = target_notes {
        let mut select = conn
            .prepare_cached("SELECT link_id, raw_target FROM links WHERE source_rel_path = ?1")?;
        for source in sources {
            let links = select
                .query_map([source], |row| Ok((row.get(0)?, row.get::<_, String>(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            for (id, raw) in links {
                resolve(id, source, &raw)?;
            }
        }
    } else {
        // Read bounded batches before updating the same table. The link IDs
        // are assigned by SQLite and never change during resolution.
        let mut select = conn.prepare_cached(
            "SELECT link_id, source_rel_path, raw_target FROM links
             WHERE link_id > ?1 ORDER BY link_id LIMIT 512",
        )?;
        let mut last_id = 0i64;
        loop {
            let links = select
                .query_map([last_id], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            if links.is_empty() {
                break;
            }
            for (id, source, raw) in links {
                resolve(id, &source, &raw)?;
                last_id = id;
            }
        }
    }

    Ok(())
}

fn scan_and_store_implicit_mentions(
    conn: &Connection,
    lexicon: &ConceptLexicon,
    note_paths: &HashSet<String>,
) -> Result<(), StoreError> {
    let mut del_stmt =
        conn.prepare_cached("DELETE FROM implicit_mentions WHERE source_rel_path = ?1")?;
    let mut sel_note =
        conn.prepare_cached("SELECT protected_spans_json FROM notes WHERE rel_path = ?1")?;
    let mut sel_segs = conn.prepare_cached(
        "SELECT segment_id, utf8_start, raw_text FROM segments
         WHERE note_rel_path = ?1 ORDER BY ordinal",
    )?;
    let mut ins_mention = conn.prepare_cached(
        "INSERT INTO implicit_mentions (
            source_rel_path, segment_id, target_rel_path, utf8_start, utf8_end
         ) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;

    let mut sorted: Vec<&String> = note_paths.iter().collect();
    sorted.sort();

    for rel_path in sorted {
        del_stmt.execute([rel_path])?;
        if lexicon.automaton().is_none() {
            continue;
        }
        let Some(spans_j) = sel_note
            .query_row([rel_path], |r| r.get::<_, String>(0))
            .optional()?
        else {
            continue;
        };

        let seg_rows: Vec<(i64, usize, String)> = sel_segs
            .query_map([rel_path], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)? as usize,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        if seg_rows.is_empty() {
            continue;
        }

        let protected_spans: Vec<(usize, usize)> = serde_json::from_str(&spans_j)?;
        let slices: Vec<ProseSegmentSlice<'_>> = seg_rows
            .iter()
            .map(|(id, start, raw)| ProseSegmentSlice {
                segment_id: *id,
                utf8_start: *start,
                raw_text: raw.as_str(),
            })
            .collect();

        let hits = extract_segment_implicit_mentions(rel_path, &slices, &protected_spans, lexicon);

        for hit in hits {
            ins_mention.execute(params![
                rel_path,
                hit.segment_id,
                hit.target_id,
                hit.utf8_start as i64,
                hit.utf8_end as i64,
            ])?;
        }
    }

    Ok(())
}

fn load_lexicon_terms_map(conn: &Connection) -> Result<BTreeMap<String, String>, rusqlite::Error> {
    let mut stmt = conn.prepare_cached("SELECT folded_term, target_rel_path FROM lexicon_terms")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut map = BTreeMap::new();
    for r in rows {
        let (k, v) = r?;
        map.insert(k, v);
    }
    Ok(map)
}

fn replace_lexicon_terms_table(
    conn: &Connection,
    terms: &BTreeMap<String, String>,
) -> Result<(), rusqlite::Error> {
    conn.execute("DELETE FROM lexicon_terms", [])?;
    if !terms.is_empty() {
        let mut ins = conn.prepare_cached(
            "INSERT INTO lexicon_terms (folded_term, target_rel_path) VALUES (?1, ?2)",
        )?;
        for (term, target) in terms {
            ins.execute(params![term, target])?;
        }
    }
    Ok(())
}

fn diff_lexicon_maps(
    old_map: &BTreeMap<String, String>,
    new_map: &BTreeMap<String, String>,
) -> (HashSet<String>, HashSet<String>) {
    let mut delta_terms = HashSet::new();
    let mut removed_or_retargeted_targets = HashSet::new();

    for (term, old_target) in old_map {
        match new_map.get(term) {
            None => {
                delta_terms.insert(term.clone());
                removed_or_retargeted_targets.insert(old_target.clone());
            }
            Some(new_target) if new_target != old_target => {
                delta_terms.insert(term.clone());
                removed_or_retargeted_targets.insert(old_target.clone());
            }
            Some(_) => {}
        }
    }
    for term in new_map.keys() {
        if !old_map.contains_key(term) {
            delta_terms.insert(term.clone());
        }
    }

    (delta_terms, removed_or_retargeted_targets)
}

fn find_notes_containing_folded_term(
    conn: &Connection,
    folded_term: &str,
) -> Result<Vec<String>, rusqlite::Error> {
    if folded_term.is_empty() {
        return Ok(Vec::new());
    }
    if folded_term.chars().count() >= 3 {
        let tri_expr = format!("\"{}\"", folded_term.replace('"', "\"\""));
        let mut stmt = conn.prepare_cached(
            "SELECT DISTINCT s.note_rel_path
             FROM segments_trigram t
             JOIN segments s ON s.segment_id = t.rowid
             WHERE t.folded_plain MATCH ?1",
        )?;
        let rows = stmt.query_map([&tri_expr], |r| r.get::<_, String>(0))?;
        rows.collect()
    } else {
        let mut stmt = conn.prepare_cached(
            "SELECT DISTINCT note_rel_path
             FROM segments WHERE instr(folded_plain, ?1) > 0",
        )?;
        let rows = stmt.query_map([folded_term], |r| r.get::<_, String>(0))?;
        rows.collect()
    }
}

type UnpackedResolution = (
    ResolutionKind,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn unpack_resolution(res: &LinkResolution) -> Result<UnpackedResolution, serde_json::Error> {
    match res {
        LinkResolution::Resolved { target_id } => Ok((
            ResolutionKind::Resolved,
            Some(target_id.clone()),
            None,
            None,
        )),
        LinkResolution::BrokenFragment { target_id, .. } => Ok((
            ResolutionKind::BrokenFragment,
            Some(target_id.clone()),
            None,
            None,
        )),
        LinkResolution::Attachment { .. } => Ok((ResolutionKind::Attachment, None, None, None)),
        LinkResolution::Ambiguous { candidates } => Ok((
            ResolutionKind::Ambiguous,
            None,
            None,
            Some(serde_json::to_string(candidates)?),
        )),
        LinkResolution::OutOfScope { shadow_path } => Ok((
            ResolutionKind::OutOfScope,
            None,
            None,
            Some(serde_json::to_string(&vec![format!(
                "shadow:{shadow_path}"
            )])?),
        )),
        LinkResolution::Missing { alias_hint_target } => Ok((
            ResolutionKind::Missing,
            None,
            alias_hint_target.clone(),
            None,
        )),
    }
}

fn subpath_kind_str(k: SubpathKind) -> &'static str {
    match k {
        SubpathKind::None => "none",
        SubpathKind::Heading => "heading",
        SubpathKind::Block => "block",
    }
}
