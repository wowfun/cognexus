use cnx_core::graph_budget::{
    DisplayGraphEdge, DisplayGraphNode, GraphBudgetLimits, prune_display_graph,
};
use cnx_core::profile::{ProfileError, ResolvedVaultProfile, VAULT_CONFIG_REL_PATH};
use cnx_core::query::{
    GetOutcome, get_term, preview_autolinks, query_display_graph, query_relations,
    query_unresolved_with_total, run_doctor, search_vault,
};
use cnx_core::store::{open_store_readonly, open_store_readwrite};
use cnx_core::sync::{SyncOptions, sync_paths, sync_vault};
use cnx_core::write_tx::{WriteGateFlags, apply_autolinks};
use rusqlite::{Connection, TransactionBehavior};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn write_vault_file(root: &Path, rel: &str, content: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(full, content.as_bytes()).unwrap();
}

fn write_manifest(root: &Path, index_roots: &[&str], corpus_only: &[&str], visibility: &str) {
    let idx = index_roots
        .iter()
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let corp = corpus_only
        .iter()
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let toml = format!(
        "schema_version = 1\nvisibility = \"{visibility}\"\nindex_roots = [{idx}]\nwrite_roots = [{idx}]\ncorpus_only_globs = [{corp}]\n"
    );
    write_vault_file(root, VAULT_CONFIG_REL_PATH, &toml);
}

#[test]
fn conformance_ofm_autolink_vectors() {
    #[derive(Deserialize)]
    struct ExpectedWikilink {
        raw_target: String,
        utf8_start: Option<usize>,
        utf8_end: Option<usize>,
        expected_slice: String,
        resolution_kind: String,
        resolved_id: Option<String>,
    }
    #[derive(Deserialize)]
    struct ExpectedMention {
        target_id: String,
        origin: String,
        expected_slice: String,
    }
    #[derive(Deserialize)]
    struct ExpectedProposal {
        target_id: String,
        utf8_start: Option<usize>,
        utf8_end: Option<usize>,
        expected_slice: String,
        replacement: String,
    }
    #[derive(Deserialize)]
    struct RustExpected {
        mentions: Vec<ExpectedMention>,
        proposals: Vec<ExpectedProposal>,
    }
    #[derive(Deserialize)]
    struct RubyProposal {
        target_id: String,
        expected_slice: String,
        replacement: String,
    }
    #[derive(Deserialize)]
    struct RubyPublicExpected {
        #[serde(default)]
        explicit_link_targets: BTreeMap<String, Option<String>>,
        proposals: Vec<RubyProposal>,
    }
    #[derive(Deserialize)]
    struct Case {
        id: String,
        index_roots: Vec<String>,
        corpus_only_globs: Vec<String>,
        files: BTreeMap<String, String>,
        target_file: String,
        expected_wikilinks: Vec<ExpectedWikilink>,
        rust_expected: RustExpected,
        ruby_public_expected: RubyPublicExpected,
        allowed_divergence: Option<String>,
    }
    #[derive(Deserialize)]
    struct Suite {
        schema_version: u32,
        cases: Vec<Case>,
    }

    let raw_json =
        fs::read_to_string(repo_root().join("fixtures/conformance/ofm-autolink.json")).unwrap();
    let suite: Suite = serde_json::from_str(&raw_json).unwrap();
    assert_eq!(suite.schema_version, 1);

    for case in suite.cases {
        match case.allowed_divergence.as_deref() {
            None => {
                assert!(
                    case.ruby_public_expected.explicit_link_targets.is_empty(),
                    "case {}: unexpected explicit_link_targets override without allowed_divergence",
                    case.id
                );
                let rust_tuples: Vec<_> = case
                    .rust_expected
                    .proposals
                    .iter()
                    .map(|p| (&p.target_id, &p.expected_slice, &p.replacement))
                    .collect();
                let ruby_tuples: Vec<_> = case
                    .ruby_public_expected
                    .proposals
                    .iter()
                    .map(|p| (&p.target_id, &p.expected_slice, &p.replacement))
                    .collect();
                assert_eq!(rust_tuples, ruby_tuples, "case {}", case.id);
            }
            Some("public_scope_only") => {
                let has_private_scope = case.index_roots.len() > 1
                    || case.files.keys().any(|k| !k.starts_with("docs/"))
                    || case.files.values().any(|v| v.contains("publish: false"));
                assert!(
                    has_private_scope,
                    "case {}: public_scope_only requires out-of-docs or publish:false private files",
                    case.id
                );
                for target in case
                    .ruby_public_expected
                    .explicit_link_targets
                    .values()
                    .flatten()
                {
                    assert!(
                        target.starts_with("docs/") && case.files.contains_key(target),
                        "case {}: ruby explicit_link_targets override '{}' must reference a public docs/ file",
                        case.id,
                        target
                    );
                }
                let rust_pairs: BTreeSet<_> = case
                    .rust_expected
                    .proposals
                    .iter()
                    .map(|p| (&p.target_id, &p.expected_slice))
                    .collect();
                for p in &case.ruby_public_expected.proposals {
                    assert!(
                        p.target_id.starts_with("docs/"),
                        "case {}: ruby public proposal target '{}' must lie inside public docs/",
                        case.id,
                        p.target_id
                    );
                    assert!(
                        rust_pairs.contains(&(&p.target_id, &p.expected_slice)),
                        "case {}: ruby public proposal {:?} must correspond to a rust proposal",
                        case.id,
                        p.target_id
                    );
                }
            }
            Some(other) => panic!("case {}: unknown allowed_divergence '{other}'", case.id),
        }

        let vault_tmp = TempDir::new().unwrap();
        let cache_tmp = TempDir::new().unwrap();
        let idx_refs: Vec<&str> = case.index_roots.iter().map(String::as_str).collect();
        let corp_refs: Vec<&str> = case.corpus_only_globs.iter().map(String::as_str).collect();
        write_manifest(vault_tmp.path(), &idx_refs, &corp_refs, "private");

        for (rel, body) in &case.files {
            write_vault_file(vault_tmp.path(), rel, body);
        }

        let profile = ResolvedVaultProfile::from_vault_root_with_cache_override(
            vault_tmp.path(),
            Some(cache_tmp.path()),
        )
        .unwrap();
        sync_vault(&profile, SyncOptions::default()).unwrap();

        let raw_target_bytes = fs::read(vault_tmp.path().join(&case.target_file)).unwrap();

        let (_, rel_opt) = query_relations(&profile, &case.target_file, 1, false).unwrap();
        let rel_report = rel_opt.expect("target_file must be indexed");
        let body_edges: Vec<_> = rel_report
            .outgoing
            .iter()
            .filter(|e| e.origin != "frontmatter_category")
            .collect();
        assert_eq!(
            body_edges.len(),
            case.expected_wikilinks.len(),
            "case {}: wikilink count mismatch",
            case.id
        );
        for (actual, exp) in body_edges.iter().zip(case.expected_wikilinks.iter()) {
            assert_eq!(actual.raw_target, exp.raw_target, "case {}", case.id);
            assert_eq!(
                actual.resolution_kind, exp.resolution_kind,
                "case {}",
                case.id
            );
            assert_eq!(actual.resolved_id, exp.resolved_id, "case {}", case.id);
            if let (Some(us), Some(ue)) = (exp.utf8_start, exp.utf8_end) {
                assert_eq!(
                    (actual.utf8_start, actual.utf8_end),
                    (us, ue),
                    "case {}",
                    case.id
                );
            }
            let slice =
                std::str::from_utf8(&raw_target_bytes[actual.utf8_start..actual.utf8_end]).unwrap();
            assert_eq!(slice, exp.expected_slice, "case {}", case.id);
        }

        let (_, proposals) = preview_autolinks(&profile, Some(&case.target_file), false).unwrap();
        assert_eq!(
            proposals.len(),
            case.rust_expected.proposals.len(),
            "case {}: proposal count mismatch: got {:?}",
            case.id,
            proposals
        );
        for (actual, exp) in proposals.iter().zip(case.rust_expected.proposals.iter()) {
            assert_eq!(actual.target_id, exp.target_id, "case {}", case.id);
            assert_eq!(
                actual.expected_slice, exp.expected_slice,
                "case {}",
                case.id
            );
            assert_eq!(actual.replacement, exp.replacement, "case {}", case.id);
            if let (Some(us), Some(ue)) = (exp.utf8_start, exp.utf8_end) {
                assert_eq!(
                    (actual.utf8_start, actual.utf8_end),
                    (us, ue),
                    "case {}",
                    case.id
                );
            }
            let raw_slice =
                std::str::from_utf8(&raw_target_bytes[actual.utf8_start..actual.utf8_end]).unwrap();
            assert_eq!(raw_slice, exp.expected_slice, "case {}", case.id);
        }

        let mut collected_mentions: Vec<(String, String, String)> = Vec::new();
        for note_path in case.files.keys() {
            if note_path == &case.target_file || !profile.is_within_index_roots(note_path) {
                continue;
            }
            if let (_, GetOutcome::Concept { card }) =
                get_term(&profile, note_path, false, false, 50).unwrap()
            {
                for m in card
                    .mentions
                    .iter()
                    .filter(|m| m.source_id == case.target_file)
                {
                    let raw_slice =
                        std::str::from_utf8(&raw_target_bytes[m.utf8_start..m.utf8_end]).unwrap();
                    if m.origin == "implicit_mention" {
                        assert_eq!(raw_slice, m.matched_text, "case {}", case.id);
                    }
                    collected_mentions.push((
                        card.id.clone(),
                        m.origin.clone(),
                        raw_slice.to_string(),
                    ));
                }
            }
        }
        let mut expected_mentions: Vec<(String, String, String)> = case
            .rust_expected
            .mentions
            .iter()
            .map(|m| {
                (
                    m.target_id.clone(),
                    m.origin.clone(),
                    m.expected_slice.clone(),
                )
            })
            .collect();
        collected_mentions.sort();
        expected_mentions.sort();
        assert_eq!(collected_mentions, expected_mentions, "case {}", case.id);
    }
}

#[test]
fn conformance_graph_budget_vectors() {
    #[derive(Deserialize)]
    struct Assertions {
        status: String,
        must_be_connected: bool,
        must_include_nodes: Vec<String>,
        max_node_count: Option<usize>,
        min_edge_count: Option<usize>,
        max_edge_count: Option<usize>,
        max_serialized_bytes: Option<usize>,
        total_nodes: usize,
        total_edges: usize,
    }
    #[derive(Deserialize)]
    struct Case {
        id: String,
        budget: GraphBudgetLimits,
        nodes: Vec<DisplayGraphNode>,
        edges: Vec<DisplayGraphEdge>,
        assertions: Assertions,
    }
    #[derive(Deserialize)]
    struct Suite {
        schema_version: u32,
        cases: Vec<Case>,
    }

    let raw_json =
        fs::read_to_string(repo_root().join("fixtures/conformance/graph-budget.json")).unwrap();
    let suite: Suite = serde_json::from_str(&raw_json).unwrap();
    assert_eq!(suite.schema_version, 1);

    for case in suite.cases {
        let out = prune_display_graph(&case.nodes, &case.edges, case.budget, None);
        assert_eq!(out.status, case.assertions.status, "case {}", case.id);
        assert_eq!(
            out.total_nodes, case.assertions.total_nodes,
            "case {}",
            case.id
        );
        assert_eq!(
            out.total_edges, case.assertions.total_edges,
            "case {}",
            case.id
        );

        let present_ids: BTreeSet<String> = out.nodes.iter().map(|n| n.id.clone()).collect();
        for req in &case.assertions.must_include_nodes {
            assert!(
                present_ids.contains(req),
                "case {}: missing required node '{}'",
                case.id,
                req
            );
        }
        if let Some(max_n) = case.assertions.max_node_count {
            assert!(out.nodes.len() <= max_n, "case {}", case.id);
        }
        if let Some(min_e) = case.assertions.min_edge_count {
            assert!(out.edges.len() >= min_e, "case {}", case.id);
        }
        if let Some(max_e) = case.assertions.max_edge_count {
            assert!(out.edges.len() <= max_e, "case {}", case.id);
        }
        if let Some(max_b) = case.assertions.max_serialized_bytes {
            let wire_bytes = serde_json::to_string(&out).unwrap().len();
            assert!(
                wire_bytes <= max_b,
                "case {}: {wire_bytes} > {max_b}",
                case.id
            );
        }
        if case.assertions.must_be_connected && out.nodes.len() > 1 {
            let mut adj: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for n in &out.nodes {
                adj.insert(n.id.clone(), BTreeSet::new());
            }
            for e in &out.edges {
                adj.get_mut(&e.source).unwrap().insert(e.target.clone());
                adj.get_mut(&e.target).unwrap().insert(e.source.clone());
            }
            let start = out.nodes[0].id.clone();
            let mut seen = BTreeSet::new();
            let mut q = VecDeque::new();
            seen.insert(start.clone());
            q.push_back(start);
            while let Some(cur) = q.pop_front() {
                for nb in &adj[&cur] {
                    if seen.insert(nb.clone()) {
                        q.push_back(nb.clone());
                    }
                }
            }
            assert_eq!(seen.len(), out.nodes.len(), "case {}", case.id);
        }
    }
}

#[test]
fn multibyte_fullwidth_nested_target_dir_and_path_unresolved_regressions() {
    let vault_tmp = TempDir::new().unwrap();
    let cache_tmp = TempDir::new().unwrap();
    write_manifest(vault_tmp.path(), &["docs"], &[], "private");

    // 1. CJK + single ASCII char links (`[[概念A]]`), 4-byte query (`中x`), fullwidth title (`ＡＢ.md`),
    //    nested `docs/target/Strategy.md` (must not be ignored!), and distinct path red-links (`[[a/Foo]]`, `[[b/Foo]]`).
    write_vault_file(vault_tmp.path(), "docs/ＡＢ.md", "Fullwidth concept.\n");
    write_vault_file(
        vault_tmp.path(),
        "docs/target/Strategy.md",
        "Nested target subfolder note citing [[概念A]], [[a/Foo]], and [[b/Foo]].\n",
    );

    let prof = ResolvedVaultProfile::from_vault_root_with_cache_override(
        vault_tmp.path(),
        Some(cache_tmp.path()),
    )
    .unwrap();
    let sync_out = sync_vault(&prof, SyncOptions::default()).unwrap();
    assert_eq!(sync_out.added_notes, 2);

    // Lookup with BOTH lowercase fullwidth `"ａｂ"` AND halfwidth ASCII `"AB"` must match `"docs/ＡＢ.md"`!
    for query in ["ａｂ", "AB", "ab"] {
        let (_, fw_out) = get_term(&prof, query, false, false, 10).unwrap();
        match fw_out {
            GetOutcome::Concept { card } => assert_eq!(card.id, "docs/ＡＢ.md", "query {query}"),
            other => panic!("expected fullwidth Concept match for {query}, got {other:?}"),
        }
    }

    // Lookup of non-existent 4-byte `"中x"` and `"aé"` must fall back cleanly without UTF-8 panic
    let (_, zx_out) = get_term(&prof, "中x", false, false, 10).unwrap();
    assert!(matches!(zx_out, GetOutcome::ConcordanceFallback { .. }));
    let (_, ae_out) = get_term(&prof, "aé", false, false, 10).unwrap();
    assert!(matches!(ae_out, GetOutcome::ConcordanceFallback { .. }));

    // `[[a/Foo]]` and `[[b/Foo]]` must NOT collapse into one unresolved entry (`[[概念A]]` is a 3rd)
    let (_, (unr, _)) = query_unresolved_with_total(&prof, 20, false).unwrap();
    let targets: BTreeSet<String> = unr.into_iter().map(|u| u.target).collect();
    assert_eq!(
        targets,
        BTreeSet::from([
            "a/Foo".to_string(),
            "b/Foo".to_string(),
            "概念A".to_string()
        ])
    );
}

#[test]
fn concordance_phrase_crossing_wikilink_and_newline_matches_consistently() {
    let vault_tmp = TempDir::new().unwrap();
    let cache_tmp = TempDir::new().unwrap();
    write_manifest(vault_tmp.path(), &["docs"], &[], "private");

    let note_raw = "See [[Auto Link]] here\nand continue across newline.\n";
    write_vault_file(vault_tmp.path(), "docs/Auto Link.md", "Definition.\n");
    write_vault_file(vault_tmp.path(), "docs/Note.md", note_raw);

    let prof = ResolvedVaultProfile::from_vault_root_with_cache_override(
        vault_tmp.path(),
        Some(cache_tmp.path()),
    )
    .unwrap();
    sync_vault(&prof, SyncOptions::default()).unwrap();

    // Phrase crossing `[[Auto Link]]`
    let (_, rep1) = search_vault(&prof, "See Auto Link", None, false, 10, false).unwrap();
    assert_eq!(rep1.concordance.occurrence_count, 1);
    assert_eq!(rep1.concordance.segment_count, 1);
    let hit1 = &rep1.concordance.passages[0].hits[0];
    assert_eq!(&note_raw[hit1.utf8_start..hit1.utf8_end], "See [[Auto Link");
    assert_eq!(
        &rep1.concordance.passages[0].plain_text[hit1.plain_start..hit1.plain_end],
        "See Auto Link"
    );

    // Phrase crossing `\n` inside the same paragraph
    let (_, rep2) = search_vault(&prof, "here and continue", None, true, 10, false).unwrap();
    assert_eq!(rep2.concordance.occurrence_count, 1);
    let hit2 = &rep2.concordance.passages[0].hits[0];
    assert_eq!(
        &note_raw[hit2.utf8_start..hit2.utf8_end],
        "here\nand continue"
    );
}

#[test]
fn full_sync_resolves_multiple_batches_and_incremental_sync_revisits_citations() {
    let vault = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    write_manifest(vault.path(), &["docs"], &[], "private");
    write_vault_file(vault.path(), "docs/Target.md", "## Section\n");
    write_vault_file(
        vault.path(),
        "docs/Source.md",
        &"[[Target#Section]] ".repeat(550),
    );
    let profile =
        ResolvedVaultProfile::from_vault_root_with_cache_override(vault.path(), Some(cache.path()))
            .unwrap();
    let resolved = || {
        open_store_readonly(&profile)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM links WHERE source_rel_path = 'docs/Source.md'
         AND resolved_rel_path = 'docs/Target.md'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    };
    sync_vault(&profile, SyncOptions::default()).unwrap();
    assert_eq!(resolved(), 550);
    fs::remove_file(vault.path().join("docs/Target.md")).unwrap();
    sync_vault(&profile, SyncOptions::default()).unwrap();
    assert_eq!(resolved(), 0);
    write_vault_file(vault.path(), "docs/Target.md", "## Section\n");
    sync_vault(&profile, SyncOptions::default()).unwrap();
    assert_eq!(resolved(), 550);
}

#[test]
fn noop_sync_skips_write_transaction_and_preserves_metadata() {
    let vault_tmp = TempDir::new().unwrap();
    let cache_tmp = TempDir::new().unwrap();
    write_manifest(vault_tmp.path(), &["docs"], &[], "private");
    write_vault_file(vault_tmp.path(), "docs/Alpha.md", "Alpha body.\n");

    let prof = ResolvedVaultProfile::from_vault_root_with_cache_override(
        vault_tmp.path(),
        Some(cache_tmp.path()),
    )
    .unwrap();
    let first = sync_vault(&prof, SyncOptions::default()).unwrap();
    let second = sync_vault(&prof, SyncOptions::default()).unwrap();

    assert_eq!(first.meta.index_generation, second.meta.index_generation);
    assert_eq!(first.meta.committed_at_ms, second.meta.committed_at_ms);
    assert_eq!(second.unchanged_notes, 1);
    assert!(!second.reindexed_lexicon);
}

#[test]
fn clip_today_define_tomorrow_and_targeted_sync_paths() {
    let vault_tmp = TempDir::new().unwrap();
    let cache_tmp = TempDir::new().unwrap();
    write_manifest(
        vault_tmp.path(),
        &["docs", "notes"],
        &["docs/Inbox.md"],
        "private",
    );

    let inbox_v1 = "- 09:00 Exploring Epistemic Horizon in knowledge graphs.\n- 10:00 A second note on 认知视界 and [[Future Stub]].\n";
    write_vault_file(vault_tmp.path(), "docs/Inbox.md", inbox_v1);
    write_vault_file(vault_tmp.path(), "docs/a/Shared.md", "Docs Shared.\n");
    write_vault_file(vault_tmp.path(), "notes/a/Shared.md", "Notes Shared.\n");

    let prof = ResolvedVaultProfile::from_vault_root_with_cache_override(
        vault_tmp.path(),
        Some(cache_tmp.path()),
    )
    .unwrap();

    // Uninitialized `sync_paths` bootstraps via full walk
    sync_paths(&prof, &["docs/Inbox.md".to_string()]).unwrap();

    let (_, pre) = get_term(&prof, "Epistemic Horizon", false, false, 20).unwrap();
    match pre {
        GetOutcome::ConcordanceFallback { concordance } => {
            assert_eq!(concordance.occurrence_count, 1);
            let hit = &concordance.passages[0].hits[0];
            assert_eq!(&inbox_v1[hit.utf8_start..hit.utf8_end], "Epistemic Horizon");
        }
        other => panic!("expected ConcordanceFallback, got {other:?}"),
    }

    // Define tomorrow via `sync_paths`
    write_vault_file(
        vault_tmp.path(),
        "docs/Epistemic Horizon.md",
        "---\naliases:\n  - 认知视界\ndescription: Boundary of articulated concepts.\n---\nBody.\n",
    );
    write_vault_file(vault_tmp.path(), "docs/Future Stub.md", "Now defined.\n");
    sync_paths(
        &prof,
        &[
            "docs/Epistemic Horizon.md".to_string(),
            "docs/Future Stub.md".to_string(),
        ],
    )
    .unwrap();

    let (_, post) = get_term(&prof, "认知视界", true, false, 20).unwrap();
    match post {
        GetOutcome::Concept { card } => {
            assert_eq!(card.id, "docs/Epistemic Horizon.md");
            assert_eq!(card.mention_counts.implicit_mention, 2);
            assert!(card.raw_body.as_deref().unwrap().contains("Body."));
        }
        other => panic!("expected Concept, got {other:?}"),
    }
    let (_, (unr, _)) = query_unresolved_with_total(&prof, 20, false).unwrap();
    assert!(unr.is_empty());

    // Short 1-char CJK query via `instr(folded_plain)` recalls exact passage
    let (_, short_cjk) = search_vault(&prof, "界", None, true, 10, false).unwrap();
    assert_eq!(short_cjk.concordance.occurrence_count, 1);
}

#[test]
fn randomized_edits_incremental_sync_equals_full_rebuild() {
    // Deterministic PRNG property test verifying that 24 steps of interleaved note additions,
    // CJK custom-word introductions/removals, edits above headings, alias changes, deletions,
    // and shadow file mutations yield the EXACT same index tables as `sync --rebuild`.
    let vault_tmp = TempDir::new().unwrap();
    let cache_inc = TempDir::new().unwrap();
    let cache_reb = TempDir::new().unwrap();
    write_manifest(vault_tmp.path(), &["docs"], &["docs/Stream.md"], "private");

    let prof_inc = ResolvedVaultProfile::from_vault_root_with_cache_override(
        vault_tmp.path(),
        Some(cache_inc.path()),
    )
    .unwrap();
    let prof_reb = ResolvedVaultProfile::from_vault_root_with_cache_override(
        vault_tmp.path(),
        Some(cache_reb.path()),
    )
    .unwrap();

    let snapshot_db_digest = |conn: &Connection| -> serde_json::Value {
        let dump_query = |sql: &str| -> Vec<Vec<serde_json::Value>> {
            let mut stmt = conn.prepare(sql).unwrap();
            let col_cnt = stmt.column_count();
            stmt.query_map([], |r| {
                let mut row_vals = Vec::with_capacity(col_cnt);
                for idx in 0..col_cnt {
                    let v = match r.get_ref(idx)? {
                        rusqlite::types::ValueRef::Null => serde_json::Value::Null,
                        rusqlite::types::ValueRef::Integer(i) => serde_json::json!(i),
                        rusqlite::types::ValueRef::Real(f) => serde_json::json!(f),
                        rusqlite::types::ValueRef::Text(t) => {
                            serde_json::json!(String::from_utf8_lossy(t))
                        }
                        rusqlite::types::ValueRef::Blob(b) => serde_json::json!(b),
                    };
                    row_vals.push(v);
                }
                Ok(row_vals)
            })
            .unwrap()
            .map(Result::unwrap)
            .collect()
        };

        let notes = dump_query(
            "SELECT rel_path, folded_rel_path, title, folded_title, file_size, file_blake3,
                    is_corpus_only, inbound_degree, description, definition_summary,
                    folded_definition, heading_anchors_json, block_ids_json,
                    protected_spans_json, diagnostics_json
             FROM notes ORDER BY rel_path",
        );
        let aliases = dump_query(
            "SELECT note_rel_path, ordinal, alias, folded_alias
             FROM note_aliases ORDER BY note_rel_path, ordinal",
        );
        let shadows =
            dump_query("SELECT rel_path, folded_basename FROM shadow_files ORDER BY rel_path");
        let segments = dump_query(
            "SELECT note_rel_path, ordinal, kind, heading_path_json, heading_anchor, block_id,
                    start_line, end_line, utf8_start, utf8_end, raw_text, folded_plain
             FROM segments ORDER BY note_rel_path, ordinal",
        );
        let links = dump_query(
            "SELECT l.source_rel_path, s.ordinal, l.origin, l.raw_target, l.folded_target,
                    l.folded_basename, l.display_text, l.subpath_kind, l.subpath,
                    l.line, l.utf8_start, l.utf8_end, l.resolution_kind,
                    l.resolved_rel_path, l.alias_hint_target, l.candidates_json
             FROM links l
             LEFT JOIN segments s ON s.segment_id = l.segment_id
             ORDER BY l.source_rel_path, l.line, l.utf8_start, l.raw_target",
        );
        let mentions = dump_query(
            "SELECT m.source_rel_path, s.ordinal, m.target_rel_path, m.utf8_start, m.utf8_end
             FROM implicit_mentions m
             JOIN segments s ON s.segment_id = m.segment_id
             ORDER BY m.source_rel_path, m.utf8_start, m.target_rel_path",
        );
        let lex = dump_query(
            "SELECT folded_term, target_rel_path FROM lexicon_terms ORDER BY folded_term",
        );

        // Check trigram FTS match parity across CJK and ASCII probes (>= 3 chars)
        let mut trigram_probes = BTreeMap::new();
        for probe in ["\"horizon\"", "\"认知视界\"", "\"知识图谱\"", "\"alpha\""] {
            let matched_notes: Vec<String> = conn
                .prepare(
                    "SELECT DISTINCT s.note_rel_path
                     FROM segments_trigram t
                     JOIN segments s ON s.segment_id = t.rowid
                     WHERE t.folded_plain MATCH ?1
                     ORDER BY s.note_rel_path",
                )
                .unwrap()
                .query_map([probe], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            trigram_probes.insert(probe.to_string(), matched_notes);
        }

        serde_json::json!({
            "notes": notes,
            "note_aliases": aliases,
            "shadow_files": shadows,
            "segments": segments,
            "links": links,
            "mentions": mentions,
            "lexicon_terms": lex,
            "trigram_probes": trigram_probes,
        })
    };

    write_vault_file(
        vault_tmp.path(),
        "docs/Stream.md",
        "- Initial stream discussing 认知视界与知识图谱演化 and AlphaNode.\n",
    );
    sync_vault(&prof_inc, SyncOptions::default()).unwrap();

    let pool_names = [
        "docs/AlphaNode.md",
        "docs/BetaNode.md",
        "docs/认知视界.md",
        "docs/知识图谱.md",
        "docs/ConceptA.md",
        "BetaNode.md", // root shadow file!
    ];

    let mut state: u64 = 0x5EED_C0DE_2026_1217;
    let mut next_u64 = || -> u64 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    for step in 0..24 {
        let idx = (next_u64() as usize) % pool_names.len();
        let target = pool_names[idx];
        let op = next_u64() % 4;

        if op == 0 {
            let _ = fs::remove_file(vault_tmp.path().join(target));
        } else {
            let prefix_lines = "\n".repeat(((next_u64() % 3) + 1) as usize);
            let alias_line = if next_u64().is_multiple_of(2) {
                "aliases:\n  - 视界别名\n  - HorizonAlias\n"
            } else {
                ""
            };
            let body = format!(
                "---\n{alias_line}description: Step {step} definition.\n---\n{prefix_lines}## HeadingOne\n\nParagraph in step {step} linking [[BetaNode#HeadingOne]] and mentioning AlphaNode and 认知视界与知识图谱.\n"
            );
            write_vault_file(vault_tmp.path(), target, &body);
        }

        // Alternate between `sync_paths` and `sync_vault(verify_hash: true)` on the incremental store
        if step % 2 == 0 {
            sync_paths(&prof_inc, &[target.to_string()]).unwrap();
        } else {
            sync_vault(
                &prof_inc,
                SyncOptions {
                    rebuild: false,
                    verify_hash: true,
                },
            )
            .unwrap();
        }

        // Verify exact database & proposal parity every 4 steps
        if step % 4 == 3 {
            sync_vault(
                &prof_reb,
                SyncOptions {
                    rebuild: true,
                    verify_hash: true,
                },
            )
            .unwrap();

            let conn_i = open_store_readonly(&prof_inc).unwrap();
            let conn_r = open_store_readonly(&prof_reb).unwrap();
            assert_eq!(
                snapshot_db_digest(&conn_i),
                snapshot_db_digest(&conn_r),
                "incremental DB drifted from full rebuild at step {step}"
            );

            let (_, prop_i) = preview_autolinks(&prof_inc, None, false).unwrap();
            let (_, prop_r) = preview_autolinks(&prof_reb, None, false).unwrap();
            assert_eq!(prop_i, prop_r, "proposals drifted at step {step}");
        }
    }
}

#[test]
fn relations_depth_two_display_graph_and_search_tiers() {
    let vault_tmp = TempDir::new().unwrap();
    let cache_tmp = TempDir::new().unwrap();

    let manifest = r#"
schema_version = 1
visibility = "private"
index_roots = ["docs"]
write_roots = ["docs"]

[autolink]
enabled = true
min_cjk_chars = 3
min_ascii_chars = 4
ignore_terms = ["IgnoredTerm"]
"#;
    write_vault_file(vault_tmp.path(), VAULT_CONFIG_REL_PATH, manifest);
    write_vault_file(
        vault_tmp.path(),
        "docs/Graph.md",
        "---\ncategories:\n  - \"[[Topic]]\"\ndescription: Exact match.\n---\nLinks to [[GraphPrefix]].\n",
    );
    write_vault_file(
        vault_tmp.path(),
        "docs/GraphPrefix.md",
        "---\ncategories:\n  - \"[[Topic]]\"\ndescription: Prefix match.\n---\nLinks to [[SubGraphNode]].\n",
    );
    write_vault_file(
        vault_tmp.path(),
        "docs/SubGraphNode.md",
        "---\ndescription: Substring match.\n---\nLeaf.\n",
    );
    write_vault_file(
        vault_tmp.path(),
        "docs/DefinitionOnly.md",
        "---\ndescription: Mentions graph in summary.\n---\nLinks to [[GraphPrefix]].\n",
    );
    write_vault_file(vault_tmp.path(), "docs/Topic.md", "Category.\n");
    write_vault_file(vault_tmp.path(), "docs/AI.md", "Short ASCII.\n");
    write_vault_file(vault_tmp.path(), "docs/认知.md", "Short CJK.\n");
    write_vault_file(vault_tmp.path(), "docs/IgnoredTerm.md", "Ignored.\n");
    write_vault_file(
        vault_tmp.path(),
        "docs/OrphanNote.md",
        "Prose mentioning AI and 认知 and IgnoredTerm.\n",
    );

    let prof = ResolvedVaultProfile::from_vault_root_with_cache_override(
        vault_tmp.path(),
        Some(cache_tmp.path()),
    )
    .unwrap();
    sync_vault(&prof, SyncOptions::default()).unwrap();

    let (_, search) = search_vault(&prof, "graph", None, false, 10, false).unwrap();
    let tiers: Vec<(&str, &str)> = search
        .concept_hits
        .iter()
        .map(|h| (h.title.as_str(), h.match_tier.as_str()))
        .collect();
    assert_eq!(
        tiers,
        vec![
            ("Graph", "exact_term"),
            ("GraphPrefix", "prefix_term"),
            ("SubGraphNode", "substring_term"),
            ("DefinitionOnly", "definition"),
        ]
    );

    let (_, cat_search) = search_vault(&prof, "graph", Some("Topic"), false, 10, false).unwrap();
    let cat_titles: Vec<&str> = cat_search
        .concept_hits
        .iter()
        .map(|h| h.title.as_str())
        .collect();
    assert_eq!(cat_titles, vec!["Graph", "GraphPrefix"]);

    let (_, d2) = query_relations(&prof, "Graph", 2, false).unwrap();
    assert_eq!(
        d2.unwrap().neighbor_ids,
        vec![
            "docs/DefinitionOnly.md",
            "docs/GraphPrefix.md",
            "docs/SubGraphNode.md",
            "docs/Topic.md",
        ]
    );

    let (_, dg) = query_display_graph(
        &prof,
        Some("Graph"),
        GraphBudgetLimits {
            max_nodes: 3,
            max_edges: 10,
            max_bytes: 16384,
        },
        false,
    )
    .unwrap();
    assert_eq!(dg.unwrap().nodes.len(), 3);

    let (_, orphan_props) = preview_autolinks(&prof, Some("docs/OrphanNote.md"), false).unwrap();
    assert!(orphan_props.is_empty());
}

#[test]
fn profile_discovery_precedence_and_manifest_schema_check() {
    let v_explicit = TempDir::new().unwrap();
    let v_env = TempDir::new().unwrap();
    let v_local = TempDir::new().unwrap();
    let v_global = TempDir::new().unwrap();
    let empty_cwd = TempDir::new().unwrap();
    let cfg_dir = TempDir::new().unwrap();
    write_manifest(v_local.path(), &["docs"], &[], "private");
    fs::create_dir_all(v_local.path().join("docs")).unwrap();

    let global_state = cfg_dir.path().join("state.toml");
    fs::write(
        &global_state,
        format!("active_vault = '{}'\n", v_global.path().display()),
    )
    .unwrap();

    assert_eq!(
        ResolvedVaultProfile::discover_with_env(
            Some(v_explicit.path()),
            Some(&v_env.path().to_string_lossy()),
            v_local.path(),
            Some(&global_state),
        )
        .unwrap()
        .vault_root,
        fs::canonicalize(v_explicit.path()).unwrap()
    );
    assert_eq!(
        ResolvedVaultProfile::discover_with_env(
            None,
            Some(&v_env.path().to_string_lossy()),
            v_local.path(),
            Some(&global_state),
        )
        .unwrap()
        .vault_root,
        fs::canonicalize(v_env.path()).unwrap()
    );
    assert_eq!(
        ResolvedVaultProfile::discover_with_env(
            None,
            None,
            &v_local.path().join("docs"),
            Some(&global_state),
        )
        .unwrap()
        .vault_root,
        fs::canonicalize(v_local.path()).unwrap()
    );
    assert_eq!(
        ResolvedVaultProfile::discover_with_env(None, None, empty_cwd.path(), Some(&global_state))
            .unwrap()
            .vault_root,
        fs::canonicalize(v_global.path()).unwrap()
    );
    assert!(matches!(
        ResolvedVaultProfile::discover_with_env(None, None, empty_cwd.path(), None),
        Err(ProfileError::VaultNotConfigured)
    ));

    let bad_schema = TempDir::new().unwrap();
    write_vault_file(
        bad_schema.path(),
        VAULT_CONFIG_REL_PATH,
        "schema_version = 99\n",
    );
    assert!(matches!(
        ResolvedVaultProfile::from_vault_root(bad_schema.path()),
        Err(ProfileError::UnsupportedSchemaVersion { found: 99, .. })
    ));

    // Unknown TOML keys (`index_root` typo instead of `index_roots`) must fail closed!
    let typo_manifest = TempDir::new().unwrap();
    write_vault_file(
        typo_manifest.path(),
        VAULT_CONFIG_REL_PATH,
        "schema_version = 1\nindex_root = [\"docs\"]\n",
    );
    assert!(matches!(
        ResolvedVaultProfile::from_vault_root(typo_manifest.path()),
        Err(ProfileError::InvalidToml { .. })
    ));
}

#[test]
fn doctor_error_vs_warning_severity_and_concurrent_readonly_wal_isolation() {
    let vault_tmp = TempDir::new().unwrap();
    let cache_tmp = TempDir::new().unwrap();

    write_manifest(vault_tmp.path(), &["docs"], &[], "private");
    write_vault_file(
        vault_tmp.path(),
        "docs/Alpha.md",
        "---\naliases:\n  - SharedAlias\n---\nAlpha body.\n",
    );
    write_vault_file(
        vault_tmp.path(),
        "docs/Beta.md",
        "---\naliases:\n  - SharedAlias\n---\nBeta body.\n",
    );

    let prof = ResolvedVaultProfile::from_vault_root_with_cache_override(
        vault_tmp.path(),
        Some(cache_tmp.path()),
    )
    .unwrap();
    sync_vault(&prof, SyncOptions::default()).unwrap();

    // Ambiguous lexicon alias is a warning (not an error), so `healthy` remains true
    let (_, warn_doc) = run_doctor(&prof, false).unwrap();
    assert!(warn_doc.healthy);
    assert_eq!(warn_doc.error_count, 0);
    assert_eq!(warn_doc.warning_count, 1);

    // Adding a conflicting `.github/jekyll-obsidian.yml` produces hard profile errors -> `healthy == false`
    write_vault_file(
        vault_tmp.path(),
        ".github/jekyll-obsidian.yml",
        "title: LeakTest\nwebsite:\n  source: other_folder\n  theme: minimal\n",
    );
    let (_, err_doc) = run_doctor(&prof, false).unwrap();
    assert!(!err_doc.healthy);
    assert!(err_doc.error_count >= 2);

    // Active `BEGIN IMMEDIATE` write transaction must not block a brand-new readonly connection
    let mut writer_conn = open_store_readwrite(&prof).unwrap();
    let gen_before: String = open_store_readonly(&prof)
        .unwrap()
        .query_row(
            "SELECT value FROM meta WHERE key = 'index_generation'",
            [],
            |r| r.get(0),
        )
        .unwrap();

    {
        let writer_tx = writer_conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        writer_tx
            .execute(
                "UPDATE meta SET value = '999' WHERE key = 'index_generation'",
                [],
            )
            .unwrap();
        writer_tx.execute("DELETE FROM notes", []).unwrap();

        let (meta_mid, outcome_mid) = get_term(&prof, "Alpha", false, false, 10).unwrap();
        assert_eq!(meta_mid.index_generation.to_string(), gen_before);
        assert!(matches!(outcome_mid, GetOutcome::Concept { .. }));
    }

    let (meta_after, outcome_after) = get_term(&prof, "Alpha", false, false, 10).unwrap();
    assert_eq!(meta_after.index_generation.to_string(), gen_before);
    assert!(matches!(outcome_after, GetOutcome::Concept { .. }));
}

#[test]
fn adversarial_scanner_fuzz_ofm_protection_and_focused_graph_locality() {
    use cnx_core::frontmatter::parse_frontmatter;
    use cnx_core::ofm::scan_ofm;
    use cnx_core::segment::slice_segments;

    let vault_tmp = TempDir::new().unwrap();
    let cache_tmp = TempDir::new().unwrap();
    write_manifest(vault_tmp.path(), &["docs"], &[], "private");

    write_vault_file(vault_tmp.path(), "README.md", "Root shadow readme.\n");
    write_vault_file(
        vault_tmp.path(),
        "docs/Alpha.md",
        "---\ncategories:\n  - '[[Topic]]'\n---\n# Parent\n\n## Leaf\n\nAlpha body.\n",
    );
    write_vault_file(vault_tmp.path(), "docs/Topic.md", "Category concept.\n");
    write_vault_file(vault_tmp.path(), "docs/Beta.md", "Beta concept.\n");
    write_vault_file(vault_tmp.path(), "docs/Gamma.md", "Gamma concept.\n");

    let note_raw = "\
\\中 and \\😀 before [[Alpha#]] and [[Alpha#Parent#Leaf]] and [[README]].

## Heading About [[Beta]] and Gamma

- Top item
    - Four-space nested item linking [[Topic]]
\t- Tab-nested item with unmatched `backtick and [[Alpha]] and x < y < z

Protected tokens: #Gamma and $Gamma + 1$ and $$Gamma^2$$ and [^Gamma].

[^Gamma]: Footnote definition.
";
    write_vault_file(vault_tmp.path(), "docs/Adversarial.md", note_raw);
    write_vault_file(
        vault_tmp.path(),
        "docs/UnclosedFm.md",
        "---\ndescription: forgot closing delimiter\n\nBody still links [[Alpha]].\n",
    );

    let prof = ResolvedVaultProfile::from_vault_root_with_cache_override(
        vault_tmp.path(),
        Some(cache_tmp.path()),
    )
    .unwrap();
    sync_vault(&prof, SyncOptions::default()).unwrap();

    // Check single-quoted category `'[[Topic]]'` resolved with real line & non-zero UTF-8 span!
    let (_, alpha_rel) = query_relations(&prof, "Alpha", 1, false).unwrap();
    let alpha_edges = alpha_rel.unwrap().outgoing;
    assert_eq!(alpha_edges.len(), 1);
    assert_eq!(alpha_edges[0].origin, "frontmatter_category");
    assert_eq!(alpha_edges[0].resolution_kind, "resolved");
    assert_eq!(alpha_edges[0].resolved_id.as_deref(), Some("docs/Topic.md"));
    assert_eq!(alpha_edges[0].line, 3);
    assert!(alpha_edges[0].utf8_end > alpha_edges[0].utf8_start);

    // Check all wikilinks in `Adversarial.md` (heading, 4-space list, tab list + unmatched backtick + `<`)
    let (_, adv_rel) = query_relations(&prof, "Adversarial", 1, false).unwrap();
    let adv_out = adv_rel.unwrap().outgoing;
    let resolved_pairs: Vec<(&str, &str)> = adv_out
        .iter()
        .map(|e| (e.raw_target.as_str(), e.resolution_kind.as_str()))
        .collect();
    assert_eq!(
        resolved_pairs,
        vec![
            ("Alpha#", "resolved"),
            ("Alpha#Parent#Leaf", "resolved"),
            ("README", "out_of_scope"),
            ("Beta", "resolved"),
            ("Topic", "resolved"),
            ("Alpha", "resolved"),
        ]
    );

    // `[[README]]` (shadow out_of_scope) must NOT pollute `cnx unresolved`!
    let (_, (unr, _)) = query_unresolved_with_total(&prof, 20, false).unwrap();
    assert!(
        unr.is_empty(),
        "out_of_scope shadow link must not enter unresolved: {unr:?}"
    );

    // `Gamma` appeared ONLY inside ATX heading, `#Gamma` tag, `$Gamma + 1$`, `$$Gamma^2$$`, and `[^Gamma]` ->
    // MUST produce ZERO autolink proposals!
    let (_, adv_props) = preview_autolinks(&prof, Some("docs/Adversarial.md"), false).unwrap();
    assert!(
        adv_props.is_empty(),
        "protected heading/tag/math/footnote spans must never autolink: {adv_props:?}"
    );

    // Unclosed frontmatter emits diagnostic in `doctor` without swallowing `[[Alpha]]` in the body!
    let (_, doc_rep) = run_doctor(&prof, false).unwrap();
    assert!(
        doc_rep
            .frontmatter_issues
            .iter()
            .any(|i| i.note_id == "docs/UnclosedFm.md" && i.code == "unclosed_frontmatter")
    );
    let (_, unclosed_rel) = query_relations(&prof, "UnclosedFm", 1, false).unwrap();
    assert_eq!(unclosed_rel.unwrap().outgoing.len(), 1);

    // Pathological 50,000-char `[<` adversarial line scans deterministically in linear pass
    let adversarial_line = "[<".repeat(25_000) + " [[Alpha]]";
    let fast_scan = scan_ofm(&adversarial_line, 0);
    assert_eq!(fast_scan.wikilinks.len(), 1);
    assert_eq!(fast_scan.wikilinks[0].raw_target, "Alpha");

    // Focused `prune_display_graph` must stay 100% inside `current_id`'s connected component
    let nodes = vec![
        DisplayGraphNode {
            id: "focus".into(),
            title: "Focus".into(),
            url: "/focus/".into(),
            degree: 0,
        },
        DisplayGraphNode {
            id: "n1".into(),
            title: "N1".into(),
            url: "/n1/".into(),
            degree: 0,
        },
        DisplayGraphNode {
            id: "n2".into(),
            title: "N2".into(),
            url: "/n2/".into(),
            degree: 0,
        },
        DisplayGraphNode {
            id: "hub1".into(),
            title: "Hub1".into(),
            url: "/h1/".into(),
            degree: 0,
        },
        DisplayGraphNode {
            id: "hub2".into(),
            title: "Hub2".into(),
            url: "/h2/".into(),
            degree: 0,
        },
        DisplayGraphNode {
            id: "hub3".into(),
            title: "Hub3".into(),
            url: "/h3/".into(),
            degree: 0,
        },
        DisplayGraphNode {
            id: "hub4".into(),
            title: "Hub4".into(),
            url: "/h4/".into(),
            degree: 0,
        },
    ];
    let edges = vec![
        DisplayGraphEdge {
            source: "focus".into(),
            target: "n1".into(),
            kind: "link".into(),
            count: 1,
        },
        DisplayGraphEdge {
            source: "n1".into(),
            target: "n2".into(),
            kind: "link".into(),
            count: 1,
        },
        DisplayGraphEdge {
            source: "hub1".into(),
            target: "hub2".into(),
            kind: "link".into(),
            count: 5,
        },
        DisplayGraphEdge {
            source: "hub1".into(),
            target: "hub3".into(),
            kind: "link".into(),
            count: 5,
        },
        DisplayGraphEdge {
            source: "hub1".into(),
            target: "hub4".into(),
            kind: "link".into(),
            count: 5,
        },
        DisplayGraphEdge {
            source: "hub2".into(),
            target: "hub3".into(),
            kind: "link".into(),
            count: 5,
        },
        DisplayGraphEdge {
            source: "hub2".into(),
            target: "hub4".into(),
            kind: "link".into(),
            count: 5,
        },
    ];
    let focused = prune_display_graph(
        &nodes,
        &edges,
        GraphBudgetLimits {
            max_nodes: 6,
            max_edges: 20,
            max_bytes: 16384,
        },
        Some("focus"),
    );
    let focused_ids: BTreeSet<String> = focused.nodes.into_iter().map(|n| n.id).collect();
    assert_eq!(
        focused_ids,
        BTreeSet::from(["focus".to_string(), "n1".to_string(), "n2".to_string()]),
        "focused display graph must never pull in disconnected global hubs"
    );

    // Randomized 500-document multibyte + escape + bracket + backtick + math scanner fuzzing
    let alphabet = [
        "\\",
        "`",
        "```",
        "[",
        "]",
        "[[",
        "]]",
        "![[",
        "|",
        "#",
        "^",
        "$",
        "$$",
        "<",
        ">",
        "%",
        "%%",
        "\n",
        "\r\n",
        "    ",
        "\t",
        "a",
        "中",
        "é",
        "Cafe\u{301}",
        "😀",
        "---\n",
    ];
    let mut rng: u64 = 0xCAFE_BEEF_2026_1218;
    let mut next_rand = || -> usize {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng as usize
    };

    for iter in 0..500 {
        let tok_count = (next_rand() % 60) + 1;
        let mut doc = String::new();
        for _ in 0..tok_count {
            doc.push_str(alphabet[next_rand() % alphabet.len()]);
        }
        let fm = parse_frontmatter(&doc);
        assert!(doc.is_char_boundary(fm.byte_end), "iter {iter}");
        let scan = scan_ofm(&doc, fm.byte_end);
        for wl in &scan.wikilinks {
            assert!(
                wl.utf8_start < wl.utf8_end
                    && wl.utf8_end <= doc.len()
                    && doc.is_char_boundary(wl.utf8_start)
                    && doc.is_char_boundary(wl.utf8_end),
                "invalid wikilink span at iter {iter}"
            );
        }
        for &(s, e) in &scan.protected_spans {
            assert!(
                s < e && e <= doc.len() && doc.is_char_boundary(s) && doc.is_char_boundary(e),
                "invalid protected span at iter {iter}"
            );
        }
        let seg_doc = slice_segments("Fuzz", &doc, &fm, &scan);
        for seg in &seg_doc.segments {
            assert!(
                seg.utf8_start <= seg.utf8_end
                    && seg.utf8_end <= doc.len()
                    && doc.is_char_boundary(seg.utf8_start)
                    && doc.is_char_boundary(seg.utf8_end),
                "invalid segment span at iter {iter}"
            );
        }
    }
}

#[test]
fn bom_frontmatter_attachment_embeds_exclude_globs_broken_block_anchors_and_autolink_index_plan() {
    let vault_tmp = TempDir::new().unwrap();
    let cache_tmp = TempDir::new().unwrap();
    write_vault_file(
        vault_tmp.path(),
        VAULT_CONFIG_REL_PATH,
        "schema_version = 1\nvisibility = \"private\"\nindex_roots = [\"docs\"]\nwrite_roots = [\"docs\"]\nexclude_globs = [\"docs/drafts/**\", \"docs/hidden\"]\n\n[autolink]\nenabled = true\nmin_cjk_chars = 2\nmin_ascii_chars = 2\n",
    );

    // 1. UTF-8 BOM + YAML frontmatter + fullwidth ASCII prose + attachment embeds + dotted concept `[[Node.js]]`
    write_vault_file(
        vault_tmp.path(),
        "docs/AI.md",
        "\u{FEFF}---\naliases:\n  - Artificial Intelligence\ndescription: BOM-prefixed concept note.\n---\n# Section\n\nCore AI body.\n",
    );
    write_vault_file(
        vault_tmp.path(),
        "docs/AnchorHost.md",
        "# Existing Heading\n\nHost note.\n",
    );
    write_vault_file(
        vault_tmp.path(),
        "docs/BomNoFm.md",
        "\u{FEFF}# Heading After BOM\n\nMentions ＡＩ in prose, embeds ![[paper.pdf#page=2]] and ![[diagram.png|400]], links missing [[Node.js]], and cites broken [[AnchorHost#^missing-blk]].\n",
    );
    write_vault_file(
        vault_tmp.path(),
        "docs/drafts/Excluded.md",
        "Excluded draft linking [[GhostFromDraft]].\n",
    );

    #[cfg(unix)]
    {
        let outside = TempDir::new().unwrap();
        write_vault_file(outside.path(), "Secret.md", "Outside vault.\n");
        std::os::unix::fs::symlink(
            outside.path().join("Secret.md"),
            vault_tmp.path().join("docs/EscapingSymlink.md"),
        )
        .unwrap();
    }

    let prof = ResolvedVaultProfile::from_vault_root_with_cache_override(
        vault_tmp.path(),
        Some(cache_tmp.path()),
    )
    .unwrap();
    let sync_rep = sync_vault(&prof, SyncOptions::default()).unwrap();
    write_vault_file(vault_tmp.path(), "docs/hidden/New.md", "Hidden");
    let filtered = sync_paths(&prof, &["docs/hidden/New.md".to_string()]).unwrap();
    assert_eq!(
        filtered.added_notes, 0,
        "targeted sync must skip excluded parents"
    );
    assert_eq!(
        sync_rep.added_notes, 3,
        "exclude_globs and escaping symlinks must not be indexed"
    );
    #[cfg(unix)]
    assert!(
        !sync_rep.scope_warnings.is_empty(),
        "escaping symlink must emit scope_warnings"
    );

    // BOM-prefixed `AI.md` parsed frontmatter cleanly (`description` + `aliases`)
    let (_, ai_out) = get_term(&prof, "Artificial Intelligence", false, false, 10).unwrap();
    match ai_out {
        GetOutcome::Concept { card } => {
            assert_eq!(card.id, "docs/AI.md");
            assert_eq!(
                card.description.as_deref(),
                Some("BOM-prefixed concept note.")
            );
        }
        other => panic!("expected BOM frontmatter alias match, got {other:?}"),
    }

    // `![[paper.pdf#page=2]]` and `![[diagram.png|400]]` resolve to `attachment` (absent from unresolved),
    // while `[[Node.js]]` resolves to `missing` (present in unresolved)!
    let (_, (unr, _)) = query_unresolved_with_total(&prof, 20, false).unwrap();
    let unr_targets: Vec<String> = unr.into_iter().map(|u| u.target).collect();
    assert_eq!(unr_targets, vec!["Node.js".to_string()]);

    // Broken block anchor formats `#^missing-blk` (not `#missing-blk`) in `run_doctor`
    let (_, doc_rep) = run_doctor(&prof, false).unwrap();
    assert!(
        doc_rep.broken_fragments.iter().any(
            |b| b.detail.contains("#^missing-blk") && b.raw_target == "AnchorHost#^missing-blk"
        ),
        "expected broken block fragment diagnostic: {:?}",
        doc_rep.broken_fragments
    );

    // Fullwidth `"ＡＩ"` in `BomNoFm.md` produces exact UTF-8 byte proposal and applies cleanly despite leading 3-byte BOM!
    let (_, props) = preview_autolinks(&prof, Some("docs/BomNoFm.md"), false).unwrap();
    assert_eq!(props.len(), 1);
    assert_eq!(props[0].expected_slice, "ＡＩ");
    assert_eq!(props[0].replacement, "[[AI|ＡＩ]]");

    let apply_res = apply_autolinks(
        &prof,
        Some("docs/BomNoFm.md"),
        None,
        &WriteGateFlags::default(),
    )
    .unwrap();
    assert_eq!(apply_res.total_replacements, 1);
    let updated_bom_note = fs::read_to_string(vault_tmp.path().join("docs/BomNoFm.md")).unwrap();
    assert!(updated_bom_note.starts_with("\u{FEFF}# Heading After BOM\n"));
    assert!(updated_bom_note.contains("Mentions [[AI|ＡＩ]] in prose"));
}

#[test]
fn review_regressions_combining_marks_ofm_escapes_profile_checks_and_sync_locality() {
    use cnx_core::frontmatter::parse_frontmatter;
    use cnx_core::ofm::scan_ofm;
    use cnx_core::segment::slice_segments;

    let vault_tmp = TempDir::new().unwrap();
    let cache_tmp = TempDir::new().unwrap();
    write_manifest(vault_tmp.path(), &["docs"], &[], "private");

    // 1. Combining mark word boundary: concept "i" / "e" must not match inside Turkish `İSTANBUL` or `e\u{0301}clair`.
    write_vault_file(vault_tmp.path(), "docs/i.md", "Single letter concept.\n");
    write_vault_file(vault_tmp.path(), "docs/e.md", "Single letter e.\n");
    write_vault_file(
        vault_tmp.path(),
        "docs/Alpha.md",
        "---\ndescription: Alpha concept.\n---\n# Section 1\n\nMentions İSTANBUL and e\u{0301}clair.\n",
    );
    write_vault_file(
        vault_tmp.path(),
        "docs/Beta.md",
        "Links [[Alpha]] cleanly.\n",
    );

    // 2. Closed `%%...%%`, escaped `\[[Alpha]]`, inline code `` `[[Alpha]]` ``, and trailing unclosed `%%` in OFM & segment plain text.
    let comment_and_escape = "\
Closed %%secret comment%% hidden.

Escaped \\[[Alpha]] and inline `[[Alpha]]` are not links.

Trailing unclosed %% marker still keeps [[Alpha]] visible.
";
    let fm = parse_frontmatter(comment_and_escape);
    let scan = scan_ofm(comment_and_escape, fm.byte_end);
    assert_eq!(scan.wikilinks.len(), 1, "only real [[Alpha]] should scan");
    assert_eq!(scan.comment_spans.len(), 1);
    let segs = slice_segments("Comments", comment_and_escape, &fm, &scan);
    let combined_plain: String = segs
        .segments
        .iter()
        .map(|s| s.plain_text.as_str())
        .collect();
    assert!(combined_plain.contains("Alpha"));
    assert!(
        !combined_plain.contains("secret comment"),
        "closed OFM comment must not leak into plain text: {combined_plain:?}"
    );
    assert!(
        !combined_plain.contains("[[Alpha]]") || combined_plain.contains("Escaped [[Alpha]]"),
        "escaped brackets should preserve literal text"
    );

    // 3. `.obsidian/daily-notes.json` outside `write_roots` & invalid `website.source` in doctor.
    write_vault_file(
        vault_tmp.path(),
        ".obsidian/daily-notes.json",
        r#"{"folder":"DailyOutside","format":"YYYY-MM-DD"}"#,
    );
    write_vault_file(
        vault_tmp.path(),
        ".github/jekyll-obsidian.yml",
        "website:\n  source: ../escape\n  theme: kb\n",
    );

    let prof = ResolvedVaultProfile::from_vault_root_with_cache_override(
        vault_tmp.path(),
        Some(cache_tmp.path()),
    )
    .unwrap();
    sync_vault(&prof, SyncOptions::default()).unwrap();

    // Combining-mark words must NOT trigger false-positive autolink proposals for `i` or `e`.
    let (_, alpha_props) = preview_autolinks(&prof, Some("docs/Alpha.md"), false).unwrap();
    assert!(
        alpha_props.is_empty(),
        "combining marks must keep word boundaries intact: {alpha_props:?}"
    );

    let (_, doc_rep) = run_doctor(&prof, false).unwrap();
    assert!(
        doc_rep
            .profile_issues
            .iter()
            .any(|i| i.code == "publish_source_invalid"),
        "expected publish_source_invalid diagnostic: {:?}",
        doc_rep.profile_issues
    );
    assert!(
        doc_rep
            .profile_issues
            .iter()
            .any(|i| i.code == "daily_notes_folder_outside_write_roots"),
        "expected daily_notes_folder_outside_write_roots warning: {:?}",
        doc_rep.profile_issues
    );

    // 4. Editing only a heading in `Alpha.md` must NOT trigger a full lexicon rebuild!
    write_vault_file(
        vault_tmp.path(),
        "docs/Alpha.md",
        "---\ndescription: Alpha concept.\n---\n# Renamed Heading\n\nMentions İSTANBUL and e\u{0301}clair.\n",
    );
    let heading_sync = sync_paths(&prof, &["docs/Alpha.md".to_string()]).unwrap();
    assert!(
        !heading_sync.reindexed_lexicon,
        "heading-only edit must not rebuild lexicon"
    );

    // 5. Focused DisplayGraph whose entire neighborhood fits in budget must NOT report `partial: true`.
    let (_, graph_opt) = query_display_graph(
        &prof,
        Some("docs/Alpha.md"),
        GraphBudgetLimits {
            max_nodes: 32,
            max_edges: 64,
            max_bytes: 16_384,
        },
        false,
    )
    .unwrap();
    let graph = graph_opt.expect("focused graph should exist");
    assert!(
        !graph.partial,
        "complete focused graph should not be partial"
    );
    assert_eq!(graph.status, "complete");
}

#[test]
fn cnx_toml_manifest_decoupled_publish_corpus_only_frontmatter_and_plain_categories() {
    let vault_tmp = TempDir::new().unwrap();
    let cache_tmp = TempDir::new().unwrap();

    // 1. `.cnx.toml` manifest with private visibility + decoupled `.github/jekyll-obsidian.yml` (`website.cognexus: false`)
    write_vault_file(
        vault_tmp.path(),
        ".cnx.toml",
        "schema_version = 1\nvisibility = \"private\"\nindex_roots = [\"notes\"]\nwrite_roots = [\"notes\"]\ncorpus_only_globs = [\"notes/stream/*\"]\n",
    );
    write_vault_file(
        vault_tmp.path(),
        ".github/jekyll-obsidian.yml",
        "website:\n  cognexus: false\n  source: site\n  theme: docs\n",
    );

    write_vault_file(
        vault_tmp.path(),
        "notes/Core Concept.md",
        "---\ndescription: Foundational primitive.\n---\nCore body.\n",
    );
    write_vault_file(
        vault_tmp.path(),
        "notes/Linked Member.md",
        "---\ncategories:\n  - \"[[Core Concept]]\"\n---\nLinked member body.\n",
    );
    write_vault_file(
        vault_tmp.path(),
        "notes/Plain Member.md",
        "---\ncategories:\n  - Core Concept\n  - C++\n  - C#\n---\nPlain member body.\n",
    );
    write_vault_file(
        vault_tmp.path(),
        "notes/Frontmatter Stream.md",
        "---\ncorpus_only: true\n---\nMentions Core Concept in unlinked stream prose.\n",
    );
    write_vault_file(
        vault_tmp.path(),
        "notes/stream/Direct.md",
        "Direct child matched by FNM_PATHNAME single-star `notes/stream/*`.\n",
    );
    write_vault_file(
        vault_tmp.path(),
        "notes/stream/nested/ConceptInSubdir.md",
        "Nested child NOT matched by single-star `notes/stream/*`.\n",
    );

    let sub_cwd = vault_tmp.path().join("notes");
    let discovered = ResolvedVaultProfile::discover_with_env(None, None, &sub_cwd, None).unwrap();
    assert_eq!(discovered.manifest_rel_path.as_deref(), Some(".cnx.toml"));

    let profile = ResolvedVaultProfile::from_vault_root_with_cache_override(
        vault_tmp.path(),
        Some(cache_tmp.path()),
    )
    .unwrap();
    assert!(profile.is_corpus_only("notes/stream/Direct.md"));
    assert!(
        !profile.is_corpus_only("notes/stream/nested/ConceptInSubdir.md"),
        "single `*` must respect path separators like Ruby FNM_PATHNAME"
    );

    let first_sync = sync_vault(&profile, SyncOptions::default()).unwrap();
    assert_eq!(first_sync.added_notes, 6);

    // Unchanged `corpus_only: true` note must skip re-parsing on second incremental sync!
    let second_sync = sync_vault(&profile, SyncOptions::default()).unwrap();
    assert_eq!(second_sync.updated_notes, 0);
    assert_eq!(second_sync.unchanged_notes, 6);

    // `cnx doctor` succeeds with 0 errors: `website.cognexus: false` decouples publish checks,
    // plain categories are valid without creating unresolved/ambiguous links, and `corpus_only: true` is valid.
    let (_, doc) = run_doctor(&profile, false).unwrap();
    assert!(doc.healthy, "expected healthy doctor report, got: {doc:?}");
    assert_eq!(doc.error_count, 0);

    // Plain category `Core Concept` merges into `Core Concept.md`'s category_members without inflating inbound_degree!
    let (_, core_out) = get_term(&profile, "Core Concept", false, false, 20).unwrap();
    let GetOutcome::Concept { card: core_card } = core_out else {
        panic!("expected Core Concept card");
    };
    assert_eq!(
        core_card.inbound_degree, 1,
        "plain categories must not inflate explicit graph degree"
    );
    assert_eq!(
        core_card.category_members,
        vec![
            "notes/Linked Member.md".to_string(),
            "notes/Plain Member.md".to_string()
        ]
    );

    // `Frontmatter Stream.md` has `corpus_only: true` from frontmatter
    let (_, stream_out) = get_term(&profile, "Frontmatter Stream", false, false, 20).unwrap();
    let GetOutcome::Concept { card: stream_card } = stream_out else {
        panic!("expected Frontmatter Stream card");
    };
    assert!(stream_card.is_corpus_only);

    // Category search works for both concept-backed plain categories and standalone plain categories (`C++`, `C#`)!
    let (_, cpp_search) = search_vault(&profile, "Plain", Some("C++"), false, 10, false).unwrap();
    assert_eq!(
        cpp_search
            .concept_hits
            .iter()
            .map(|h| h.id.as_str())
            .collect::<Vec<_>>(),
        vec!["notes/Plain Member.md"]
    );
    let (_, csharp_search) = search_vault(&profile, "Plain", Some("C#"), false, 10, false).unwrap();
    assert_eq!(
        csharp_search
            .concept_hits
            .iter()
            .map(|h| h.id.as_str())
            .collect::<Vec<_>>(),
        vec!["notes/Plain Member.md"]
    );

    // Non-boolean `corpus_only: "yes"` and malformed `categories: ["[[Broken"]` report frontmatter errors in `cnx doctor`
    write_vault_file(
        vault_tmp.path(),
        "notes/BadFrontmatter.md",
        "---\ncorpus_only: \"yes\"\ncategories:\n  - \"[[Broken\"\n---\nBad.\n",
    );
    let (_, bad_doc) = run_doctor(&profile, true).unwrap();
    assert!(!bad_doc.healthy);
    assert!(
        bad_doc
            .frontmatter_issues
            .iter()
            .any(|i| i.code == "invalid_corpus_only")
    );
    assert!(
        bad_doc
            .frontmatter_issues
            .iter()
            .any(|i| i.code == "invalid_category_wikilink")
    );

    // Symlinked `.cnx.toml` must be rejected!
    #[cfg(unix)]
    {
        let sym_vault = TempDir::new().unwrap();
        let target_cfg = vault_tmp.path().join(".cnx.toml");
        std::os::unix::fs::symlink(&target_cfg, sym_vault.path().join(".cnx.toml")).unwrap();
        let err = ResolvedVaultProfile::from_vault_root(sym_vault.path()).unwrap_err();
        assert!(
            matches!(err, ProfileError::InvalidManifestFile { .. }),
            "expected symlinked manifest rejection, got: {err:?}"
        );
    }
}
