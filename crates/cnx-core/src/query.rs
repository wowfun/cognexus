use crate::autolink::PatchProposal;
use crate::frontmatter::FrontmatterDiagnostic;
use crate::graph_budget::{
    DisplayGraphEdge, DisplayGraphNode, DisplayGraphPayload, GraphBudgetLimits, prune_display_graph,
};
use crate::lexicon::{AmbiguousTermDiagnostic, is_eligible_lexicon_term};
use crate::normalize::{NormalizedText, fold_str};
use crate::ofm::strip_wikilinks_for_plain;
use crate::path_bridge::display_clean_path;
use crate::profile::{ProfileDiagnostic, ResolvedVaultProfile};
use crate::resolver::{
    ResolutionKind, basename_stem, ensure_md_ext, extract_folded_query_target, strip_md_ext,
};
use crate::segment::build_plain_with_raw_map;
use crate::store::{
    InternalMeta, SnapshotMeta, StoreError, has_dirty_rel_paths, open_store_readonly,
    read_internal_meta_opt,
};
use crate::sync::{
    SyncOptions, load_symbol_table_from_db, sync_paths, sync_vault,
    try_sync_dirty_paths_nonblocking,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, params_from_iter};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Read;
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CategoryRef {
    pub raw_target: String,
    pub display: Option<String>,
    pub resolution_kind: String,
    pub resolved_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MentionPassage {
    pub origin: String,
    pub source_id: String,
    pub source_title: String,
    pub heading_path: Vec<String>,
    pub block_id: Option<String>,
    pub line: u32,
    pub utf8_start: usize,
    pub utf8_end: usize,
    pub matched_text: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MentionCounts {
    pub explicit_body: usize,
    pub explicit_category: usize,
    pub implicit_mention: usize,
}

impl MentionCounts {
    pub fn prose_total(&self) -> usize {
        self.explicit_body + self.implicit_mention
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutgoingLinkSummary {
    pub origin: String,
    pub raw_target: String,
    pub display_text: Option<String>,
    pub resolution_kind: String,
    pub resolved_id: Option<String>,
    pub line: u32,
}

pub const MAX_CATEGORY_MEMBERS: usize = 100;
pub const MAX_UNRESOLVED_CITING_NOTES: usize = 25;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConceptCard {
    pub id: String,
    pub title: String,
    pub is_corpus_only: bool,
    pub aliases: Vec<String>,
    pub description: Option<String>,
    pub definition_summary: String,
    pub inbound_degree: usize,
    pub categories: Vec<CategoryRef>,
    pub category_member_count: usize,
    pub category_members: Vec<String>,
    pub outgoing_links: Vec<OutgoingLinkSummary>,
    pub mention_counts: MentionCounts,
    pub mentions: Vec<MentionPassage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_body: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConcordanceHitSpan {
    pub utf8_start: usize,
    pub utf8_end: usize,
    pub plain_start: usize,
    pub plain_end: usize,
    pub matched_slice: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConcordancePassage {
    pub source_id: String,
    pub source_title: String,
    pub kind: String,
    pub heading_path: Vec<String>,
    pub heading_anchor: Option<String>,
    pub block_id: Option<String>,
    pub start_line: u32,
    pub end_line: u32,
    pub segment_utf8_start: usize,
    pub segment_utf8_end: usize,
    pub plain_text: String,
    pub hits: Vec<ConcordanceHitSpan>,
    pub bm25_score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConcordanceReport {
    pub query: String,
    pub occurrence_count: usize,
    pub segment_count: usize,
    pub unresolved_reference_count: usize,
    pub passages: Vec<ConcordancePassage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum GetOutcome {
    Concept {
        card: Box<ConceptCard>,
    },
    Ambiguous {
        query: String,
        candidates: Vec<String>,
    },
    ConcordanceFallback {
        concordance: ConcordanceReport,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConceptSearchHit {
    pub id: String,
    pub title: String,
    pub aliases: Vec<String>,
    pub definition_summary: String,
    pub match_tier: String,
    pub inbound_degree: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchReport {
    pub query: String,
    pub category_filter: Option<String>,
    pub total_concept_hits: usize,
    pub concept_hits: Vec<ConceptSearchHit>,
    pub concordance: ConcordanceReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelationEdgeV1 {
    pub direction: String,
    pub source_id: String,
    pub origin: String,
    pub raw_target: String,
    pub display_text: Option<String>,
    pub subpath_kind: String,
    pub subpath: Option<String>,
    pub line: u32,
    pub utf8_start: usize,
    pub utf8_end: usize,
    pub resolution_kind: String,
    pub resolved_id: Option<String>,
    pub candidates: Vec<String>,
    pub context_snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelationReportV1 {
    pub schema_version: u32,
    pub focus_id: String,
    pub focus_title: String,
    pub depth: u8,
    pub outgoing: Vec<RelationEdgeV1>,
    pub incoming: Vec<RelationEdgeV1>,
    pub neighbor_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnresolvedTermEntry {
    pub target: String,
    pub reference_count: usize,
    pub citing_note_count: usize,
    pub citing_notes: Vec<String>,
    pub origins: Vec<String>,
    pub alias_hint_target: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteFrontmatterIssue {
    pub note_id: String,
    pub severity: String,
    pub code: String,
    pub property: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkIssue {
    pub source_id: String,
    pub origin: String,
    pub raw_target: String,
    pub line: u32,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub healthy: bool,
    pub error_count: usize,
    pub warning_count: usize,
    pub info_count: usize,
    pub profile_issues: Vec<ProfileDiagnostic>,
    pub path_collisions: Vec<Vec<String>>,
    pub shadow_collisions: Vec<AmbiguousTermDiagnostic>,
    pub ambiguous_lexicon_terms: Vec<AmbiguousTermDiagnostic>,
    pub ambiguous_links: Vec<LinkIssue>,
    pub broken_fragments: Vec<LinkIssue>,
    pub bare_alias_links: Vec<LinkIssue>,
    pub frontmatter_issues: Vec<NoteFrontmatterIssue>,
    pub orphan_concepts: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadSyncPolicy {
    /// Opportunistically drain `dirty_paths.log` without blocking, and initialize or rebuild the
    /// disposable SQLite cache if missing or on a different schema version.
    Auto,
    /// Force an incremental vault sync before reading.
    Force,
    /// Never perform a full or dirty-path sync; fail immediately if no valid snapshot is initialized.
    Never,
}

std::thread_local! {
    static NO_SYNC_READ_OVERRIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Scopes read queries on the current thread so `--no-sync` suppresses both cold full-vault
/// auto-initialization and opportunistic dirty-path draining while write pre-checks remain safe.
pub fn with_no_sync_override<R>(no_sync: bool, f: impl FnOnce() -> R) -> R {
    struct ResetGuard(bool);
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            NO_SYNC_READ_OVERRIDE.with(|c| c.set(self.0));
        }
    }
    let prev = NO_SYNC_READ_OVERRIDE.with(|c| {
        let old = c.get();
        c.set(no_sync);
        old
    });
    let _guard = ResetGuard(prev);
    f()
}

fn is_no_sync_override_active() -> bool {
    NO_SYNC_READ_OVERRIDE.with(std::cell::Cell::get)
}

/// Executes `op` inside a single read-only WAL snapshot transaction.
/// Automatically drains any deferred `dirty_paths.log` entries from non-blocking `cnx cap` calls
/// and rebuilds the disposable SQLite cache if missing or on a different schema version.
pub(crate) fn with_snapshot<T, F>(
    profile: &ResolvedVaultProfile,
    force_sync: bool,
    op: F,
) -> Result<(SnapshotMeta, T), StoreError>
where
    F: FnOnce(&Connection, &InternalMeta) -> Result<T, StoreError>,
{
    let policy = if force_sync {
        ReadSyncPolicy::Force
    } else if is_no_sync_override_active() {
        ReadSyncPolicy::Never
    } else {
        ReadSyncPolicy::Auto
    };
    with_snapshot_policy(profile, policy, op)
}

pub(crate) fn with_snapshot_policy<T, F>(
    profile: &ResolvedVaultProfile,
    policy: ReadSyncPolicy,
    op: F,
) -> Result<(SnapshotMeta, T), StoreError>
where
    F: FnOnce(&Connection, &InternalMeta) -> Result<T, StoreError>,
{
    let mut dirty_drain_err: Option<StoreError> = None;
    match policy {
        ReadSyncPolicy::Force => {
            sync_vault(profile, SyncOptions::default())?;
        }
        ReadSyncPolicy::Auto => {
            if has_dirty_rel_paths(profile)
                && let Err(err) = try_sync_dirty_paths_nonblocking(profile)
            {
                dirty_drain_err = Some(err);
            }
        }
        ReadSyncPolicy::Never => {}
    }

    let cold_open_err: StoreError = match open_store_readonly(profile) {
        Ok(mut conn) => {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
            match read_internal_meta_opt(&tx, profile) {
                Ok(Some(internal)) => {
                    let out = op(&tx, &internal)?;
                    return Ok((internal.public, out));
                }
                Ok(None) => StoreError::IndexNotInitialized {
                    vault_id: profile.vault_id.clone(),
                    vault_root: display_clean_path(&profile.vault_root),
                },
                Err(
                    err @ (StoreError::SchemaVersionMismatch { .. }
                    | StoreError::CorruptMetadata { .. }),
                ) => err,
                Err(err) => return Err(err),
            }
        }
        Err(err @ StoreError::IndexNotInitialized { .. }) => err,
        Err(err) => return Err(err),
    };

    if policy == ReadSyncPolicy::Never {
        return Err(cold_open_err);
    }
    if let Some(err) = dirty_drain_err {
        return Err(err);
    }

    // Targeted sync rechecks metadata under refresh.lock. Only the first cold
    // reader walks the vault. Explicit sync --rebuild still forces a rebuild.
    sync_paths(profile, &[])?;
    let mut conn = open_store_readonly(profile)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let internal =
        read_internal_meta_opt(&tx, profile)?.ok_or_else(|| StoreError::IndexNotInitialized {
            vault_id: profile.vault_id.clone(),
            vault_root: display_clean_path(&profile.vault_root),
        })?;
    let out = op(&tx, &internal)?;
    Ok((internal.public, out))
}

pub fn get_term(
    profile: &ResolvedVaultProfile,
    term: &str,
    include_full_body: bool,
    force_sync: bool,
    mention_limit: usize,
) -> Result<(SnapshotMeta, GetOutcome), StoreError> {
    with_snapshot(profile, force_sync, |tx, _| {
        let matches = lookup_concept_ids_in_db(tx, term)?;
        if matches.len() > 1 {
            return Ok(GetOutcome::Ambiguous {
                query: term.to_string(),
                candidates: matches,
            });
        }
        if let Some(note_id) = matches.first() {
            let card = load_concept_card(tx, profile, note_id, include_full_body, mention_limit)?;
            return Ok(GetOutcome::Concept {
                card: Box::new(card),
            });
        }

        let concordance = query_concordance_in_tx(tx, term, None, mention_limit, true)?;
        Ok(GetOutcome::ConcordanceFallback { concordance })
    })
}

pub fn search_vault(
    profile: &ResolvedVaultProfile,
    query: &str,
    category_filter: Option<&str>,
    segments_only: bool,
    limit: usize,
    force_sync: bool,
) -> Result<(SnapshotMeta, SearchReport), StoreError> {
    search_vault_with_options(
        profile,
        query,
        category_filter,
        segments_only,
        limit,
        force_sync,
        false,
    )
}

pub fn search_vault_with_options(
    profile: &ResolvedVaultProfile,
    query: &str,
    category_filter: Option<&str>,
    segments_only: bool,
    limit: usize,
    force_sync: bool,
    skip_concordance_when_concepts_match: bool,
) -> Result<(SnapshotMeta, SearchReport), StoreError> {
    search_vault_with_filters(
        profile,
        query,
        category_filter,
        None,
        segments_only,
        limit,
        force_sync,
        skip_concordance_when_concepts_match,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn search_vault_with_filters(
    profile: &ResolvedVaultProfile,
    query: &str,
    category_filter: Option<&str>,
    path_prefix: Option<&str>,
    segments_only: bool,
    limit: usize,
    force_sync: bool,
    skip_concordance_when_concepts_match: bool,
) -> Result<(SnapshotMeta, SearchReport), StoreError> {
    with_snapshot(profile, force_sync, |tx, _| {
        let allowed_by_cat = resolve_category_filter_in_db(tx, category_filter)?;
        let allowed_by_path = resolve_path_filter_in_db(tx, path_prefix)?;
        let allowed_notes = match (allowed_by_cat, allowed_by_path) {
            (Some(a), Some(b)) => Some(a.intersection(&b).cloned().collect()),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let (concept_hits, total_concept_hits) =
            rank_concepts_in_tx(tx, query, allowed_notes.as_ref(), segments_only, limit)?;
        let concordance = if skip_concordance_when_concepts_match && !concept_hits.is_empty() {
            ConcordanceReport {
                query: query.to_string(),
                occurrence_count: 0,
                segment_count: 0,
                unresolved_reference_count: 0,
                passages: Vec::new(),
            }
        } else {
            query_concordance_in_tx(tx, query, allowed_notes.as_ref(), limit, false)?
        };

        Ok(SearchReport {
            query: query.to_string(),
            category_filter: category_filter.map(str::to_string),
            total_concept_hits,
            concept_hits,
            concordance,
        })
    })
}

fn resolve_path_filter_in_db(
    tx: &Connection,
    path_prefix: Option<&str>,
) -> Result<Option<HashSet<String>>, StoreError> {
    let Some(raw) = path_prefix else {
        return Ok(None);
    };
    let clean = raw.trim().replace('\\', "/");
    let norm = clean.trim_matches('/');
    if norm.is_empty() || norm == "." {
        return Ok(None);
    }
    let folded_prefix = fold_str(norm);
    let prefix_lo = format!("{folded_prefix}/");
    let prefix_hi = format!("{folded_prefix}0");
    let mut stmt = tx.prepare_cached(
        "SELECT rel_path FROM notes
         WHERE folded_rel_path = ?1
            OR (folded_rel_path >= ?2 AND folded_rel_path < ?3)",
    )?;
    let rows = stmt.query_map(params![&folded_prefix, &prefix_lo, &prefix_hi], |r| {
        r.get::<_, String>(0)
    })?;
    let mut allowed = HashSet::new();
    for row in rows {
        allowed.insert(row?);
    }
    Ok(Some(allowed))
}

pub fn query_relations(
    profile: &ResolvedVaultProfile,
    term: &str,
    depth: u8,
    force_sync: bool,
) -> Result<(SnapshotMeta, Option<RelationReportV1>), StoreError> {
    with_snapshot(profile, force_sync, |tx, _| {
        let Some(focus_id) = require_unique_concept_id_in_db(tx, term)? else {
            return Ok(None);
        };
        let focus_title: String = tx
            .query_row(
                "SELECT title FROM notes WHERE rel_path = ?1",
                [&focus_id],
                |r| r.get(0),
            )
            .unwrap_or_else(|_| basename_stem(&focus_id).to_string());

        let effective_depth = depth.clamp(1, 2);
        let outgoing = fetch_edges_from(tx, &focus_id, "outgoing")?;
        let incoming = fetch_edges_to(tx, &focus_id, "incoming")?;

        let mut neighbors: BTreeSet<String> = BTreeSet::new();
        for e in &outgoing {
            if let Some(ref tid) = e.resolved_id
                && tid != &focus_id
            {
                neighbors.insert(tid.clone());
            }
        }
        for e in &incoming {
            if e.source_id != focus_id {
                neighbors.insert(e.source_id.clone());
            }
        }

        if effective_depth == 2 && !neighbors.is_empty() {
            let hop1: Vec<String> = neighbors.iter().cloned().collect();
            for chunk in hop1.chunks(400) {
                let placeholders = std::iter::repeat_n("?", chunk.len())
                    .collect::<Vec<_>>()
                    .join(", ");

                let sql_out = format!(
                    "SELECT DISTINCT resolved_rel_path FROM links
                     WHERE source_rel_path IN ({placeholders}) AND resolved_rel_path IS NOT NULL"
                );
                let mut stmt_out = tx.prepare(&sql_out)?;
                let out_rows = stmt_out
                    .query_map(params_from_iter(chunk.iter()), |r| r.get::<_, String>(0))?;
                for r in out_rows {
                    let tid = r?;
                    if tid != focus_id {
                        neighbors.insert(tid);
                    }
                }

                let sql_in = format!(
                    "SELECT DISTINCT source_rel_path FROM links
                     WHERE resolved_rel_path IN ({placeholders})"
                );
                let mut stmt_in = tx.prepare(&sql_in)?;
                let in_rows =
                    stmt_in.query_map(params_from_iter(chunk.iter()), |r| r.get::<_, String>(0))?;
                for r in in_rows {
                    let sid = r?;
                    if sid != focus_id {
                        neighbors.insert(sid);
                    }
                }
            }
        }

        Ok(Some(RelationReportV1 {
            schema_version: 1,
            focus_id,
            focus_title,
            depth: effective_depth,
            outgoing,
            incoming,
            neighbor_ids: neighbors.into_iter().collect(),
        }))
    })
}

fn compute_vault_graph_edge_count(conn: &Connection) -> Result<usize, rusqlite::Error> {
    conn.query_row(
        "SELECT COUNT(*) FROM (
             SELECT 1
             FROM links l
             JOIN notes ns ON ns.rel_path = l.source_rel_path AND ns.is_corpus_only = 0
             JOIN notes nd ON nd.rel_path = l.resolved_rel_path AND nd.is_corpus_only = 0
             WHERE l.resolved_rel_path IS NOT NULL AND l.source_rel_path != l.resolved_rel_path
             GROUP BY l.source_rel_path, l.resolved_rel_path,
                      CASE WHEN l.origin = 'body_embed' THEN 'embed' ELSE 'link' END
         )",
        [],
        |r| Ok(r.get::<_, i64>(0)? as usize),
    )
}

pub fn query_display_graph(
    profile: &ResolvedVaultProfile,
    focus_term: Option<&str>,
    limits: GraphBudgetLimits,
    force_sync: bool,
) -> Result<(SnapshotMeta, Option<DisplayGraphPayload>), StoreError> {
    with_snapshot(profile, force_sync, |tx, _internal| {
        let current_id = match focus_term {
            Some(t) => {
                let Some(fid) = require_unique_concept_id_in_db(tx, t)? else {
                    return Ok(None);
                };
                Some(fid)
            }
            None => None,
        };

        if let Some(ref fid) = current_id {
            return Ok(Some(load_focused_display_graph_in_tx(tx, fid, limits)?));
        }

        let vault_total_nodes: usize = tx.query_row(
            "SELECT COUNT(*) FROM notes WHERE is_corpus_only = 0",
            [],
            |r| Ok(r.get::<_, i64>(0)? as usize),
        )?;
        let vault_total_edges = compute_vault_graph_edge_count(tx)?;
        let global_node_cap = (limits.max_nodes.max(1) * 4).clamp(128, 2000);

        let mut nodes: Vec<DisplayGraphNode> = {
            let mut stmt = tx.prepare_cached(
                "SELECT rel_path, title
                 FROM notes
                 WHERE is_corpus_only = 0
                 ORDER BY inbound_degree DESC, rel_path ASC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map([global_node_cap as i64], |r| {
                let id: String = r.get(0)?;
                let title: String = r.get(1)?;
                let url = format!("/{}/", strip_md_ext(&id));
                Ok(DisplayGraphNode {
                    id,
                    title,
                    url,
                    degree: 0,
                })
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        nodes.sort_by(|a, b| a.id.cmp(&b.id));

        let id_vec: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
        let edges = load_induced_display_edges_in_tx(tx, &id_vec)?;

        let mut payload = prune_display_graph(&nodes, &edges, limits, None);
        payload.total_nodes = vault_total_nodes;
        payload.total_edges = vault_total_edges;
        if payload.status != "stats_only" {
            let is_partial =
                payload.nodes.len() < vault_total_nodes || payload.edges.len() < vault_total_edges;
            payload.partial = is_partial;
            payload.status = if is_partial {
                "partial".to_string()
            } else {
                "complete".to_string()
            };
        }

        Ok(Some(payload))
    })
}

fn load_induced_display_edges_in_tx(
    conn: &Connection,
    sorted_node_ids: &[String],
) -> Result<Vec<DisplayGraphEdge>, rusqlite::Error> {
    if sorted_node_ids.len() <= 1 {
        return Ok(Vec::new());
    }
    let node_set: HashSet<&str> = sorted_node_ids.iter().map(String::as_str).collect();
    let mut edges = Vec::new();
    for chunk in sorted_node_ids.chunks(400) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT source_rel_path, resolved_rel_path,
                    CASE WHEN origin = 'body_embed' THEN 'embed' ELSE 'link' END AS edge_kind,
                    COUNT(*)
             FROM links
             WHERE source_rel_path IN ({placeholders})
               AND resolved_rel_path IS NOT NULL
               AND source_rel_path != resolved_rel_path
             GROUP BY source_rel_path, resolved_rel_path, edge_kind
             ORDER BY source_rel_path, resolved_rel_path, edge_kind"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(chunk.iter()), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)? as usize,
            ))
        })?;
        for r in rows {
            let (src, dst, kind, count) = r?;
            if node_set.contains(src.as_str()) && node_set.contains(dst.as_str()) {
                edges.push(DisplayGraphEdge {
                    source: src,
                    target: dst,
                    kind,
                    count,
                });
            }
        }
    }
    Ok(edges)
}

fn load_focused_display_graph_in_tx(
    conn: &Connection,
    focus_id: &str,
    limits: GraphBudgetLimits,
) -> Result<DisplayGraphPayload, rusqlite::Error> {
    let bfs_node_cap = (limits.max_nodes.max(1) * 4).clamp(64, 2000);
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut frontier: Vec<String> = vec![focus_id.to_string()];
    let mut bfs_truncated = false;
    visited.insert(focus_id.to_string());

    for _hop in 0..3 {
        if frontier.is_empty() {
            break;
        }
        if visited.len() >= bfs_node_cap {
            bfs_truncated = true;
            break;
        }
        let mut next_frontier = Vec::new();
        for chunk in frontier.chunks(400) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(", ");

            let sql_out = format!(
                "SELECT DISTINCT l.resolved_rel_path
                 FROM links l
                 JOIN notes nd ON nd.rel_path = l.resolved_rel_path
                 WHERE l.source_rel_path IN ({placeholders})
                   AND l.resolved_rel_path IS NOT NULL
                   AND l.resolved_rel_path != l.source_rel_path
                   AND nd.is_corpus_only = 0
                 ORDER BY l.resolved_rel_path"
            );
            let mut stmt_out = conn.prepare(&sql_out)?;
            for r in
                stmt_out.query_map(params_from_iter(chunk.iter()), |r| r.get::<_, String>(0))?
            {
                let cand = r?;
                if visited.len() >= bfs_node_cap {
                    if !visited.contains(&cand) {
                        bfs_truncated = true;
                        break;
                    }
                    continue;
                }
                if visited.insert(cand.clone()) {
                    next_frontier.push(cand);
                }
            }
            if bfs_truncated {
                break;
            }

            let sql_in = format!(
                "SELECT DISTINCT l.source_rel_path
                 FROM links l
                 JOIN notes ns ON ns.rel_path = l.source_rel_path
                 WHERE l.resolved_rel_path IN ({placeholders})
                   AND l.source_rel_path != l.resolved_rel_path
                   AND ns.is_corpus_only = 0
                 ORDER BY l.source_rel_path"
            );
            let mut stmt_in = conn.prepare(&sql_in)?;
            for r in stmt_in.query_map(params_from_iter(chunk.iter()), |r| r.get::<_, String>(0))? {
                let cand = r?;
                if visited.len() >= bfs_node_cap {
                    if !visited.contains(&cand) {
                        bfs_truncated = true;
                        break;
                    }
                    continue;
                }
                if visited.insert(cand.clone()) {
                    next_frontier.push(cand);
                }
            }
            if bfs_truncated {
                break;
            }
        }
        frontier = next_frontier;
    }
    if !frontier.is_empty() {
        // Additional hops may exist beyond the 3-hop window; check if any unvisited neighbor exists.
        'probe: for chunk in frontier.chunks(400) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(", ");
            let sql_probe = format!(
                "SELECT l.resolved_rel_path FROM links l
                 JOIN notes nd ON nd.rel_path = l.resolved_rel_path
                 WHERE l.source_rel_path IN ({placeholders})
                   AND l.resolved_rel_path IS NOT NULL
                   AND l.resolved_rel_path != l.source_rel_path
                   AND nd.is_corpus_only = 0
                 UNION
                 SELECT l.source_rel_path FROM links l
                 JOIN notes ns ON ns.rel_path = l.source_rel_path
                 WHERE l.resolved_rel_path IN ({placeholders})
                   AND l.source_rel_path != l.resolved_rel_path
                   AND ns.is_corpus_only = 0"
            );
            let mut stmt = conn.prepare(&sql_probe)?;
            let both: Vec<&String> = chunk.iter().chain(chunk.iter()).collect();
            for r in stmt.query_map(params_from_iter(both), |r| r.get::<_, String>(0))? {
                if !visited.contains(&r?) {
                    bfs_truncated = true;
                    break 'probe;
                }
            }
        }
    }

    let id_vec: Vec<String> = visited.into_iter().collect();
    let mut nodes = Vec::with_capacity(id_vec.len());
    for chunk in id_vec.chunks(400) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT rel_path, title FROM notes WHERE rel_path IN ({placeholders}) ORDER BY rel_path"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(chunk.iter()), |r| {
            let id: String = r.get(0)?;
            let title: String = r.get(1)?;
            let url = format!("/{}/", strip_md_ext(&id));
            Ok(DisplayGraphNode {
                id,
                title,
                url,
                degree: 0,
            })
        })?;
        for r in rows {
            nodes.push(r?);
        }
    }

    let edges = load_induced_display_edges_in_tx(conn, &id_vec)?;

    let mut payload = prune_display_graph(&nodes, &edges, limits, Some(focus_id));
    if payload.status != "stats_only" && bfs_truncated {
        payload.partial = true;
        payload.status = "partial".to_string();
    }
    Ok(payload)
}

/// Derives idempotent `PatchProposal` items directly from persisted `implicit_mentions` and `links`
/// without rebuilding `ConceptLexicon`, cloning `Jieba`, or scanning notes outside `write_roots`.
pub fn preview_autolinks(
    profile: &ResolvedVaultProfile,
    path_filter: Option<&str>,
    force_sync: bool,
) -> Result<(SnapshotMeta, Vec<PatchProposal>), StoreError> {
    with_snapshot(profile, force_sync, |tx, _| {
        if !profile.autolink.enabled || profile.write_roots.is_empty() {
            return Ok(Vec::new());
        }

        let target_sources: Option<Vec<String>> = if let Some(filter) = path_filter {
            let clean = filter.trim().replace('\\', "/");
            let exact = lookup_concept_ids_in_db(tx, &clean)?;
            let candidates = if !exact.is_empty() {
                exact
            } else {
                let base = clean.trim_end_matches('/');
                let prefix_lo = format!("{base}/");
                let prefix_hi = format!("{base}0");
                let mut stmt = tx.prepare(
                    "SELECT rel_path FROM notes
                     WHERE rel_path = ?1 OR (rel_path >= ?2 AND rel_path < ?3)
                     ORDER BY rel_path",
                )?;
                stmt.query_map(params![clean, prefix_lo, prefix_hi], |r| {
                    r.get::<_, String>(0)
                })?
                .collect::<Result<Vec<_>, _>>()?
            };
            Some(
                candidates
                    .into_iter()
                    .filter(|p| profile.is_within_write_roots(p))
                    .collect(),
            )
        } else {
            None
        };

        if let Some(ref list) = target_sources
            && list.is_empty()
        {
            return Ok(Vec::new());
        }

        let mention_rows = collect_autolink_mention_rows(tx, profile, target_sources.as_deref())?;

        if mention_rows.is_empty() {
            return Ok(Vec::new());
        }

        let referenced_targets: BTreeSet<String> =
            mention_rows.iter().map(|r| r.2.clone()).collect();
        let emitter = PortableTargetEmitter::load_for_targets(tx, &referenced_targets)?;

        let mut seg_stmt = tx.prepare_cached(
            "SELECT start_line, utf8_start, raw_text FROM segments WHERE segment_id = ?1",
        )?;
        let mut cached_seg: Option<(i64, u32, usize, String)> = None;
        let mut proposals = Vec::with_capacity(mention_rows.len());

        for (src_rel, file_blake3, target_rel, u_start_i, u_end_i, seg_id) in mention_rows {
            if cached_seg.as_ref().is_none_or(|c| c.0 != seg_id) {
                let loaded = seg_stmt.query_row([seg_id], |r| {
                    Ok((
                        seg_id,
                        r.get::<_, i64>(0)? as u32,
                        r.get::<_, i64>(1)? as usize,
                        r.get::<_, String>(2)?,
                    ))
                })?;
                cached_seg = Some(loaded);
            }
            let &(_, seg_start_line, seg_u_start, ref seg_raw) = cached_seg.as_ref().unwrap();
            let u_start = u_start_i as usize;
            let u_end = u_end_i as usize;
            if u_start < seg_u_start || u_end < u_start || (u_end - seg_u_start) > seg_raw.len() {
                continue;
            }
            let rel_s = u_start - seg_u_start;
            let rel_e = u_end - seg_u_start;
            if !seg_raw.is_char_boundary(rel_s) || !seg_raw.is_char_boundary(rel_e) {
                continue;
            }

            let surface = &seg_raw[rel_s..rel_e];
            let Some(replacement) = emitter.format_wikilink_for_surface(&target_rel, surface)
            else {
                continue;
            };
            let line_offset = seg_raw[..rel_s].bytes().filter(|&b| b == b'\n').count() as u32;

            proposals.push(PatchProposal {
                vault_id: profile.vault_id.clone(),
                source_rel_path: src_rel,
                source_blake3: file_blake3,
                target_id: target_rel,
                line: seg_start_line + line_offset,
                utf8_start: u_start,
                utf8_end: u_end,
                expected_slice: surface.to_string(),
                replacement,
            });
        }

        Ok(proposals)
    })
}

type RawPreviewMentionRow = (String, String, String, i64, i64, i64);

const AUTOLINK_PREVIEW_SELECT_FROM: &str = "\
SELECT m.source_rel_path, n.file_blake3, m.target_rel_path, m.utf8_start, m.utf8_end,
       m.segment_id
FROM implicit_mentions m
JOIN notes n ON n.rel_path = m.source_rel_path";

const AUTOLINK_PREVIEW_FIRST_UNLINKED_PREDICATE: &str = "\
NOT EXISTS (
    SELECT 1 FROM links l
    WHERE l.source_rel_path = m.source_rel_path
      AND l.resolved_rel_path = m.target_rel_path
      AND l.origin != 'frontmatter_category'
)
AND m.mention_id = (
    SELECT m2.mention_id FROM implicit_mentions m2
    WHERE m2.source_rel_path = m.source_rel_path
      AND m2.target_rel_path = m.target_rel_path
    ORDER BY m2.utf8_start ASC, m2.mention_id ASC
    LIMIT 1
)";

fn map_preview_mention_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawPreviewMentionRow> {
    Ok((
        r.get::<_, String>(0)?,
        r.get::<_, String>(1)?,
        r.get::<_, String>(2)?,
        r.get::<_, i64>(3)?,
        r.get::<_, i64>(4)?,
        r.get::<_, i64>(5)?,
    ))
}

fn collect_autolink_mention_rows(
    conn: &Connection,
    profile: &ResolvedVaultProfile,
    target_sources: Option<&[String]>,
) -> Result<Vec<RawPreviewMentionRow>, rusqlite::Error> {
    if let Some(sources) = target_sources {
        let sql = format!(
            "{AUTOLINK_PREVIEW_SELECT_FROM}
             WHERE m.source_rel_path = ?1
               AND {AUTOLINK_PREVIEW_FIRST_UNLINKED_PREDICATE}
             ORDER BY m.utf8_start"
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let mut acc = Vec::new();
        for src in sources {
            for r in stmt.query_map([src], map_preview_mention_row)? {
                acc.push(r?);
            }
        }
        Ok(acc)
    } else if !profile.is_within_write_roots("") && profile.write_roots.len() <= 64 {
        let mut clauses = Vec::with_capacity(profile.write_roots.len());
        let mut bind_vals: Vec<String> = Vec::with_capacity(profile.write_roots.len() * 3);
        for raw_root in &profile.write_roots {
            let clean = raw_root.trim_matches('/');
            if clean.is_empty() {
                continue;
            }
            clauses.push(
                "(m.source_rel_path = ? OR (m.source_rel_path >= ? AND m.source_rel_path < ?))",
            );
            bind_vals.push(clean.to_string());
            bind_vals.push(format!("{clean}/"));
            bind_vals.push(format!("{clean}0"));
        }
        if clauses.is_empty() {
            return Ok(Vec::new());
        }
        let scope_pred = clauses.join(" OR ");
        let sql = format!(
            "{AUTOLINK_PREVIEW_SELECT_FROM}
             WHERE ({scope_pred})
               AND {AUTOLINK_PREVIEW_FIRST_UNLINKED_PREDICATE}
             ORDER BY m.source_rel_path, m.utf8_start"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut acc = Vec::new();
        for r in stmt.query_map(params_from_iter(bind_vals.iter()), map_preview_mention_row)? {
            let row = r?;
            if profile.is_within_write_roots(&row.0) {
                acc.push(row);
            }
        }
        Ok(acc)
    } else {
        let sql = format!(
            "{AUTOLINK_PREVIEW_SELECT_FROM}
             WHERE {AUTOLINK_PREVIEW_FIRST_UNLINKED_PREDICATE}
             ORDER BY m.source_rel_path, m.utf8_start"
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let mut acc = Vec::new();
        for r in stmt.query_map([], map_preview_mention_row)? {
            let row = r?;
            if profile.is_within_write_roots(&row.0) {
                acc.push(row);
            }
        }
        Ok(acc)
    }
}

pub fn query_unresolved_with_total(
    profile: &ResolvedVaultProfile,
    limit: usize,
    force_sync: bool,
) -> Result<(SnapshotMeta, (Vec<UnresolvedTermEntry>, usize)), StoreError> {
    with_snapshot(profile, force_sync, |tx, _| {
        Ok(collect_unresolved_in_tx(tx, limit)?)
    })
}

pub fn run_doctor(
    profile: &ResolvedVaultProfile,
    force_sync: bool,
) -> Result<(SnapshotMeta, DoctorReport), StoreError> {
    with_snapshot(profile, force_sync, |tx, _| {
        let profile_issues = profile.check_publish_consistency();

        let symbols = load_symbol_table_from_db(tx)?;
        let path_collisions = symbols.case_or_nfc_path_collisions();

        let mut shadow_collisions = Vec::new();
        for (folded_sh, sh_paths) in &symbols.shadow_basenames {
            if let Some(indexed_list) = symbols.notes_by_folded_basename.get(folded_sh)
                && !indexed_list.is_empty()
            {
                let mut cands = indexed_list.clone();
                cands.extend(sh_paths.iter().map(|s| format!("shadow:{s}")));
                shadow_collisions.push(AmbiguousTermDiagnostic {
                    folded_term: folded_sh.clone(),
                    candidate_notes: cands,
                });
            }
        }
        shadow_collisions.sort_by(|a, b| a.folded_term.cmp(&b.folded_term));

        let ambiguous_lexicon_terms =
            collect_ambiguous_lexicon_terms_from_symbols(&symbols, profile);
        let ambiguous_links = collect_link_issues_by_kind(tx, ResolutionKind::Ambiguous)?;
        let broken_fragments = collect_link_issues_by_kind(tx, ResolutionKind::BrokenFragment)?;

        let mut bare_alias_links = Vec::new();
        {
            let mut stmt = tx.prepare_cached(
                "SELECT source_rel_path, origin, raw_target, line, alias_hint_target
                 FROM links
                 WHERE resolution_kind = ?1 AND alias_hint_target IS NOT NULL
                 ORDER BY source_rel_path, line",
            )?;
            let rows = stmt.query_map([ResolutionKind::Missing.as_str()], |r| {
                let hint: String = r.get(4)?;
                let raw_t: String = r.get(2)?;
                Ok(LinkIssue {
                    source_id: r.get(0)?,
                    origin: r.get(1)?,
                    raw_target: raw_t.clone(),
                    line: r.get::<_, i64>(3)? as u32,
                    detail: format!(
                        "bare alias link does not resolve by filename; rewrite using target filename as [[{}|{}]]",
                        basename_stem(&hint),
                        raw_t
                    ),
                })
            })?;
            for r in rows {
                bare_alias_links.push(r?);
            }
        }

        let mut frontmatter_issues = Vec::new();
        {
            let mut stmt = tx.prepare_cached(
                "SELECT rel_path, diagnostics_json FROM notes
                 WHERE diagnostics_json != '[]' ORDER BY rel_path",
            )?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for r in rows {
                let (note_id, diag_j) = r?;
                let diags: Vec<FrontmatterDiagnostic> = serde_json::from_str(&diag_j)?;
                for d in diags {
                    frontmatter_issues.push(NoteFrontmatterIssue {
                        note_id: note_id.clone(),
                        severity: d.severity,
                        code: d.code,
                        property: d.property,
                        message: d.message,
                    });
                }
            }
        }

        let orphan_concepts = query_orphan_concepts_in_tx(tx)?;

        let profile_errors = profile_issues
            .iter()
            .filter(|i| i.severity == "error")
            .count();
        let profile_warnings = profile_issues.len() - profile_errors;
        let fm_errors = frontmatter_issues
            .iter()
            .filter(|i| i.severity == "error")
            .count();
        let fm_warnings = frontmatter_issues.len() - fm_errors;

        let error_count = profile_errors
            + path_collisions.len()
            + ambiguous_links.len()
            + broken_fragments.len()
            + fm_errors;
        let warning_count = profile_warnings
            + shadow_collisions.len()
            + ambiguous_lexicon_terms.len()
            + bare_alias_links.len()
            + fm_warnings;
        let info_count = orphan_concepts.len();

        let healthy = error_count == 0;

        Ok(DoctorReport {
            healthy,
            error_count,
            warning_count,
            info_count,
            profile_issues,
            path_collisions,
            shadow_collisions,
            ambiguous_lexicon_terms,
            ambiguous_links,
            broken_fragments,
            bare_alias_links,
            frontmatter_issues,
            orphan_concepts,
        })
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultStats {
    pub indexed_notes: usize,
    pub indexed_concepts: usize,
    pub corpus_only_notes: usize,
    pub indexed_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileInfo {
    pub path: String,
    pub name: String,
    pub title: String,
    pub size: u64,
    pub mtime_ns: i64,
    pub is_corpus_only: bool,
    pub aliases: Vec<String>,
    pub description: Option<String>,
    pub categories: Vec<String>,
    pub outgoing_count: usize,
    pub backlink_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileReadOutput {
    pub path: String,
    pub name: String,
    pub content: String,
}

pub fn query_vault_stats(
    profile: &ResolvedVaultProfile,
    force_sync: bool,
) -> Result<(SnapshotMeta, VaultStats), StoreError> {
    with_snapshot(profile, force_sync, |tx, _internal| {
        let mut stmt = tx.prepare_cached(
            "SELECT
                COUNT(*),
                COALESCE(SUM(CASE WHEN is_corpus_only = 0 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN is_corpus_only != 0 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(file_size), 0)
             FROM notes",
        )?;
        let (notes, concepts, corpus_only, bytes): (i64, i64, i64, i64) =
            stmt.query_row([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        Ok(VaultStats {
            indexed_notes: notes.max(0) as usize,
            indexed_concepts: concepts.max(0) as usize,
            corpus_only_notes: corpus_only.max(0) as usize,
            indexed_bytes: bytes.max(0) as u64,
        })
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwitcherNoteItem {
    pub id: String,
    pub file_blake3: String,
    pub display_path: String,
    pub title: String,
    pub aliases: Vec<String>,
    pub mtime_ns: i64,
    pub inbound_degree: usize,
}

pub struct SwitcherData {
    pub notes: Vec<SwitcherNoteItem>,
    pub categories: Vec<String>,
}

/// Read notes and frequently used category targets from the same vault snapshot.
pub fn query_switcher_notes(
    profile: &ResolvedVaultProfile,
    force_sync: bool,
    known: Option<&SnapshotMeta>,
) -> Result<(SnapshotMeta, Option<SwitcherData>), StoreError> {
    with_snapshot(profile, force_sync, |tx, internal| {
        // Compare inside the same WAL snapshot as the actual rows. A rebuilt
        // database may reuse a generation, so include vault and commit time.
        if known == Some(&internal.public) {
            return Ok(None);
        }
        let mut alias_map: HashMap<String, Vec<String>> = HashMap::new();
        {
            let mut alias_stmt = tx.prepare_cached(
                "SELECT note_rel_path, alias FROM note_aliases ORDER BY note_rel_path, ordinal",
            )?;
            let alias_rows = alias_stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for row in alias_rows {
                let (rel_path, alias) = row?;
                alias_map.entry(rel_path).or_default().push(alias);
            }
        }

        let mut stmt = tx.prepare_cached(
            "SELECT rel_path, title, mtime_ns, inbound_degree, file_blake3
             FROM notes
             ORDER BY mtime_ns DESC, inbound_degree DESC, rel_path ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;

        let mut out = Vec::new();
        for row in rows {
            let (id, title, mtime_ns, inbound_degree, file_blake3) = row?;
            let display_path = strip_md_ext(&id).to_string();
            let aliases = alias_map.remove(&id).unwrap_or_default();
            out.push(SwitcherNoteItem {
                id,
                file_blake3,
                display_path,
                title,
                aliases,
                mtime_ns,
                inbound_degree: inbound_degree.max(0) as usize,
            });
        }
        let categories = tx
            .prepare_cached(
                "SELECT MIN(cat_name) FROM (
                     SELECT raw_target AS cat_name, folded_target AS f_key
                     FROM links
                     WHERE origin = 'frontmatter_category'
                     UNION ALL
                     SELECT category_name AS cat_name, folded_category AS f_key
                     FROM note_plain_categories
                 )
                 GROUP BY f_key ORDER BY COUNT(*) DESC, f_key",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(Some(SwitcherData {
            notes: out,
            categories,
        }))
    })
}

#[derive(Debug, Default, Serialize)]
pub struct SwitcherNotePreview {
    pub frontmatter: Option<String>,
    pub properties: Vec<crate::frontmatter::PreviewProperty>,
    pub excerpt: String,
}

/// Read only a bounded prefix of the indexed file. A stale or redirected path must
/// not mix another note's properties with the body of this index snapshot.
fn preview_frontmatter(
    profile: &ResolvedVaultProfile,
    rel_path: &str,
    signature: (i64, i64),
) -> Option<String> {
    const PREFIX_LIMIT: u64 = 64 * 1024;
    let path = profile.vault_root.join(rel_path);
    let resolved = profile
        .resolve_contained_target(&path, &profile.index_roots)
        .ok()?;
    if resolved != rel_path || crate::sync::should_ignore_rel_path(profile, &resolved) {
        return None;
    }
    let meta = path.metadata().ok()?;
    if !meta.is_file() || crate::sync::note_file_signature(&meta) != signature {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(PREFIX_LIMIT)
        .read_to_end(&mut bytes)
        .ok()?;
    // A partial last line at the byte limit might only look like a closing fence.
    if meta.len() > PREFIX_LIMIT {
        bytes.truncate(bytes.iter().rposition(|&b| b == b'\n')? + 1);
    }
    crate::frontmatter::frontmatter_source(std::str::from_utf8(&bytes).ok()?).map(str::to_owned)
}

/// Look up the exact switcher id before using any path. Keep the indexed excerpt
/// available even if the source file has gone offline since the last sync.
pub fn query_switcher_preview(
    profile: &ResolvedVaultProfile,
    id: &str,
) -> Result<SwitcherNotePreview, StoreError> {
    let mut conn = open_store_readonly(profile)?;
    let tx = conn.transaction()?;
    let Some((path, signature, description)) = tx.query_row(
        "SELECT rel_path, file_size, mtime_ns, substr(description, 1, 512) FROM notes WHERE rel_path = ?1",
        [id],
        |row| Ok((row.get::<_, String>(0)?, (row.get(1)?, row.get(2)?), row.get::<_, Option<String>>(3)?)),
    ).optional()? else {
        return Ok(SwitcherNotePreview::default());
    };
    let mut lines = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT substr(raw_text, 1, 512), block_id FROM segments WHERE note_rel_path = ?1 ORDER BY ordinal LIMIT 4",
        )?;
        let mut rows = stmt.query([&path])?;
        while let Some(row) = rows.next()? {
            let text: String = row.get(0)?;
            let block_id: Option<String> = row.get(1)?;
            let plain = build_plain_with_raw_map(&text, block_id.as_deref()).plain;
            if !plain.is_empty() && !lines.contains(&plain) {
                lines.push(plain);
            }
        }
    }
    tx.commit()?;
    let frontmatter = preview_frontmatter(profile, &path, signature);
    if frontmatter.is_none()
        && let Some(description) = description
    {
        let plain = build_plain_with_raw_map(&description, None).plain;
        if !plain.is_empty() && !lines.contains(&plain) {
            lines.insert(0, plain);
        }
    }
    let text = lines.join("\n");
    let excerpt = match text.char_indices().nth(480) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    };
    Ok(SwitcherNotePreview {
        properties: frontmatter
            .as_deref()
            .map(crate::frontmatter::preview_properties)
            .unwrap_or_default(),
        frontmatter,
        excerpt,
    })
}

/// Lists all indexed Markdown files in the vault, optionally restricted to `folder_prefix`.
pub fn query_files(
    profile: &ResolvedVaultProfile,
    folder_prefix: Option<&str>,
    force_sync: bool,
) -> Result<(SnapshotMeta, Vec<String>), StoreError> {
    with_snapshot(profile, force_sync, |tx, _internal| {
        let norm_folder = folder_prefix.and_then(|raw| {
            let clean = raw.trim().replace('\\', "/");
            let t = clean.trim_matches('/');
            (!t.is_empty() && t != ".").then(|| fold_str(t))
        });
        if let Some(f) = norm_folder {
            let prefix_lo = format!("{f}/");
            let prefix_hi = format!("{f}0");
            let mut stmt = tx.prepare_cached(
                "SELECT rel_path FROM notes
                 WHERE folded_rel_path = ?1
                    OR (folded_rel_path >= ?2 AND folded_rel_path < ?3)
                 ORDER BY rel_path",
            )?;
            let rows = stmt.query_map(params![&f, &prefix_lo, &prefix_hi], |r| {
                r.get::<_, String>(0)
            })?;
            return rows
                .collect::<Result<Vec<_>, _>>()
                .map_err(StoreError::from);
        }
        let mut stmt = tx.prepare_cached("SELECT rel_path FROM notes ORDER BY rel_path")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    })
}

/// Inspects metadata and link counts for any indexed file/note (resolved by path, filename, or alias).
pub fn query_file_info(
    profile: &ResolvedVaultProfile,
    target: &str,
    force_sync: bool,
) -> Result<(SnapshotMeta, Option<FileInfo>), StoreError> {
    with_snapshot(profile, force_sync, |tx, _internal| {
        let Some(rel_path) = require_unique_concept_id_in_db(tx, target)? else {
            return Ok(None);
        };
        let (title, size, mtime_ns, is_corpus_only, description, inbound_degree): (
            String,
            i64,
            i64,
            i32,
            Option<String>,
            i64,
        ) = tx
            .prepare_cached(
                "SELECT title, file_size, mtime_ns, is_corpus_only, description, inbound_degree
                 FROM notes WHERE rel_path = ?1",
            )?
            .query_row([&rel_path], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })?;

        let aliases: Vec<String> = {
            let mut stmt = tx.prepare_cached(
                "SELECT alias FROM note_aliases WHERE note_rel_path = ?1 ORDER BY alias",
            )?;
            let rows = stmt.query_map([&rel_path], |r| r.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let mut categories: Vec<String> = {
            let mut stmt = tx.prepare_cached(
                "SELECT raw_target FROM links
                 WHERE source_rel_path = ?1 AND origin = 'frontmatter_category'
                 ORDER BY link_id",
            )?;
            let rows = stmt.query_map([&rel_path], |r| r.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        {
            let mut stmt = tx.prepare_cached(
                "SELECT category_name FROM note_plain_categories
                 WHERE note_rel_path = ?1 ORDER BY ordinal",
            )?;
            let rows = stmt.query_map([&rel_path], |r| r.get::<_, String>(0))?;
            for row in rows {
                let name = row?;
                if !categories.contains(&name) {
                    categories.push(name);
                }
            }
        }
        let outgoing_count: i64 = tx
            .prepare_cached("SELECT COUNT(*) FROM links WHERE source_rel_path = ?1")?
            .query_row([&rel_path], |r| r.get(0))?;

        let name = rel_path.rsplit('/').next().unwrap_or(&rel_path).to_string();

        Ok(Some(FileInfo {
            path: rel_path,
            name,
            title,
            size: size.max(0) as u64,
            mtime_ns,
            is_corpus_only: is_corpus_only != 0,
            aliases,
            description,
            categories,
            outgoing_count: outgoing_count.max(0) as usize,
            backlink_count: inbound_degree.max(0) as usize,
        }))
    })
}

/// Reads the verbatim raw Markdown text of any indexed vault file (matching `obsidian read`).
pub fn read_file_note(
    profile: &ResolvedVaultProfile,
    target: &str,
    force_sync: bool,
) -> Result<(SnapshotMeta, Option<FileReadOutput>), StoreError> {
    with_snapshot(profile, force_sync, |tx, _internal| {
        let Some(rel_path) = require_unique_concept_id_in_db(tx, target)? else {
            return Ok(None);
        };
        let abs = profile.vault_root.join(&rel_path);
        let content =
            fs::read_to_string(&abs).map_err(|source| StoreError::Io { path: abs, source })?;
        let name = rel_path.rsplit('/').next().unwrap_or(&rel_path).to_string();
        Ok(Some(FileReadOutput {
            path: rel_path,
            name,
            content,
        }))
    })
}

/// Lists all indexed files with zero incoming links (matching `obsidian orphans`).
pub fn query_orphans(
    profile: &ResolvedVaultProfile,
    force_sync: bool,
) -> Result<(SnapshotMeta, Vec<String>), StoreError> {
    with_snapshot(profile, force_sync, |tx, _internal| {
        let mut stmt = tx.prepare_cached(
            "SELECT rel_path FROM notes WHERE inbound_degree = 0 ORDER BY rel_path",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    })
}

fn query_orphan_concepts_in_tx(tx: &Connection) -> Result<Vec<String>, StoreError> {
    let mut stmt = tx.prepare_cached(
        "SELECT n.rel_path
         FROM notes n
         WHERE n.is_corpus_only = 0
           AND n.inbound_degree = 0
           AND NOT EXISTS (
               SELECT 1 FROM links l_out
               WHERE l_out.source_rel_path = n.rel_path
                 AND l_out.resolved_rel_path IS NOT NULL
                 AND l_out.resolved_rel_path != n.rel_path
           )
         ORDER BY n.rel_path",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(StoreError::from)
}

/// Resolves `query` to at most one concept ID, returning `StoreError::AmbiguousConcept` when
/// multiple concept notes match `query` equally.
pub fn require_unique_concept_id_in_db(
    conn: &Connection,
    query: &str,
) -> Result<Option<String>, StoreError> {
    let matches = lookup_concept_ids_in_db(conn, query)?;
    if matches.len() > 1 {
        return Err(StoreError::AmbiguousConcept {
            query: query.to_string(),
            candidates: matches,
        });
    }
    Ok(matches.into_iter().next())
}

/// Indexed SQL concept lookup by explicit path, basename title, or frontmatter alias.
pub fn lookup_concept_ids_in_db(
    conn: &Connection,
    query: &str,
) -> Result<Vec<String>, rusqlite::Error> {
    let clean: String = query.trim().replace('\\', "/").nfc().collect();
    if clean.is_empty() {
        return Ok(Vec::new());
    }

    if clean.contains('/') {
        let with_md = ensure_md_ext(clean.trim_start_matches('/'));
        let exact_exists: bool = conn
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM notes WHERE rel_path = ?1)")?
            .query_row([&with_md], |r| r.get(0))?;
        if exact_exists {
            return Ok(vec![with_md]);
        }
        let target_folded = fold_str(&with_md);
        let mut stmt = conn.prepare_cached(
            "SELECT rel_path FROM notes WHERE folded_rel_path = ?1 ORDER BY rel_path",
        )?;
        let folded_matches: Vec<String> = stmt
            .query_map([&target_folded], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        if !folded_matches.is_empty() {
            return Ok(folded_matches);
        }
    }

    let folded = fold_str(strip_md_ext(&clean));
    if folded.is_empty() {
        return Ok(Vec::new());
    }

    let mut title_stmt = conn.prepare_cached(
        "SELECT rel_path, is_corpus_only FROM notes WHERE folded_title = ?1 ORDER BY rel_path",
    )?;
    let title_rows: Vec<(String, bool)> = title_stmt
        .query_map([&folded], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i32>(1)? != 0))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let query_aliases = |c: &Connection, f: &str| -> Result<Vec<String>, rusqlite::Error> {
        let mut a_stmt = c.prepare_cached(
            "SELECT DISTINCT n.rel_path
             FROM note_aliases a
             JOIN notes n ON n.rel_path = a.note_rel_path
             WHERE a.folded_alias = ?1 AND n.is_corpus_only = 0
             ORDER BY n.rel_path",
        )?;
        let rows = a_stmt.query_map([f], |r| r.get::<_, String>(0))?;
        rows.collect()
    };

    if !title_rows.is_empty() {
        let non_corpus: Vec<String> = title_rows
            .iter()
            .filter(|(_, is_corp)| !*is_corp)
            .map(|(p, _)| p.clone())
            .collect();
        if !non_corpus.is_empty() {
            return Ok(non_corpus);
        }
        let alias_hits = query_aliases(conn, &folded)?;
        if !alias_hits.is_empty() {
            return Ok(alias_hits);
        }
        return Ok(title_rows.into_iter().map(|(p, _)| p).collect());
    }

    query_aliases(conn, &folded)
}

struct PortableTargetEmitter {
    notes: HashMap<String, (String, String, String)>,
    basename_counts: HashMap<String, usize>,
    folded_path_counts: HashMap<String, usize>,
    shadow_basenames: HashSet<String>,
}

impl PortableTargetEmitter {
    fn load_for_targets(
        conn: &Connection,
        targets: &BTreeSet<String>,
    ) -> Result<Self, rusqlite::Error> {
        let mut notes = HashMap::with_capacity(targets.len());
        let mut folded_titles = BTreeSet::new();
        let mut folded_rels = BTreeSet::new();

        let target_vec: Vec<&String> = targets.iter().collect();
        for chunk in target_vec.chunks(400) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "SELECT rel_path, title, folded_title, folded_rel_path
                 FROM notes WHERE rel_path IN ({placeholders})"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(chunk.iter().copied()), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            for r in rows {
                let (rel, title, f_title, f_rel) = r?;
                folded_titles.insert(f_title.clone());
                folded_rels.insert(f_rel.clone());
                notes.insert(rel, (title, f_title, f_rel));
            }
        }

        let mut basename_counts = HashMap::with_capacity(folded_titles.len());
        let mut shadow_basenames = HashSet::new();
        let title_vec: Vec<&String> = folded_titles.iter().collect();
        for chunk in title_vec.chunks(400) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(", ");
            let sql_n = format!(
                "SELECT folded_title, COUNT(*) FROM notes
                 WHERE folded_title IN ({placeholders}) GROUP BY folded_title"
            );
            let mut stmt_n = conn.prepare(&sql_n)?;
            let rows_n = stmt_n.query_map(params_from_iter(chunk.iter().copied()), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize))
            })?;
            for r in rows_n {
                let (ft, cnt) = r?;
                basename_counts.insert(ft, cnt);
            }

            let sql_s = format!(
                "SELECT DISTINCT folded_basename FROM shadow_files
                 WHERE folded_basename IN ({placeholders})"
            );
            let mut stmt_s = conn.prepare(&sql_s)?;
            let rows_s = stmt_s.query_map(params_from_iter(chunk.iter().copied()), |r| r.get(0))?;
            for r in rows_s {
                shadow_basenames.insert(r?);
            }
        }

        let mut folded_path_counts = HashMap::with_capacity(folded_rels.len());
        let rel_vec: Vec<&String> = folded_rels.iter().collect();
        for chunk in rel_vec.chunks(400) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(", ");
            let sql_p = format!(
                "SELECT folded_rel_path, COUNT(*) FROM notes
                 WHERE folded_rel_path IN ({placeholders}) GROUP BY folded_rel_path"
            );
            let mut stmt_p = conn.prepare(&sql_p)?;
            let rows_p = stmt_p.query_map(params_from_iter(chunk.iter().copied()), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize))
            })?;
            for r in rows_p {
                let (fp, cnt) = r?;
                folded_path_counts.insert(fp, cnt);
            }
        }

        Ok(Self {
            notes,
            basename_counts,
            folded_path_counts,
            shadow_basenames,
        })
    }

    fn format_wikilink_for_surface(
        &self,
        target_rel_path: &str,
        surface_slice: &str,
    ) -> Option<String> {
        let (title, folded_title, folded_rel) = self.notes.get(target_rel_path)?;
        let bare_unique = self.basename_counts.get(folded_title).copied() == Some(1)
            && !self.shadow_basenames.contains(folded_title);

        let link_target = if bare_unique {
            title.clone()
        } else if self.folded_path_counts.get(folded_rel).copied() == Some(1) {
            strip_md_ext(target_rel_path).to_string()
        } else {
            return None;
        };

        if link_target == surface_slice {
            Some(format!("[[{link_target}]]"))
        } else {
            Some(format!("[[{link_target}|{surface_slice}]]"))
        }
    }
}

fn collect_ambiguous_lexicon_terms_from_symbols(
    symbols: &crate::resolver::VaultSymbolTable,
    profile: &ResolvedVaultProfile,
) -> Vec<AmbiguousTermDiagnostic> {
    let ignored: HashSet<String> = profile
        .autolink
        .ignore_terms
        .iter()
        .map(|t| fold_str(t.trim()))
        .collect();

    let mut owners: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (rel_path, sym) in &symbols.notes_by_rel_path {
        if sym.is_corpus_only {
            continue;
        }
        for (raw_surface, term) in std::iter::once((sym.title.as_str(), sym.folded_title.as_str()))
            .chain(
                sym.aliases
                    .iter()
                    .map(String::as_str)
                    .zip(sym.folded_aliases.iter().map(String::as_str)),
            )
        {
            if !is_eligible_lexicon_term(raw_surface, term, &profile.autolink, &ignored) {
                continue;
            }
            owners.entry(term).or_default().insert(rel_path.as_str());
        }
    }

    owners
        .into_iter()
        .filter(|(_, set)| set.len() > 1)
        .map(|(folded_term, set)| AmbiguousTermDiagnostic {
            folded_term: folded_term.to_string(),
            candidate_notes: set.into_iter().map(str::to_string).collect(),
        })
        .collect()
}

pub(crate) fn load_concept_card(
    conn: &Connection,
    profile: &ResolvedVaultProfile,
    note_id: &str,
    include_full_body: bool,
    mention_limit: usize,
) -> Result<ConceptCard, StoreError> {
    let (title, is_corpus_only, description, definition_summary, inbound_degree) = conn
        .prepare_cached(
            "SELECT title, is_corpus_only, description, definition_summary, inbound_degree
             FROM notes WHERE rel_path = ?1",
        )?
        .query_row([note_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i32>(1)? != 0,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)? as usize,
            ))
        })?;

    let aliases: Vec<String> = {
        let mut stmt = conn.prepare_cached(
            "SELECT alias FROM note_aliases WHERE note_rel_path = ?1 ORDER BY ordinal",
        )?;
        let rows = stmt.query_map([note_id], |r| r.get::<_, String>(0))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    let mut categories = Vec::new();
    let mut outgoing_links = Vec::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT origin, raw_target, display_text, resolution_kind, resolved_rel_path, line
             FROM links WHERE source_rel_path = ?1 ORDER BY line, link_id",
        )?;
        let rows = stmt.query_map([note_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, i64>(5)? as u32,
            ))
        })?;
        for r in rows {
            let (origin, raw_target, display_text, resolution_kind, resolved_id, line) = r?;
            if origin == "frontmatter_category" {
                categories.push(CategoryRef {
                    raw_target,
                    display: display_text,
                    resolution_kind,
                    resolved_id,
                });
            } else {
                outgoing_links.push(OutgoingLinkSummary {
                    origin,
                    raw_target,
                    display_text,
                    resolution_kind,
                    resolved_id,
                    line,
                });
            }
        }
    }

    {
        let mut pcat_stmt = conn.prepare_cached(
            "SELECT category_name, folded_category
             FROM note_plain_categories WHERE note_rel_path = ?1 ORDER BY ordinal",
        )?;
        let mut title_lookup =
            conn.prepare_cached("SELECT rel_path FROM notes WHERE folded_title = ?1 LIMIT 2")?;
        let plain_rows: Vec<(String, String)> = pcat_stmt
            .query_map([note_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        if !plain_rows.is_empty() {
            let mut existing_resolved: HashSet<String> = categories
                .iter()
                .filter_map(|c| c.resolved_id.clone())
                .collect();
            let mut existing_folded_raw: HashSet<String> =
                categories.iter().map(|c| fold_str(&c.raw_target)).collect();
            for (category_name, folded_cat) in plain_rows {
                let matches: Vec<String> = title_lookup
                    .query_map([&folded_cat], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                let resolved_id = (matches.len() == 1).then(|| matches.into_iter().next().unwrap());
                let duplicate = resolved_id
                    .as_deref()
                    .is_some_and(|rid| existing_resolved.contains(rid))
                    || existing_folded_raw.contains(&folded_cat);
                if !duplicate {
                    if let Some(ref rid) = resolved_id {
                        existing_resolved.insert(rid.clone());
                    }
                    existing_folded_raw.insert(folded_cat);
                    categories.push(CategoryRef {
                        raw_target: category_name,
                        display: None,
                        resolution_kind: "plain".to_string(),
                        resolved_id,
                    });
                }
            }
        }
    }

    let folded_self_title = fold_str(&title);
    let unique_title_owner: bool = conn
        .prepare_cached("SELECT COUNT(*) FROM notes WHERE folded_title = ?1")?
        .query_row([&folded_self_title], |r| Ok(r.get::<_, i64>(0)? == 1))?;

    let (category_member_count, category_members): (usize, Vec<String>) = if unique_title_owner {
        let count: usize = conn
            .prepare_cached(
                "SELECT COUNT(*) FROM (
                     SELECT source_rel_path AS member_id FROM links
                     WHERE resolved_rel_path = ?1 AND origin = 'frontmatter_category'
                     UNION
                     SELECT note_rel_path AS member_id FROM note_plain_categories
                     WHERE folded_category = ?2 AND note_rel_path != ?1
                 )",
            )?
            .query_row(params![note_id, &folded_self_title], |r| {
                Ok(r.get::<_, i64>(0)? as usize)
            })?;
        let mut stmt = conn.prepare_cached(
            "SELECT member_id FROM (
                 SELECT source_rel_path AS member_id FROM links
                 WHERE resolved_rel_path = ?1 AND origin = 'frontmatter_category'
                 UNION
                 SELECT note_rel_path AS member_id FROM note_plain_categories
                 WHERE folded_category = ?2 AND note_rel_path != ?1
             )
             ORDER BY member_id
             LIMIT ?3",
        )?;
        let members = stmt
            .query_map(
                params![note_id, &folded_self_title, MAX_CATEGORY_MEMBERS as i64],
                |r| r.get::<_, String>(0),
            )?
            .collect::<Result<Vec<_>, _>>()?;
        (count, members)
    } else {
        let count: usize = conn
            .prepare_cached(
                "SELECT COUNT(DISTINCT source_rel_path) FROM links
                 WHERE resolved_rel_path = ?1 AND origin = 'frontmatter_category'",
            )?
            .query_row([note_id], |r| Ok(r.get::<_, i64>(0)? as usize))?;
        let mut stmt = conn.prepare_cached(
            "SELECT DISTINCT source_rel_path FROM links
             WHERE resolved_rel_path = ?1 AND origin = 'frontmatter_category'
             ORDER BY source_rel_path
             LIMIT ?2",
        )?;
        let members = stmt
            .query_map(params![note_id, MAX_CATEGORY_MEMBERS as i64], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        (count, members)
    };

    let mut explicit_body_count = 0usize;
    let mut explicit_cat_count = 0usize;
    {
        let mut stmt = conn.prepare_cached(
            "SELECT origin, COUNT(*) FROM links
             WHERE resolved_rel_path = ?1 AND source_rel_path != ?1
             GROUP BY origin",
        )?;
        let rows = stmt.query_map([note_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize))
        })?;
        for r in rows {
            let (origin, cnt) = r?;
            if origin == "frontmatter_category" {
                explicit_cat_count += cnt;
            } else {
                explicit_body_count += cnt;
            }
        }
    }
    let implicit_count: usize = conn
        .prepare_cached("SELECT COUNT(*) FROM implicit_mentions WHERE target_rel_path = ?1")?
        .query_row([note_id], |r| Ok(r.get::<_, i64>(0)? as usize))?;

    let mut implicit_quota = (mention_limit / 2).min(implicit_count);
    let explicit_quota = (mention_limit.saturating_sub(implicit_quota)).min(explicit_body_count);
    implicit_quota = (mention_limit.saturating_sub(explicit_quota)).min(implicit_count);

    let mut all_mentions = Vec::with_capacity(explicit_quota + implicit_quota);

    if explicit_quota > 0 {
        let mut stmt = conn.prepare_cached(
            "SELECT l.source_rel_path, n.title, l.line, l.utf8_start, l.utf8_end,
                    l.raw_target, l.display_text, l.origin,
                    s.utf8_start, s.raw_text, s.heading_path_json, s.block_id
             FROM links l
             JOIN notes n ON n.rel_path = l.source_rel_path
             LEFT JOIN segments s ON s.segment_id = l.segment_id
             WHERE l.resolved_rel_path = ?1
               AND l.source_rel_path != ?1
               AND l.origin != 'frontmatter_category'
             ORDER BY l.source_rel_path, l.line, l.utf8_start
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![note_id, explicit_quota as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)? as u32,
                r.get::<_, i64>(3)? as usize,
                r.get::<_, i64>(4)? as usize,
                r.get::<_, String>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, Option<i64>>(8)?.map(|v| v as usize),
                r.get::<_, Option<String>>(9)?,
                r.get::<_, Option<String>>(10)?,
                r.get::<_, Option<String>>(11)?,
            ))
        })?;

        for r in rows {
            let (
                src_id,
                src_title,
                line,
                u_start,
                u_end,
                raw_target,
                disp_opt,
                origin,
                seg_start_opt,
                seg_raw_opt,
                hp_j_opt,
                bid_opt,
            ) = r?;
            let matched_text = disp_opt
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&raw_target)
                .to_string();
            let (heading_path, block_id, snippet) = format_link_context_from_joined_segment(
                &origin,
                &raw_target,
                disp_opt.as_deref(),
                u_start,
                u_end,
                seg_start_opt,
                seg_raw_opt.as_deref(),
                hp_j_opt.as_deref(),
                bid_opt,
            );

            all_mentions.push(MentionPassage {
                origin: "explicit_body".to_string(),
                source_id: src_id,
                source_title: src_title,
                heading_path,
                block_id,
                line,
                utf8_start: u_start,
                utf8_end: u_end,
                matched_text,
                snippet,
            });
        }
    }

    if implicit_quota > 0 {
        let mut stmt = conn.prepare_cached(
            "SELECT m.source_rel_path, n.title, m.utf8_start, m.utf8_end,
                    s.heading_path_json, s.block_id, s.start_line, s.utf8_start, s.raw_text
             FROM implicit_mentions m
             JOIN notes n ON n.rel_path = m.source_rel_path
             JOIN segments s ON s.segment_id = m.segment_id
             WHERE m.target_rel_path = ?1
             ORDER BY m.source_rel_path, m.utf8_start
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![note_id, implicit_quota as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)? as usize,
                r.get::<_, i64>(3)? as usize,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, i64>(6)? as u32,
                r.get::<_, i64>(7)? as usize,
                r.get::<_, String>(8)?,
            ))
        })?;
        for r in rows {
            let (src_id, src_title, u_start, u_end, hp_j, bid, seg_line, seg_start, seg_raw) = r?;
            let heading_path: Vec<String> = serde_json::from_str(&hp_j).unwrap_or_default();
            let rel_s = u_start.saturating_sub(seg_start).min(seg_raw.len());
            let rel_e = u_end.saturating_sub(seg_start).min(seg_raw.len());
            let (matched_text, line, snippet) = if rel_s <= rel_e
                && seg_raw.is_char_boundary(rel_s)
                && seg_raw.is_char_boundary(rel_e)
            {
                let matched = seg_raw[rel_s..rel_e].to_string();
                let line_off = seg_raw[..rel_s].bytes().filter(|&b| b == b'\n').count() as u32;
                let line_snip = bounded_line_snippet_around(&seg_raw, rel_s, rel_e, 80);
                (matched, seg_line + line_off, line_snip)
            } else {
                (
                    String::new(),
                    seg_line,
                    truncate_chars(&strip_wikilinks_for_plain(&seg_raw), 160),
                )
            };

            all_mentions.push(MentionPassage {
                origin: "implicit_mention".to_string(),
                source_id: src_id,
                source_title: src_title,
                heading_path,
                block_id: bid,
                line,
                utf8_start: u_start,
                utf8_end: u_end,
                matched_text,
                snippet,
            });
        }
    }

    let raw_body = if include_full_body {
        let full_path = profile.vault_root.join(note_id);
        Some(
            fs::read_to_string(&full_path).map_err(|source| StoreError::Io {
                path: full_path,
                source,
            })?,
        )
    } else {
        None
    };

    Ok(ConceptCard {
        id: note_id.to_string(),
        title,
        is_corpus_only,
        aliases,
        description,
        definition_summary,
        inbound_degree,
        categories,
        category_member_count,
        category_members,
        outgoing_links,
        mention_counts: MentionCounts {
            explicit_body: explicit_body_count,
            explicit_category: explicit_cat_count,
            implicit_mention: implicit_count,
        },
        mentions: all_mentions,
        raw_body,
    })
}

#[allow(clippy::too_many_arguments)]
fn format_link_context_from_joined_segment(
    origin: &str,
    raw_target: &str,
    display_text: Option<&str>,
    u_start: usize,
    u_end: usize,
    seg_start_opt: Option<usize>,
    seg_raw_opt: Option<&str>,
    hp_j_opt: Option<&str>,
    bid_opt: Option<String>,
) -> (Vec<String>, Option<String>, String) {
    if origin == "frontmatter_category" {
        return (Vec::new(), None, format!("categories: [[{raw_target}]]"));
    }

    if let (Some(seg_start), Some(seg_raw)) = (seg_start_opt, seg_raw_opt) {
        let heading_path: Vec<String> = hp_j_opt
            .and_then(|j| serde_json::from_str(j).ok())
            .unwrap_or_default();
        let rel_s = u_start.saturating_sub(seg_start).min(seg_raw.len());
        let rel_e = u_end.saturating_sub(seg_start).min(seg_raw.len());
        if rel_s <= rel_e && seg_raw.is_char_boundary(rel_s) && seg_raw.is_char_boundary(rel_e) {
            let snip = bounded_line_snippet_around(seg_raw, rel_s, rel_e, 80);
            return (heading_path, bid_opt, snip);
        }
    }

    let fallback = match display_text {
        Some(d) if !d.is_empty() => format!("[[{raw_target}|{d}]]"),
        _ => format!("[[{raw_target}]]"),
    };
    (Vec::new(), None, fallback)
}

fn bounded_line_snippet_around(
    seg_raw: &str,
    rel_s: usize,
    rel_e: usize,
    radius_chars: usize,
) -> String {
    let line_start = seg_raw[..rel_s].rfind('\n').map_or(0, |idx| idx + 1);
    let line_end = seg_raw[rel_e..]
        .find('\n')
        .map_or(seg_raw.len(), |idx| rel_e + idx);

    let before_line = &seg_raw[line_start..rel_s];
    let matched = &seg_raw[rel_s..rel_e];
    let after_line = seg_raw[rel_e..line_end].trim_end_matches('\r');

    let mut left_byte = line_start;
    let mut left_truncated = false;
    if before_line.chars().count() > radius_chars {
        left_truncated = true;
        for (seen, (off, _)) in before_line.char_indices().rev().enumerate() {
            if seen + 1 == radius_chars {
                left_byte = line_start + off;
                break;
            }
        }
    }

    let mut right_byte = rel_e + after_line.len();
    let mut right_truncated = false;
    if after_line.chars().count() > radius_chars {
        right_truncated = true;
        for (seen, (off, ch)) in after_line.char_indices().enumerate() {
            if seen + 1 == radius_chars {
                right_byte = rel_e + off + ch.len_utf8();
                break;
            }
        }
    }

    let _ = matched;
    let window = seg_raw[left_byte..right_byte].trim();
    let plain = strip_wikilinks_for_plain(window);
    let trimmed = plain.trim();
    match (left_truncated, right_truncated) {
        (true, true) => format!("…{trimmed}…"),
        (true, false) => format!("…{trimmed}"),
        (false, true) => format!("{trimmed}…"),
        (false, false) => trimmed.to_string(),
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars).collect();
    out.push('…');
    out
}

fn tier_label_from_ord(ord: i64) -> &'static str {
    match ord {
        0 => "exact_term",
        1 => "prefix_term",
        2 => "substring_term",
        _ => "definition",
    }
}

fn rank_concepts_in_tx(
    conn: &Connection,
    query: &str,
    allowed_set: Option<&HashSet<String>>,
    segments_only: bool,
    limit: usize,
) -> Result<(Vec<ConceptSearchHit>, usize), StoreError> {
    let folded_q = fold_str(query.trim());
    if segments_only || folded_q.is_empty() {
        return Ok((Vec::new(), 0));
    }
    if let Some(allowed) = allowed_set
        && allowed.is_empty()
    {
        return Ok((Vec::new(), 0));
    }

    let q_char_len = folded_q.chars().count() as i64;

    struct SelectedWinner {
        id: String,
        title: String,
        def_sum: String,
        inbound_degree: usize,
        tier_label: &'static str,
    }

    let (winners, total): (Vec<SelectedWinner>, usize) = match allowed_set {
        None if limit > 0 => {
            let mut stmt = conn.prepare_cached(
                "WITH matched AS (
                     SELECT n.rel_path,
                            n.inbound_degree,
                            CASE
                                WHEN n.folded_title = ?1
                                  OR EXISTS (
                                      SELECT 1 FROM note_aliases a
                                      WHERE a.note_rel_path = n.rel_path AND a.folded_alias = ?1
                                  ) THEN 0
                                WHEN substr(n.folded_title, 1, ?2) = ?1
                                  OR EXISTS (
                                      SELECT 1 FROM note_aliases a
                                      WHERE a.note_rel_path = n.rel_path
                                        AND substr(a.folded_alias, 1, ?2) = ?1
                                  ) THEN 1
                                WHEN instr(n.folded_title, ?1) > 0
                                  OR EXISTS (
                                      SELECT 1 FROM note_aliases a
                                      WHERE a.note_rel_path = n.rel_path
                                        AND instr(a.folded_alias, ?1) > 0
                                  ) THEN 2
                                ELSE 3
                            END AS tier_ord,
                            COUNT(*) OVER () AS total_hits
                     FROM notes n
                     WHERE n.is_corpus_only = 0
                       AND (
                           instr(n.folded_title, ?1) > 0
                           OR instr(n.folded_definition, ?1) > 0
                           OR EXISTS (
                               SELECT 1 FROM note_aliases a
                               WHERE a.note_rel_path = n.rel_path
                                 AND instr(a.folded_alias, ?1) > 0
                           )
                       )
                 ),
                 top_hits AS (
                     SELECT rel_path, inbound_degree, tier_ord, total_hits
                     FROM matched
                     ORDER BY tier_ord ASC, inbound_degree DESC, rel_path ASC
                     LIMIT ?3
                 )
                 SELECT t.rel_path, p.title, p.definition_summary, t.inbound_degree,
                        t.tier_ord, t.total_hits
                 FROM top_hits t
                 JOIN notes p ON p.rel_path = t.rel_path
                 ORDER BY t.tier_ord ASC, t.inbound_degree DESC, t.rel_path ASC",
            )?;
            let mut total_hits = 0usize;
            let mut out = Vec::new();
            let rows = stmt.query_map(params![&folded_q, q_char_len, limit as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)? as usize,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)? as usize,
                ))
            })?;
            for r in rows {
                let (id, title, def_sum, inbound_degree, tier_ord, tot) = r?;
                total_hits = tot;
                out.push(SelectedWinner {
                    id,
                    title,
                    def_sum,
                    inbound_degree,
                    tier_label: tier_label_from_ord(tier_ord),
                });
            }
            (out, total_hits)
        }
        _ => {
            let mut stmt = conn.prepare_cached(
                "SELECT n.rel_path,
                        n.inbound_degree,
                        CASE
                            WHEN n.folded_title = ?1
                              OR EXISTS (
                                  SELECT 1 FROM note_aliases a
                                  WHERE a.note_rel_path = n.rel_path AND a.folded_alias = ?1
                              ) THEN 0
                            WHEN substr(n.folded_title, 1, ?2) = ?1
                              OR EXISTS (
                                  SELECT 1 FROM note_aliases a
                                  WHERE a.note_rel_path = n.rel_path
                                    AND substr(a.folded_alias, 1, ?2) = ?1
                              ) THEN 1
                            WHEN instr(n.folded_title, ?1) > 0
                              OR EXISTS (
                                  SELECT 1 FROM note_aliases a
                                  WHERE a.note_rel_path = n.rel_path
                                    AND instr(a.folded_alias, ?1) > 0
                              ) THEN 2
                            ELSE 3
                        END AS tier_ord
                 FROM notes n
                 WHERE n.is_corpus_only = 0
                   AND (
                       instr(n.folded_title, ?1) > 0
                       OR instr(n.folded_definition, ?1) > 0
                       OR EXISTS (
                           SELECT 1 FROM note_aliases a
                           WHERE a.note_rel_path = n.rel_path
                             AND instr(a.folded_alias, ?1) > 0
                       )
                   )",
            )?;
            let mut light: Vec<(String, usize, i64)> = Vec::new();
            let rows = stmt.query_map(params![&folded_q, q_char_len], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)? as usize,
                    r.get::<_, i64>(2)?,
                ))
            })?;
            for r in rows {
                let row = r?;
                if allowed_set.is_none_or(|allowed| allowed.contains(&row.0)) {
                    light.push(row);
                }
            }
            let total_hits = light.len();
            if total_hits == 0 || limit == 0 {
                return Ok((Vec::new(), total_hits));
            }
            light.sort_by(|a, b| {
                a.2.cmp(&b.2)
                    .then_with(|| b.1.cmp(&a.1))
                    .then_with(|| a.0.cmp(&b.0))
            });
            light.truncate(limit);

            let mut details_by_id: HashMap<String, (String, String)> =
                HashMap::with_capacity(light.len());
            let winner_ids: Vec<&str> = light.iter().map(|(id, _, _)| id.as_str()).collect();
            for chunk in winner_ids.chunks(400) {
                let placeholders = std::iter::repeat_n("?", chunk.len())
                    .collect::<Vec<_>>()
                    .join(", ");
                let sql_d = format!(
                    "SELECT rel_path, title, definition_summary FROM notes
                     WHERE rel_path IN ({placeholders})"
                );
                let mut stmt_d = conn.prepare(&sql_d)?;
                let rows_d = stmt_d.query_map(params_from_iter(chunk.iter().copied()), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?;
                for r in rows_d {
                    let (id, title, def_sum) = r?;
                    details_by_id.insert(id, (title, def_sum));
                }
            }
            let mut out = Vec::with_capacity(light.len());
            for (id, inbound_degree, tier_ord) in light {
                if let Some((title, def_sum)) = details_by_id.remove(&id) {
                    out.push(SelectedWinner {
                        id,
                        title,
                        def_sum,
                        inbound_degree,
                        tier_label: tier_label_from_ord(tier_ord),
                    });
                }
            }
            (out, total_hits)
        }
    };

    if winners.is_empty() {
        return Ok((Vec::new(), total));
    }

    // Hydrate display aliases only for the top `<= limit` hits returned to the caller.
    let mut display_aliases: HashMap<String, Vec<String>> = HashMap::with_capacity(winners.len());
    let top_ids: Vec<&str> = winners.iter().map(|c| c.id.as_str()).collect();
    for chunk in top_ids.chunks(400) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql_a = format!(
            "SELECT note_rel_path, alias
             FROM note_aliases
             WHERE note_rel_path IN ({placeholders})
             ORDER BY note_rel_path, ordinal"
        );
        let mut stmt_a = conn.prepare(&sql_a)?;
        let rows_a = stmt_a.query_map(params_from_iter(chunk.iter().copied()), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for r in rows_a {
            let (nid, alias) = r?;
            display_aliases.entry(nid).or_default().push(alias);
        }
    }

    let top = winners
        .into_iter()
        .map(|c| {
            let aliases = display_aliases.remove(&c.id).unwrap_or_default();
            ConceptSearchHit {
                id: c.id,
                title: c.title,
                aliases,
                definition_summary: c.def_sum,
                match_tier: c.tier_label.to_string(),
                inbound_degree: c.inbound_degree,
            }
        })
        .collect();
    Ok((top, total))
}

/// Count every eligible match while retaining only the strongest passages.
/// Project plain-text offsets back to Markdown only for the returned passages.
pub(crate) fn query_concordance_in_tx(
    conn: &Connection,
    raw_query: &str,
    allowed_set: Option<&HashSet<String>>,
    limit: usize,
    compute_unresolved_refs: bool,
) -> Result<ConcordanceReport, StoreError> {
    let trimmed_q = raw_query.trim();
    let folded_q = fold_str(trimmed_q);
    if folded_q.is_empty() {
        return Ok(ConcordanceReport {
            query: raw_query.to_string(),
            occurrence_count: 0,
            segment_count: 0,
            unresolved_reference_count: 0,
            passages: Vec::new(),
        });
    }

    let unresolved_reference_count: usize = if compute_unresolved_refs {
        let folded_target_key = extract_folded_query_target(trimmed_q);
        if folded_target_key.is_empty() {
            0
        } else {
            conn.prepare_cached(
                "SELECT COUNT(*) FROM links WHERE resolution_kind = ?1 AND folded_target = ?2",
            )?
            .query_row(
                params![ResolutionKind::Missing.as_str(), &folded_target_key],
                |r| Ok(r.get::<_, i64>(0)? as usize),
            )?
        }
    } else {
        0
    };

    struct Candidate {
        segment_id: i64,
        note_id: String,
        start_line: u32,
        hit_count: usize,
        bm25_score: f64,
        score: f64,
    }

    fn best_first(a: &Candidate, b: &Candidate) -> std::cmp::Ordering {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.hit_count.cmp(&a.hit_count))
            .then_with(|| a.note_id.cmp(&b.note_id))
            .then_with(|| a.start_line.cmp(&b.start_line))
            .then_with(|| a.segment_id.cmp(&b.segment_id))
    }

    let (mut sql, needle) = if folded_q.chars().count() >= 3 {
        (
            "SELECT s.segment_id, s.note_rel_path, s.start_line, s.folded_plain,
                    -bm25(segments_trigram), s.raw_text, s.block_id
             FROM segments_trigram t JOIN segments s ON s.segment_id = t.rowid
             WHERE t.folded_plain MATCH ?1"
                .to_owned(),
            format!("\"{}\"", folded_q.replace('"', "\"\"")),
        )
    } else {
        (
            "SELECT s.segment_id, s.note_rel_path, s.start_line, s.folded_plain,
                    0.0, s.raw_text, s.block_id
             FROM segments s WHERE instr(s.folded_plain, ?1) > 0"
                .to_owned(),
            folded_q.clone(),
        )
    };
    // One bind parameter also works for filters larger than SQLite's variable limit.
    let allowed = allowed_set.map(serde_json::to_string).transpose()?;
    if allowed.is_some() {
        sql.push_str(" AND s.note_rel_path IN (SELECT value FROM json_each(?2))");
    }
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut rows = stmt.query(params_from_iter(
        std::iter::once(&needle).chain(allowed.as_ref()),
    ))?;
    let mut occurrence_count = 0usize;
    let mut segment_count = 0usize;
    let mut scored = Vec::new();
    while let Some(row) = rows.next()? {
        let folded = row.get_ref(3)?.as_str()?;
        let raw = row.get_ref(5)?.as_str()?;
        let hit_count = if crate::normalize::is_identity_byte_mapping_safe(raw) {
            folded.matches(&folded_q).count()
        } else {
            // A folded hit may split a grapheme (e.g. a single s in ß).
            let block_id = row.get_ref(6)?.as_str_or_null()?;
            let plain = crate::segment::plain_text(raw, block_id);
            NormalizedText::new(&plain)
                .find_folded_needle(&folded_q)
                .len()
        };
        if hit_count == 0 {
            continue;
        }
        occurrence_count += hit_count;
        segment_count += 1;
        if limit == 0 {
            continue;
        }

        let bm25_score = row.get::<_, f64>(4)?.max(0.0);
        let density = hit_count as f64 / (1.0 + (folded.len() as f64).ln());
        scored.push(Candidate {
            segment_id: row.get(0)?,
            note_id: row.get(1)?,
            start_line: row.get(2)?,
            hit_count,
            bm25_score,
            score: 1.0 + density + bm25_score,
        });
        // Periodic selection keeps memory proportional to the requested count
        // without sorting the entire result set or dropping any potential winner.
        if scored.len() >= limit.saturating_mul(2) {
            scored.select_nth_unstable_by(limit, best_first);
            scored.truncate(limit);
        }
    }
    scored.sort_unstable_by(best_first);
    scored.truncate(limit);

    // Phase 2: Hydrate full metadata & project `plain -> raw` offsets only for the top `limit` passages.
    let mut hydrate_stmt = conn.prepare_cached(
        "SELECT n.title, s.kind, s.heading_path_json, s.heading_anchor, s.block_id,
                s.end_line, s.utf8_start, s.utf8_end, s.raw_text
         FROM segments s
         JOIN notes n ON n.rel_path = s.note_rel_path
         WHERE s.segment_id = ?1",
    )?;

    let mut passages = Vec::with_capacity(limit.min(scored.len()));
    for v in scored {
        let (
            source_title,
            kind,
            heading_path_json,
            heading_anchor,
            block_id,
            end_line,
            seg_u_start,
            seg_u_end,
            raw_text,
        ) = hydrate_stmt.query_row([v.segment_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, i64>(5)? as u32,
                r.get::<_, i64>(6)? as usize,
                r.get::<_, i64>(7)? as usize,
                r.get::<_, String>(8)?,
            ))
        })?;

        let plain_map = build_plain_with_raw_map(&raw_text, block_id.as_deref());
        let plain_ranges = NormalizedText::new(&plain_map.plain).find_folded_needle(&folded_q);
        let mut hits = Vec::with_capacity(plain_ranges.len());
        for (ps, pe) in plain_ranges {
            if let Some((rs, re)) = plain_map.map_plain_range(ps, pe) {
                hits.push(ConcordanceHitSpan {
                    utf8_start: seg_u_start + rs,
                    utf8_end: seg_u_start + re,
                    plain_start: ps,
                    plain_end: pe,
                    matched_slice: raw_text[rs..re].to_string(),
                });
            }
        }
        let heading_path: Vec<String> = serde_json::from_str(&heading_path_json)?;

        passages.push(ConcordancePassage {
            source_id: v.note_id,
            source_title,
            kind,
            heading_path,
            heading_anchor,
            block_id,
            start_line: v.start_line,
            end_line,
            segment_utf8_start: seg_u_start,
            segment_utf8_end: seg_u_end,
            plain_text: plain_map.plain,
            hits,
            bm25_score: v.bm25_score,
        });
    }

    Ok(ConcordanceReport {
        query: raw_query.to_string(),
        occurrence_count,
        segment_count,
        unresolved_reference_count,
        passages,
    })
}

fn resolve_category_filter_in_db(
    conn: &Connection,
    category_filter: Option<&str>,
) -> Result<Option<HashSet<String>>, StoreError> {
    let Some(cat) = category_filter else {
        return Ok(None);
    };
    let mut allowed = HashSet::new();
    if let Some(cat_id) = require_unique_concept_id_in_db(conn, cat)? {
        let mut stmt = conn.prepare(
            "SELECT source_rel_path FROM links
             WHERE origin = 'frontmatter_category' AND resolved_rel_path = ?1",
        )?;
        let rows = stmt.query_map([&cat_id], |r| r.get::<_, String>(0))?;
        for r in rows {
            allowed.insert(r?);
        }
        if let Some(cat_folded_title) = conn
            .prepare_cached("SELECT folded_title FROM notes WHERE rel_path = ?1")?
            .query_row([&cat_id], |r| r.get::<_, String>(0))
            .optional()?
        {
            let title_count: i64 = conn
                .prepare_cached("SELECT COUNT(*) FROM notes WHERE folded_title = ?1")?
                .query_row([&cat_folded_title], |r| r.get(0))?;
            if title_count == 1 {
                let mut p_stmt = conn.prepare_cached(
                    "SELECT note_rel_path FROM note_plain_categories
                     WHERE folded_category = ?1 AND note_rel_path != ?2",
                )?;
                for r in p_stmt.query_map(params![&cat_folded_title, &cat_id], |r| {
                    r.get::<_, String>(0)
                })? {
                    allowed.insert(r?);
                }
            }
        }
    } else {
        let folded_cat = extract_folded_query_target(cat);
        let mut stmt = conn.prepare(
            "SELECT source_rel_path FROM links
             WHERE origin = 'frontmatter_category' AND folded_target = ?1",
        )?;
        let rows = stmt.query_map([&folded_cat], |r| r.get::<_, String>(0))?;
        for r in rows {
            allowed.insert(r?);
        }
        let folded_plain_cat = fold_str(cat.trim());
        if !folded_plain_cat.is_empty() {
            let mut p_stmt = conn.prepare_cached(
                "SELECT note_rel_path FROM note_plain_categories WHERE folded_category = ?1",
            )?;
            for r in p_stmt.query_map([&folded_plain_cat], |r| r.get::<_, String>(0))? {
                allowed.insert(r?);
            }
        }
    }
    Ok(Some(allowed))
}

fn fetch_edges_from(
    conn: &Connection,
    source_id: &str,
    direction: &str,
) -> Result<Vec<RelationEdgeV1>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT l.source_rel_path, l.origin, l.raw_target, l.display_text, l.subpath_kind, l.subpath,
                l.line, l.utf8_start, l.utf8_end, l.resolution_kind, l.resolved_rel_path,
                l.candidates_json, l.segment_id
         FROM links l
         WHERE l.source_rel_path = ?1
         ORDER BY l.line, l.link_id",
    )?;
    read_edge_rows(conn, &mut stmt, [source_id], direction)
}

fn fetch_edges_to(
    conn: &Connection,
    target_id: &str,
    direction: &str,
) -> Result<Vec<RelationEdgeV1>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT l.source_rel_path, l.origin, l.raw_target, l.display_text, l.subpath_kind, l.subpath,
                l.line, l.utf8_start, l.utf8_end, l.resolution_kind, l.resolved_rel_path,
                l.candidates_json, l.segment_id
         FROM links l
         WHERE l.resolved_rel_path = ?1
         ORDER BY l.source_rel_path, l.line, l.link_id",
    )?;
    read_edge_rows(conn, &mut stmt, [target_id], direction)
}

fn read_edge_rows<P: rusqlite::Params>(
    conn: &Connection,
    stmt: &mut rusqlite::Statement<'_>,
    p: P,
    direction: &str,
) -> Result<Vec<RelationEdgeV1>, StoreError> {
    type RawEdgeRow = (
        String,
        String,
        String,
        Option<String>,
        String,
        Option<String>,
        u32,
        usize,
        usize,
        String,
        Option<String>,
        Option<String>,
        Option<i64>,
    );
    type CachedSegmentRow = (usize, String, String, Option<String>);

    let raw_rows: Vec<RawEdgeRow> = stmt
        .query_map(p, |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, i64>(6)? as u32,
                r.get::<_, i64>(7)? as usize,
                r.get::<_, i64>(8)? as usize,
                r.get::<_, String>(9)?,
                r.get::<_, Option<String>>(10)?,
                r.get::<_, Option<String>>(11)?,
                r.get::<_, Option<i64>>(12)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut seg_stmt = conn.prepare_cached(
        "SELECT utf8_start, raw_text, heading_path_json, block_id
         FROM segments WHERE segment_id = ?1",
    )?;
    let mut seg_cache: HashMap<i64, Option<CachedSegmentRow>> = HashMap::new();

    let mut out = Vec::with_capacity(raw_rows.len());
    for (src, origin, raw_t, disp, sk, sp, line, us, ue, rk, res_id, cands_j, seg_id_opt) in
        raw_rows
    {
        let candidates: Vec<String> = match cands_j {
            Some(j) => serde_json::from_str(&j)?,
            None => Vec::new(),
        };
        let seg_entry = match seg_id_opt {
            Some(seg_id) => {
                if let std::collections::hash_map::Entry::Vacant(v) = seg_cache.entry(seg_id) {
                    let loaded = seg_stmt
                        .query_row([seg_id], |r| {
                            Ok((
                                r.get::<_, i64>(0)? as usize,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, Option<String>>(3)?,
                            ))
                        })
                        .optional()?;
                    v.insert(loaded);
                }
                seg_cache.get(&seg_id).and_then(Option::as_ref)
            }
            None => None,
        };
        let (_, _, snippet) = format_link_context_from_joined_segment(
            &origin,
            &raw_t,
            disp.as_deref(),
            us,
            ue,
            seg_entry.map(|(s, _, _, _)| *s),
            seg_entry.map(|(_, raw, _, _)| raw.as_str()),
            seg_entry.map(|(_, _, hp, _)| hp.as_str()),
            seg_entry.and_then(|(_, _, _, bid)| bid.clone()),
        );
        out.push(RelationEdgeV1 {
            direction: direction.to_string(),
            source_id: src,
            origin,
            raw_target: raw_t,
            display_text: disp,
            subpath_kind: sk,
            subpath: sp,
            line,
            utf8_start: us,
            utf8_end: ue,
            resolution_kind: rk,
            resolved_id: res_id,
            candidates,
            context_snippet: snippet,
        });
    }
    Ok(out)
}

fn collect_unresolved_in_tx(
    conn: &Connection,
    limit: usize,
) -> Result<(Vec<UnresolvedTermEntry>, usize), rusqlite::Error> {
    let missing_str = ResolutionKind::Missing.as_str();
    let total_distinct: usize = conn.query_row(
        "SELECT COUNT(DISTINCT folded_target)
         FROM links WHERE resolution_kind = ?1 AND folded_target != ''",
        [missing_str],
        |r| Ok(r.get::<_, i64>(0)? as usize),
    )?;
    if total_distinct == 0 || limit == 0 {
        return Ok((Vec::new(), total_distinct));
    }

    let top_keys: Vec<(String, usize, usize, Option<String>)> = {
        let mut stmt = conn.prepare_cached(
            "SELECT folded_target, COUNT(*) AS cnt, COUNT(DISTINCT source_rel_path) AS cite_cnt,
                    MAX(alias_hint_target)
             FROM links
             WHERE resolution_kind = ?1 AND folded_target != ''
             GROUP BY folded_target
             ORDER BY cnt DESC, folded_target ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![missing_str, limit as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)? as usize,
                r.get::<_, i64>(2)? as usize,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    // Batch-hydrate sample raw targets, citing notes, and origins for all `top_keys` instead of
    // issuing 3 SQL queries per unresolved term.
    let mut sample_raw_by_key: HashMap<String, String> = HashMap::with_capacity(top_keys.len());
    let mut citing_by_key: HashMap<String, Vec<String>> = HashMap::with_capacity(top_keys.len());
    let mut origins_by_key: HashMap<String, BTreeSet<String>> =
        HashMap::with_capacity(top_keys.len());

    let key_refs: Vec<&str> = top_keys.iter().map(|(k, _, _, _)| k.as_str()).collect();
    for chunk in key_refs.chunks(400) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT folded_target, raw_target, source_rel_path, origin
             FROM links
             WHERE resolution_kind = ?
               AND folded_target IN ({placeholders})
             ORDER BY folded_target, source_rel_path, line"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut bind_vals: Vec<&str> = Vec::with_capacity(chunk.len() + 1);
        bind_vals.push(missing_str);
        bind_vals.extend(chunk.iter().copied());
        let rows = stmt.query_map(params_from_iter(bind_vals), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        for row in rows {
            let (fkey, raw_t, src, origin) = row?;
            sample_raw_by_key.entry(fkey.clone()).or_insert(raw_t);
            let cites = citing_by_key.entry(fkey.clone()).or_default();
            if cites.len() < MAX_UNRESOLVED_CITING_NOTES
                && cites.last().map(String::as_str) != Some(src.as_str())
            {
                cites.push(src);
            }
            origins_by_key.entry(fkey).or_default().insert(origin);
        }
    }

    let mut list = Vec::with_capacity(top_keys.len());
    for (folded_key, count, citing_note_count, alias_hint) in top_keys {
        let canonical_display = sample_raw_by_key
            .get(&folded_key)
            .map(|rt| rt.split('#').next().unwrap_or(rt).trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| folded_key.clone());

        let citing_notes = citing_by_key.remove(&folded_key).unwrap_or_default();
        let origins: Vec<String> = origins_by_key
            .remove(&folded_key)
            .map(|set| set.into_iter().collect())
            .unwrap_or_default();

        list.push(UnresolvedTermEntry {
            target: canonical_display,
            reference_count: count,
            citing_note_count,
            citing_notes,
            origins,
            alias_hint_target: alias_hint,
        });
    }

    list.sort_by(|a, b| {
        b.reference_count
            .cmp(&a.reference_count)
            .then_with(|| a.target.cmp(&b.target))
    });
    Ok((list, total_distinct))
}

fn collect_link_issues_by_kind(
    conn: &Connection,
    res_kind: ResolutionKind,
) -> Result<Vec<LinkIssue>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT source_rel_path, origin, raw_target, line, subpath_kind, subpath, candidates_json
         FROM links WHERE resolution_kind = ?1 ORDER BY source_rel_path, line",
    )?;
    let rows = stmt.query_map([res_kind.as_str()], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)? as u32,
            r.get::<_, String>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<String>>(6)?,
        ))
    })?;

    let mut out = Vec::new();
    for r in rows {
        let (src, origin, raw_t, line, subpath_kind, subpath, cands_j) = r?;
        let detail = if res_kind == ResolutionKind::Ambiguous {
            let cands: Vec<String> = match cands_j {
                Some(j) => serde_json::from_str(&j)?,
                None => Vec::new(),
            };
            format!(
                "ambiguous target matches multiple files: {}",
                cands.join(", ")
            )
        } else if subpath_kind == "block" {
            format!("missing block anchor '#^{}'", subpath.unwrap_or_default())
        } else {
            format!("missing heading anchor '#{}'", subpath.unwrap_or_default())
        };
        out.push(LinkIssue {
            source_id: src,
            origin,
            raw_target: raw_t,
            line,
            detail,
        });
    }
    Ok(out)
}
