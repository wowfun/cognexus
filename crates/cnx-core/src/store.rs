use crate::path_bridge::display_clean_path;
use crate::profile::ResolvedVaultProfile;
use fs4::fs_std::FileExt;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::convert::Infallible;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DB_SCHEMA_VERSION: u32 = 8;
const LOCK_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
const LOCK_POLL_INITIAL_MS: u64 = 5;
const LOCK_POLL_MAX_MS: u64 = 100;

static ATOMIC_TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error(
        "index not initialized for vault '{vault_root}' ({vault_id}); run `cnx sync` or pass `--sync`"
    )]
    IndexNotInitialized {
        vault_id: String,
        vault_root: String,
    },
    #[error("index schema version mismatch (found {found}, expected {expected})")]
    SchemaVersionMismatch { found: u32, expected: u32 },
    #[error("corrupt index metadata: {message}")]
    CorruptMetadata { message: String },
    #[error(
        "vault_id collision in cache directory: index belongs to '{stored_key}', current vault is '{expected_key}'; set CNX_CACHE_DIR to an isolated directory"
    )]
    VaultCollision {
        stored_key: String,
        expected_key: String,
    },
    #[error(
        "timed out after {timeout_ms} ms waiting for concurrent sync lock on vault '{vault_root}' ({vault_id})"
    )]
    SyncLockTimeout {
        vault_id: String,
        vault_root: String,
        timeout_ms: u64,
    },
    #[error("ambiguous concept '{query}' matches multiple notes: {}", candidates.join(", "))]
    AmbiguousConcept {
        query: String,
        candidates: Vec<String>,
    },
}

// Satisfies `StoreError: From<L::Error>` for `VaultSymbolTable` (`SymbolLookup<Error = Infallible>`).
impl From<Infallible> for StoreError {
    fn from(never: Infallible) -> Self {
        match never {}
    }
}

impl From<rusqlite::types::FromSqlError> for StoreError {
    fn from(err: rusqlite::types::FromSqlError) -> Self {
        Self::Sqlite(rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            Box::new(err),
        ))
    }
}

pub fn hash_bytes_blake3(bytes: &[u8]) -> [u8; 32] {
    *blake3::hash(bytes).as_bytes()
}

impl StoreError {
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::Sqlite(_) => "sqlite_error",
            Self::Io { .. } => "io_error",
            Self::Json(_) => "json_error",
            Self::IndexNotInitialized { .. } => "index_not_initialized",
            Self::SchemaVersionMismatch { .. } => "schema_version_mismatch",
            Self::CorruptMetadata { .. } => "corrupt_metadata",
            Self::VaultCollision { .. } => "vault_collision",
            Self::SyncLockTimeout { .. } => "sync_lock_timeout",
            Self::AmbiguousConcept { .. } => "ambiguous_concept",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotMeta {
    pub host_os: String,
    pub vault_id: String,
    pub index_generation: u64,
    pub committed_at_ms: u64,
}

pub(crate) struct InternalMeta {
    pub public: SnapshotMeta,
    pub autolink_cfg_sig: String,
    pub lexicon_generation: u64,
}

pub struct SyncLockGuard {
    file: File,
}

impl Drop for SyncLockGuard {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.file);
    }
}

pub fn db_file_path(profile: &ResolvedVaultProfile) -> PathBuf {
    profile.cache_dir.join("index.sqlite3")
}

pub fn lock_file_path(profile: &ResolvedVaultProfile) -> PathBuf {
    profile.cache_dir.join("refresh.lock")
}

pub fn dirty_paths_log_path(profile: &ResolvedVaultProfile) -> PathBuf {
    profile.cache_dir.join("dirty_paths.log")
}

pub(crate) fn dirty_paths_claimed_path(profile: &ResolvedVaultProfile) -> PathBuf {
    profile.cache_dir.join("dirty_paths.claimed.log")
}

fn dirty_paths_lock_path(profile: &ResolvedVaultProfile) -> PathBuf {
    profile.cache_dir.join("dirty_paths.lock")
}

fn acquire_dirty_log_lock(profile: &ResolvedVaultProfile) -> Result<File, StoreError> {
    fs::create_dir_all(&profile.cache_dir).map_err(|source| StoreError::Io {
        path: profile.cache_dir.clone(),
        source,
    })?;
    let lock_path = dirty_paths_lock_path(profile);
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|source| StoreError::Io {
            path: lock_path.clone(),
            source,
        })?;
    FileExt::lock_exclusive(&file).map_err(|source| StoreError::Io {
        path: lock_path,
        source,
    })?;
    Ok(file)
}

/// Returns total on-disk bytes occupied by SQLite database, WAL, and SHM files in `profile.cache_dir`.
pub fn cache_storage_bytes(profile: &ResolvedVaultProfile) -> u64 {
    let mut total = 0u64;
    for name in ["index.sqlite3", "index.sqlite3-wal", "index.sqlite3-shm"] {
        if let Ok(meta) = fs::metadata(profile.cache_dir.join(name)) {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

/// Durable sibling-temp-file + `sync_all` + `rename` writer shared across note writeback and
/// local state persistence (`float.json`), preventing partial or zero-length files on crash.
pub fn atomic_write_bytes(target_abs: &Path, tag: &str, content: &[u8]) -> Result<(), StoreError> {
    let parent = target_abs.parent().ok_or_else(|| StoreError::Io {
        path: target_abs.to_path_buf(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing parent directory"),
    })?;
    fs::create_dir_all(parent).map_err(|source| StoreError::Io {
        path: parent.to_path_buf(),
        source,
    })?;
    let fname = target_abs
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "target".to_string());
    let seq = ATOMIC_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(
        ".{fname}.cnx-{tag}-{}-{seq}.tmp",
        std::process::id()
    ));

    {
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp_path)
            .map_err(|source| StoreError::Io {
                path: tmp_path.clone(),
                source,
            })?;
        f.write_all(content).map_err(|source| StoreError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        f.sync_all().map_err(|source| StoreError::Io {
            path: tmp_path.clone(),
            source,
        })?;
    }

    if let Err(source) = fs::rename(&tmp_path, target_abs) {
        let _ = fs::remove_file(&tmp_path);
        return Err(StoreError::Io {
            path: target_abs.to_path_buf(),
            source,
        });
    }
    if let Ok(d) = File::open(parent) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Appends a mutated vault-relative path to `<cache_dir>/dirty_paths.log` under a short-lived
/// `dirty_paths.lock` so fast writes (`cnx cap`) never block on `refresh.lock` and never race
/// with `claim_dirty_rel_paths_under_lock`.
pub fn mark_dirty_rel_path(
    profile: &ResolvedVaultProfile,
    rel_path: &str,
) -> Result<(), StoreError> {
    let _lock = acquire_dirty_log_lock(profile)?;
    let path = dirty_paths_log_path(profile);
    let append = || -> std::io::Result<()> {
        let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
        writeln!(file, "{rel_path}")?;
        file.sync_data()
    };
    append().map_err(|source| StoreError::Io { path, source })
}

/// Fast stat check returning `true` when deferred `cnx cap` dirty paths await indexing.
pub fn has_dirty_rel_paths(profile: &ResolvedVaultProfile) -> bool {
    dirty_paths_log_path(profile).is_file() || dirty_paths_claimed_path(profile).is_file()
}

/// Called under `refresh.lock` at the start of `run_sync`: moves any newly appended
/// `dirty_paths.log` entries into `dirty_paths.claimed.log` under `dirty_paths.lock` so concurrent
/// `mark_dirty_rel_path` writers can never be lost between read and unlink.
pub(crate) fn claim_dirty_rel_paths_under_lock(
    profile: &ResolvedVaultProfile,
) -> Result<Vec<String>, StoreError> {
    fn read_log(path: &Path) -> Result<Option<String>, StoreError> {
        match fs::read_to_string(path) {
            Ok(raw) => Ok(Some(raw)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(StoreError::Io {
                path: path.to_owned(),
                source,
            }),
        }
    }

    let _lock = acquire_dirty_log_lock(profile)?;
    let log = dirty_paths_log_path(profile);
    let claimed = dirty_paths_claimed_path(profile);
    let previous = read_log(&claimed)?;
    let pending = read_log(&log)?;
    let paths: BTreeSet<_> = previous
        .iter()
        .chain(&pending)
        .flat_map(|text| text.lines())
        .filter(|line| !line.is_empty())
        .collect();
    if pending.is_some() {
        if previous.is_none() {
            fs::rename(&log, &claimed).map_err(|source| StoreError::Io { path: log, source })?;
        } else {
            // An earlier sync stopped after claiming. Publish the merged set
            // atomically before unlinking either copy of the new entries.
            let mut merged = String::new();
            for path in &paths {
                merged.push_str(path);
                merged.push('\n');
            }
            atomic_write_bytes(&claimed, "claim", merged.as_bytes())?;
            remove_dirty_log(log)?;
        }
    }
    Ok(paths.into_iter().map(str::to_owned).collect())
}

fn remove_dirty_log(path: PathBuf) -> Result<(), StoreError> {
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(StoreError::Io { path, source }),
    }
}

/// Called under `refresh.lock` after the SQLite write transaction commits.
pub(crate) fn clear_claimed_dirty_rel_paths_under_lock(
    profile: &ResolvedVaultProfile,
) -> Result<(), StoreError> {
    remove_dirty_log(dirty_paths_claimed_path(profile))
}

fn open_lock_file(profile: &ResolvedVaultProfile) -> Result<(PathBuf, File), StoreError> {
    fs::create_dir_all(&profile.cache_dir).map_err(|source| StoreError::Io {
        path: profile.cache_dir.clone(),
        source,
    })?;
    let lock_path = lock_file_path(profile);
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|source| StoreError::Io {
            path: lock_path.clone(),
            source,
        })?;
    Ok((lock_path, file))
}

/// Attempts a single non-blocking acquisition of `refresh.lock`.
/// Returns `Ok(None)` immediately when another writer or sync process holds the lock so
/// opportunistic read-time dirty-path drains never stall readers behind a long rebuild.
pub fn try_acquire_sync_lock(
    profile: &ResolvedVaultProfile,
) -> Result<Option<SyncLockGuard>, StoreError> {
    let (lock_path, file) = open_lock_file(profile)?;
    match FileExt::try_lock_exclusive(&file) {
        Ok(true) => Ok(Some(SyncLockGuard { file })),
        Ok(false) => Ok(None),
        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(source) => Err(StoreError::Io {
            path: lock_path,
            source,
        }),
    }
}

/// Acquires the per-vault sync file lock using bounded exponential-backoff retries.
pub fn acquire_sync_lock(profile: &ResolvedVaultProfile) -> Result<SyncLockGuard, StoreError> {
    let (lock_path, file) = open_lock_file(profile)?;
    let deadline = Instant::now() + LOCK_WAIT_TIMEOUT;
    let mut sleep_ms = LOCK_POLL_INITIAL_MS;
    loop {
        match FileExt::try_lock_exclusive(&file) {
            Ok(true) => return Ok(SyncLockGuard { file }),
            Ok(false) => {}
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(source) => {
                return Err(StoreError::Io {
                    path: lock_path,
                    source,
                });
            }
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(StoreError::SyncLockTimeout {
                vault_id: profile.vault_id.clone(),
                vault_root: display_clean_path(&profile.vault_root),
                timeout_ms: LOCK_WAIT_TIMEOUT.as_millis() as u64,
            });
        }
        let remaining = deadline.saturating_duration_since(now);
        thread::sleep(Duration::from_millis(sleep_ms).min(remaining));
        sleep_ms = (sleep_ms * 2).min(LOCK_POLL_MAX_MS);
    }
}

/// Opens an existing index store for read queries without issuing DDL statements or write locks.
pub fn open_store_readonly(profile: &ResolvedVaultProfile) -> Result<Connection, StoreError> {
    let db_path = db_file_path(profile);
    if !db_path.is_file() {
        return Err(StoreError::IndexNotInitialized {
            vault_id: profile.vault_id.clone(),
            vault_root: display_clean_path(&profile.vault_root),
        });
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(&db_path, flags)?;
    conn.busy_timeout(Duration::from_millis(5000))?;
    conn.set_prepared_statement_cache_capacity(64);
    Ok(conn)
}

/// Opens (or initializes) the index store for read-write sync operations.
/// Because the SQLite cache is 100% derivable from the Markdown vault, any schema version mismatch
/// or corrupt metadata automatically recreates the disposable cache tables.
pub fn open_store_readwrite(profile: &ResolvedVaultProfile) -> Result<Connection, StoreError> {
    fs::create_dir_all(&profile.cache_dir).map_err(|source| StoreError::Io {
        path: profile.cache_dir.clone(),
        source,
    })?;
    let db_path = db_file_path(profile);
    open_readwrite_at(&db_path)
}

fn open_readwrite_at(db_path: &Path) -> Result<Connection, StoreError> {
    let conn = Connection::open(db_path)?;
    conn.busy_timeout(Duration::from_millis(5000))?;
    conn.set_prepared_statement_cache_capacity(64);
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA journal_size_limit = 67108864;",
    )?;

    if has_meta_table(&conn)? {
        let ver_opt: Option<String> = conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'schema_version'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        match ver_opt.and_then(|v| v.parse::<u32>().ok()) {
            Some(DB_SCHEMA_VERSION) => return Ok(conn),
            _ => {
                reset_all_index_tables(&conn)?;
                return Ok(conn);
            }
        }
    }

    init_schema(&conn)?;
    Ok(conn)
}

fn has_meta_table(conn: &Connection) -> Result<bool, rusqlite::Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta')",
        [],
        |r| r.get(0),
    )
}

fn init_schema(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS notes (
            rel_path TEXT PRIMARY KEY,
            folded_rel_path TEXT NOT NULL,
            title TEXT NOT NULL,
            folded_title TEXT NOT NULL,
            file_size INTEGER NOT NULL,
            mtime_ns INTEGER NOT NULL,
            file_blake3 TEXT NOT NULL,
            is_corpus_only INTEGER NOT NULL,
            fm_corpus_only INTEGER NOT NULL DEFAULT 0,
            inbound_degree INTEGER NOT NULL DEFAULT 0,
            description TEXT,
            definition_summary TEXT NOT NULL,
            folded_definition TEXT NOT NULL,
            heading_anchors_json TEXT NOT NULL,
            block_ids_json TEXT NOT NULL,
            protected_spans_json TEXT NOT NULL,
            diagnostics_json TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_notes_folded_rel_path ON notes(folded_rel_path);
        CREATE INDEX IF NOT EXISTS idx_notes_folded_title ON notes(folded_title);
        CREATE INDEX IF NOT EXISTS idx_notes_corpus_indeg
            ON notes(is_corpus_only, inbound_degree DESC, rel_path ASC);

        CREATE TABLE IF NOT EXISTS note_aliases (
            note_rel_path TEXT NOT NULL REFERENCES notes(rel_path) ON DELETE CASCADE,
            ordinal INTEGER NOT NULL,
            alias TEXT NOT NULL,
            folded_alias TEXT NOT NULL,
            PRIMARY KEY (note_rel_path, ordinal)
        );
        CREATE INDEX IF NOT EXISTS idx_note_aliases_folded ON note_aliases(folded_alias);

        CREATE TABLE IF NOT EXISTS note_plain_categories (
            note_rel_path TEXT NOT NULL REFERENCES notes(rel_path) ON DELETE CASCADE,
            ordinal INTEGER NOT NULL,
            category_name TEXT NOT NULL,
            folded_category TEXT NOT NULL,
            PRIMARY KEY (note_rel_path, ordinal)
        );
        CREATE INDEX IF NOT EXISTS idx_note_plain_categories_folded
            ON note_plain_categories(folded_category);

        CREATE TABLE IF NOT EXISTS lexicon_terms (
            folded_term TEXT PRIMARY KEY,
            target_rel_path TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS shadow_files (
            rel_path TEXT PRIMARY KEY,
            folded_basename TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_shadow_folded ON shadow_files(folded_basename);

        CREATE TABLE IF NOT EXISTS segments (
            segment_id INTEGER PRIMARY KEY,
            note_rel_path TEXT NOT NULL REFERENCES notes(rel_path) ON DELETE CASCADE,
            ordinal INTEGER NOT NULL,
            kind TEXT NOT NULL,
            heading_path_json TEXT NOT NULL,
            heading_anchor TEXT,
            block_id TEXT,
            start_line INTEGER NOT NULL,
            end_line INTEGER NOT NULL,
            utf8_start INTEGER NOT NULL,
            utf8_end INTEGER NOT NULL,
            raw_text TEXT NOT NULL,
            folded_plain TEXT NOT NULL,
            UNIQUE(note_rel_path, ordinal)
        );

        CREATE VIRTUAL TABLE IF NOT EXISTS segments_trigram USING fts5(
            folded_plain,
            content = 'segments',
            content_rowid = 'segment_id',
            tokenize = 'trigram'
        );

        CREATE TABLE IF NOT EXISTS links (
            link_id INTEGER PRIMARY KEY,
            source_rel_path TEXT NOT NULL REFERENCES notes(rel_path) ON DELETE CASCADE,
            segment_id INTEGER,
            origin TEXT NOT NULL,
            raw_target TEXT NOT NULL,
            folded_target TEXT NOT NULL,
            folded_basename TEXT NOT NULL,
            display_text TEXT,
            subpath_kind TEXT NOT NULL,
            subpath TEXT,
            line INTEGER NOT NULL,
            utf8_start INTEGER NOT NULL,
            utf8_end INTEGER NOT NULL,
            resolution_kind TEXT NOT NULL,
            resolved_rel_path TEXT,
            alias_hint_target TEXT,
            candidates_json TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_links_resolved_src
            ON links(resolved_rel_path, source_rel_path);
        CREATE INDEX IF NOT EXISTS idx_links_src_resolved
            ON links(source_rel_path, resolved_rel_path);
        CREATE INDEX IF NOT EXISTS idx_links_kind_target ON links(resolution_kind, folded_target);
        CREATE INDEX IF NOT EXISTS idx_links_folded_basename ON links(folded_basename);

        CREATE TABLE IF NOT EXISTS implicit_mentions (
            mention_id INTEGER PRIMARY KEY,
            source_rel_path TEXT NOT NULL REFERENCES notes(rel_path) ON DELETE CASCADE,
            segment_id INTEGER NOT NULL,
            target_rel_path TEXT NOT NULL,
            utf8_start INTEGER NOT NULL,
            utf8_end INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_implicit_target ON implicit_mentions(target_rel_path);
        CREATE INDEX IF NOT EXISTS idx_implicit_src_tgt_start
            ON implicit_mentions(source_rel_path, target_rel_path, utf8_start, mention_id);",
    )
}

/// Deterministically drops all crate-owned index tables in child-before-parent dependency order
/// (with FTS5 virtual table dropped first so its shadow tables are removed cleanly) and re-creates
/// the current schema. Works identically both outside and inside an active transaction.
pub(crate) fn reset_all_index_tables(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "PRAGMA foreign_keys = OFF;
         DROP TABLE IF EXISTS segments_trigram;
         DROP TABLE IF EXISTS implicit_mentions;
         DROP TABLE IF EXISTS links;
         DROP TABLE IF EXISTS segments;
         DROP TABLE IF EXISTS shadow_files;
         DROP TABLE IF EXISTS lexicon_terms;
         DROP TABLE IF EXISTS note_plain_categories;
         DROP TABLE IF EXISTS note_aliases;
         DROP TABLE IF EXISTS notes;
         DROP TABLE IF EXISTS meta;
         PRAGMA foreign_keys = ON;",
    )?;
    init_schema(conn)
}

/// Centralized segment + trigram FTS5 deletion for a note, ensuring external-content
/// `segments_trigram` never drifts from `segments`.
pub(crate) fn delete_segments_and_fts_for_note(
    conn: &Connection,
    note_rel_path: &str,
) -> Result<(), rusqlite::Error> {
    let segs: Vec<(i64, String)> = {
        let mut stmt = conn.prepare_cached(
            "SELECT segment_id, folded_plain FROM segments WHERE note_rel_path = ?1",
        )?;
        let mapped = stmt.query_map([note_rel_path], |r| Ok((r.get(0)?, r.get(1)?)))?;
        mapped.collect::<Result<Vec<_>, _>>()?
    };

    if !segs.is_empty() {
        let mut del_tri = conn.prepare_cached(
            "INSERT INTO segments_trigram(segments_trigram, rowid, folded_plain) VALUES('delete', ?1, ?2)",
        )?;
        for (seg_id, folded_plain) in &segs {
            del_tri.execute(params![seg_id, folded_plain])?;
        }
        let mut del_seg = conn.prepare_cached("DELETE FROM segments WHERE note_rel_path = ?1")?;
        del_seg.execute([note_rel_path])?;
    }
    Ok(())
}

pub(crate) fn read_internal_meta_opt(
    conn: &Connection,
    profile: &ResolvedVaultProfile,
) -> Result<Option<InternalMeta>, StoreError> {
    if !has_meta_table(conn)? {
        return Ok(None);
    }
    let mut stmt = conn.prepare_cached("SELECT key, value FROM meta")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut kv = HashMap::with_capacity(8);
    for r in rows {
        let (k, v) = r?;
        kv.insert(k, v);
    }
    if kv.is_empty() {
        return Ok(None);
    }

    let parse_u64 = |key: &str| -> Result<u64, StoreError> {
        let raw = kv.get(key).ok_or_else(|| StoreError::CorruptMetadata {
            message: format!("missing meta key '{key}'"),
        })?;
        raw.parse::<u64>().map_err(|_| StoreError::CorruptMetadata {
            message: format!("invalid integer in meta key '{key}': '{raw}'"),
        })
    };

    let ver_raw = kv
        .get("schema_version")
        .ok_or_else(|| StoreError::CorruptMetadata {
            message: "missing meta key 'schema_version'".to_string(),
        })?;
    let found_ver = ver_raw
        .parse::<u32>()
        .map_err(|_| StoreError::CorruptMetadata {
            message: format!("invalid schema_version '{ver_raw}'"),
        })?;
    if found_ver != DB_SCHEMA_VERSION {
        return Err(StoreError::SchemaVersionMismatch {
            found: found_ver,
            expected: DB_SCHEMA_VERSION,
        });
    }

    let stored_key = kv
        .get("canonical_key")
        .ok_or_else(|| StoreError::CorruptMetadata {
            message: "missing meta key 'canonical_key'".to_string(),
        })?;
    if stored_key != &profile.canonical_key {
        return Err(StoreError::VaultCollision {
            stored_key: stored_key.clone(),
            expected_key: profile.canonical_key.clone(),
        });
    }

    let index_generation = parse_u64("index_generation")?;
    if index_generation == 0 {
        return Ok(None);
    }
    let committed_at_ms = parse_u64("committed_at_ms")?;
    let autolink_cfg_sig = kv.remove("autolink_cfg").unwrap_or_default();
    let lexicon_generation = kv
        .get("lexicon_generation")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);

    Ok(Some(InternalMeta {
        public: SnapshotMeta {
            host_os: profile.host_os.as_str().to_string(),
            vault_id: profile.vault_id.clone(),
            index_generation,
            committed_at_ms,
        },
        autolink_cfg_sig,
        lexicon_generation,
    }))
}

pub fn read_meta_opt(
    conn: &Connection,
    profile: &ResolvedVaultProfile,
) -> Result<Option<SnapshotMeta>, StoreError> {
    Ok(read_internal_meta_opt(conn, profile)?.map(|m| m.public))
}

pub fn write_all_meta(
    conn: &Connection,
    profile: &ResolvedVaultProfile,
    index_generation: u64,
    autolink_cfg_sig: &str,
    committed_at_ms: u64,
) -> Result<(), StoreError> {
    write_internal_meta(
        conn,
        profile,
        index_generation,
        1,
        autolink_cfg_sig,
        committed_at_ms,
    )
}

pub(crate) fn write_internal_meta(
    conn: &Connection,
    profile: &ResolvedVaultProfile,
    index_generation: u64,
    lexicon_generation: u64,
    autolink_cfg_sig: &str,
    committed_at_ms: u64,
) -> Result<(), StoreError> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )?;
    let ver = DB_SCHEMA_VERSION.to_string();
    let idx_g = index_generation.to_string();
    let lex_g = lexicon_generation.to_string();
    let ts = committed_at_ms.to_string();
    for (k, v) in [
        ("schema_version", ver.as_str()),
        ("canonical_key", profile.canonical_key.as_str()),
        ("index_generation", idx_g.as_str()),
        ("lexicon_generation", lex_g.as_str()),
        ("autolink_cfg", autolink_cfg_sig),
        ("committed_at_ms", ts.as_str()),
    ] {
        stmt.execute([k, v])?;
    }
    Ok(())
}

pub fn load_shadow_set(conn: &Connection) -> Result<BTreeSet<String>, rusqlite::Error> {
    let mut stmt = conn.prepare_cached("SELECT rel_path FROM shadow_files ORDER BY rel_path")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    rows.collect()
}

pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
