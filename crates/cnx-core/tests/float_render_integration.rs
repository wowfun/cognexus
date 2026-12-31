use cnx_core::profile::{ResolvedVaultProfile, VAULT_CONFIG_REL_PATH};
use cnx_core::query::query_switcher_preview;
use cnx_core::render_html::{
    FloatGetOutcome, default_landing_concept_id, query_float_card, query_float_preview,
};
use cnx_core::store::acquire_sync_lock;
use cnx_core::sync::{SyncOptions, sync_vault};
use cnx_core::write_tx::{NoteChange, WriteError, WriteGateFlags, change_note};
use std::fs;
use std::path::Path;
use std::time::Instant;
use tempfile::TempDir;

fn write_vault_file(root: &Path, rel: &str, content: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(full, content.as_bytes()).unwrap();
}

fn setup_float_vault() -> (TempDir, TempDir, ResolvedVaultProfile) {
    let vault_tmp = TempDir::new().unwrap();
    let cache_tmp = TempDir::new().unwrap();
    write_vault_file(
        vault_tmp.path(),
        VAULT_CONFIG_REL_PATH,
        "schema_version = 1\nvisibility = \"private\"\nindex_roots = [\"docs\"]\nwrite_roots = [\"docs\"]\n",
    );
    let prof = ResolvedVaultProfile::from_vault_root_with_cache_override(
        vault_tmp.path(),
        Some(cache_tmp.path()),
    )
    .unwrap();
    (vault_tmp, cache_tmp, prof)
}

#[test]
fn changing_an_indexed_note_preserves_bytes_and_never_overwrites() {
    let (vault, _cache, mut profile) = setup_float_vault();
    let body = "---\naliases: [Original]\n---\nBody.\n";
    write_vault_file(vault.path(), "docs/A.md", body);
    write_vault_file(vault.path(), "docs/B.md", "Other");
    write_vault_file(vault.path(), ".trash/New.md", "Old deletion");
    fs::create_dir(vault.path().join("docs/Archive")).unwrap();
    sync_vault(&profile, SyncOptions::default()).unwrap();
    let list = || {
        cnx_core::query::query_switcher_notes(&profile, false, None)
            .unwrap()
            .1
            .unwrap()
            .notes
    };
    let hash = list()
        .into_iter()
        .find(|n| n.id == "docs/A.md")
        .unwrap()
        .file_blake3;
    let gates = WriteGateFlags::default();
    let change = |id, action| change_note(&profile, id, &hash, &action, &gates);
    for name in ["B.md", "b", "../escape", "", "dir/name", "bad\\note"] {
        assert!(change("docs/A.md", NoteChange::Rename { name: name.into() }).is_err());
    }
    for folder in [
        "",
        "docs/../other",
        "docs/missing",
        "docs/.obsidian",
        "docs",
    ] {
        assert!(
            change(
                "docs/A.md",
                NoteChange::Move {
                    folder: folder.into()
                }
            )
            .is_err()
        );
    }
    assert!(change("docs/B.md", NoteChange::Delete).is_err());
    assert_eq!(
        fs::read_to_string(vault.path().join("docs/B.md")).unwrap(),
        "Other"
    );
    let renamed = change("docs/A.md", NoteChange::Rename { name: "New".into() }).unwrap();
    assert_eq!(renamed.rel_path, "docs/New.md");
    assert!(!renamed.written_index_pending);
    let moved = change(
        &renamed.rel_path,
        NoteChange::Move {
            folder: "docs/Archive".into(),
        },
    )
    .unwrap();
    assert_eq!(moved.rel_path, "docs/Archive/New.md");
    assert_eq!(
        list()
            .iter()
            .filter(|n| n.file_blake3 == hash)
            .map(|n| &n.id)
            .collect::<Vec<_>>(),
        vec![&moved.rel_path]
    );
    let deleted = change(&moved.rel_path, NoteChange::Delete).unwrap();
    assert!(deleted.rel_path.starts_with(".trash/New-"));
    assert_eq!(
        fs::read_to_string(vault.path().join(&deleted.rel_path)).unwrap(),
        body
    );
    assert_eq!(
        fs::read_to_string(vault.path().join(".trash/New.md")).unwrap(),
        "Old deletion"
    );
    assert_eq!(list().len(), 1);

    let remaining = list().pop().unwrap();
    profile.visibility = cnx_core::profile::VaultVisibility::Public;
    assert!(matches!(
        change_note(
            &profile,
            &remaining.id,
            &remaining.file_blake3,
            &NoteChange::Delete,
            &gates
        ),
        Err(WriteError::PublicVaultWriteRefused { .. })
    ));
    write_vault_file(vault.path(), "docs/B.md", "External edit");
    let confirmed = WriteGateFlags {
        allow_public_write: true,
        ..Default::default()
    };
    assert!(matches!(
        change_note(
            &profile,
            &remaining.id,
            &remaining.file_blake3,
            &NoteChange::Delete,
            &confirmed
        ),
        Err(WriteError::StaleSourceConflict { .. })
    ));
    assert_eq!(
        fs::read_to_string(vault.path().join("docs/B.md")).unwrap(),
        "External edit"
    );
}

#[test]
fn switcher_preview_preserves_yaml_source_without_duplicating_the_description() {
    let (vault, _cache, profile) = setup_float_vault();
    let yaml = "---\r\ncustom:\r\n  key: 值 # comment\r\ndescription: Test\r\ncategories: ['[[Notes]]']\r\n...";
    write_vault_file(
        vault.path(),
        "docs/A.md",
        &format!("\u{feff}{yaml}\r\nBody.\r\n"),
    );
    write_vault_file(vault.path(), "docs/B.md", "Plain text.\n");
    write_vault_file(
        vault.path(),
        "docs/C.md",
        "---\ntags: [open]\nNo end fence.",
    );
    write_vault_file(vault.path(), "docs/D.md", "---\naliases: [Other]\n---");
    write_vault_file(vault.path(), "docs/Unindexed.txt", "---\nkey: private\n---");
    sync_vault(&profile, SyncOptions::default()).unwrap();
    let preview = query_switcher_preview(&profile, "docs/A.md").unwrap();
    assert_eq!(preview.frontmatter.as_deref(), Some(yaml));
    assert_eq!(preview.properties[0].name, "custom");
    assert!(preview.properties[0].values[0].text.contains("key: 值"));
    assert_eq!(preview.properties[1].values[0].text, "Test");
    assert_eq!(
        preview.properties[2].values[0].target.as_deref(),
        Some("Notes")
    );
    assert_eq!(preview.excerpt, "Body.");
    let plain = query_switcher_preview(&profile, "docs/B.md").unwrap();
    assert!(plain.frontmatter.is_none());
    assert_eq!(plain.excerpt, "Plain text.");
    let only = query_switcher_preview(&profile, "docs/D.md").unwrap();
    assert_eq!(
        only.frontmatter.as_deref(),
        Some("---\naliases: [Other]\n---")
    );
    assert!(only.excerpt.is_empty());
    for target in ["docs/C.md", "docs/Unindexed.txt", "docs/../docs/A.md"] {
        assert!(
            query_switcher_preview(&profile, target)
                .unwrap()
                .frontmatter
                .is_none()
        );
    }
    write_vault_file(
        vault.path(),
        "docs/A.md",
        "---\nkey: modified\n---\nUpdated.",
    );
    let stale = query_switcher_preview(&profile, "docs/A.md").unwrap();
    assert!(stale.frontmatter.is_none());
    assert_eq!(stale.excerpt, "Test\nBody.");
}

#[test]
fn switcher_preview_only_returns_complete_headers_in_the_read_prefix() {
    let (vault, _cache, profile) = setup_float_vault();
    let header = "---\nkey: value\n---";
    write_vault_file(
        vault.path(),
        "docs/Large.md",
        &format!("{header}\n{}", "文".repeat(24_000)),
    );
    // A longer delimiter-like line must not be mistaken for a fence at the cut.
    let prefix = "---\ndescription: Example\n# ";
    let comment = "x".repeat(64 * 1024 - prefix.len() - "\n---".len());
    write_vault_file(
        vault.path(),
        "docs/Oversize.md",
        &format!("{prefix}{comment}\n---key: value\n---\nBody."),
    );
    sync_vault(&profile, SyncOptions::default()).unwrap();
    let large = query_switcher_preview(&profile, "docs/Large.md").unwrap();
    assert_eq!(large.frontmatter.as_deref(), Some(header));
    let oversize = query_switcher_preview(&profile, "docs/Oversize.md").unwrap();
    assert!(oversize.frontmatter.is_none());
    assert_eq!(oversize.excerpt, "Example\nBody.");
}

#[cfg(unix)]
#[test]
fn switcher_preview_rejects_an_indexed_file_redirected_outside_the_vault() {
    let (vault, _cache, profile) = setup_float_vault();
    let external = TempDir::new().unwrap();
    let note = vault.path().join("docs/Test.md");
    let moved = external.path().join("Moved.md");
    write_vault_file(vault.path(), "docs/Test.md", "---\nkey: value\n---\nBody.");
    sync_vault(&profile, SyncOptions::default()).unwrap();
    // Moving the file keeps both its length and its mtime unchanged.
    fs::rename(&note, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &note).unwrap();
    let preview = query_switcher_preview(&profile, "docs/Test.md").unwrap();
    assert!(preview.frontmatter.is_none());
    assert_eq!(preview.excerpt, "Body.");
}

#[test]
fn float_card_rejects_all_seven_link_spoofing_vectors_and_renders_real_wikilinks() {
    let (vault_tmp, _cache_tmp, prof) = setup_float_vault();
    write_vault_file(
        vault_tmp.path(),
        "docs/Core Concept.md",
        "---\ndescription: Foundational cognitive primitive.\n---\nCore body.\n",
    );
    write_vault_file(
        vault_tmp.path(),
        "docs/Auto Link.md",
        "---\naliases:\n  - Virtual Link\ndescription: Deterministic linker.\n---\nAutolink body.\n",
    );
    write_vault_file(
        vault_tmp.path(),
        "docs/Hostile.md",
        "---\ndescription: Adversarial note.\n---\n\
Real [[Core Concept]] link and unlinked Virtual Link mention.\n\n\
1. [backslash](cnx\\-internal://t1/0) and [bs2](cnx\\-tok:0)\n\
2. [literal](cnx-tok:0)\n\
3. [dec_colon](cnx-tok&#58;0)\n\
4. [hex_colon](cnx-tok&#x3a;0)\n\
5. [dec_dash](cnx&#45;tok:0)\n\
6. [ref_spoof][spoof_ref]\n\
7. [plus_zero](cnx-tok:+0) and [lead_zero](cnx-tok:00)\n\n\
[spoof_ref]: cnx-tok:0\n",
    );

    sync_vault(&prof, SyncOptions::default()).unwrap();

    let (_, outcome) = query_float_card(&prof, "Hostile", true, false, 10).unwrap();
    let FloatGetOutcome::Concept { bundle } = outcome else {
        panic!("expected Concept outcome, got {outcome:?}");
    };

    assert_eq!(
        bundle.rendered_html.matches("<a ").count(),
        2,
        "only the real wikilink and virtual autolink may emit <a> elements: {}",
        bundle.rendered_html
    );
    assert!(!bundle.rendered_html.contains("cnx-tok"));
    assert!(bundle.catalog.contains_key("docs/Core Concept.md"));
    assert!(bundle.catalog.contains_key("docs/Auto Link.md"));
}

#[test]
fn float_preview_is_nonblocking_under_held_sync_lock_and_recovers_from_deleted_note() {
    let (vault_tmp, _cache_tmp, prof) = setup_float_vault();
    write_vault_file(
        vault_tmp.path(),
        "docs/Target.md",
        "---\ndescription: Target concept.\n---\nInitial body.\n",
    );
    write_vault_file(
        vault_tmp.path(),
        "docs/Peer.md",
        "---\ndescription: Peer concept.\n---\nLinks [[Target]].\n",
    );
    sync_vault(&prof, SyncOptions::default()).unwrap();

    // Mutate `Target.md` on disk so `is_note_stale_in_tx` becomes true, then hold `refresh.lock`
    // while calling `query_float_preview` — must return immediately without blocking for 15s!
    write_vault_file(
        vault_tmp.path(),
        "docs/Target.md",
        "---\ndescription: Target concept.\n---\nUpdated body while lock is held with more bytes.\n",
    );
    {
        let _held_lock = acquire_sync_lock(&prof).unwrap();
        let t0 = Instant::now();
        let (_, preview_opt) = query_float_preview(&prof, "Target", true).unwrap();
        let elapsed = t0.elapsed();
        assert!(
            elapsed.as_millis() < 1_000,
            "query_float_preview blocked on held sync lock for {elapsed:?}"
        );
        let preview = preview_opt.expect("preview should render cleanly from existing snapshot");
        assert!(
            preview
                .rendered_html
                .contains("Updated body while lock is held")
        );
    }

    // Delete `Target.md` externally on disk while its row is still in SQLite:
    // `is_note_stale_in_tx` detects deletion and cleans up instead of failing with `StoreError::Io`.
    fs::remove_file(vault_tmp.path().join("docs/Target.md")).unwrap();

    let (_, deleted_preview) = query_float_preview(&prof, "Target", true).unwrap();
    assert!(deleted_preview.is_none());

    let (_, deleted_card) = query_float_card(&prof, "Target", true, false, 10).unwrap();
    assert!(matches!(
        deleted_card,
        FloatGetOutcome::ConcordanceFallback { .. }
    ));
}

#[test]
fn float_local_graph_caps_over_400_neighbors_and_blank_query_selects_highest_indegree_landing() {
    let (vault_tmp, _cache_tmp, prof) = setup_float_vault();
    write_vault_file(
        vault_tmp.path(),
        "docs/Hub.md",
        "---\ndescription: Central hub.\n---\nCentral hub body.\n",
    );
    for i in 0..420 {
        write_vault_file(
            vault_tmp.path(),
            &format!("docs/Leaf{i:03}.md"),
            "Links to [[Hub]].\n",
        );
    }
    sync_vault(&prof, SyncOptions::default()).unwrap();

    let (_, landing) = default_landing_concept_id(&prof).unwrap();
    assert_eq!(landing.as_deref(), Some("docs/Hub.md"));

    // Blank query resolves landing concept inside the same snapshot and bounds local_graph <= 32 nodes / 64 edges
    let (_, outcome) = query_float_card(&prof, "", false, false, 10).unwrap();
    let FloatGetOutcome::Concept { bundle } = outcome else {
        panic!("expected landing Concept outcome");
    };
    assert_eq!(bundle.card.id, "docs/Hub.md");
    assert_eq!(bundle.card.inbound_degree, 420);
    let lg = bundle.local_graph.expect("expected bounded local_graph");
    assert!(lg.nodes.len() <= 32);
    assert!(lg.edges.len() <= 64);
}

#[test]
fn float_render_handles_contended_offset_shift_code_block_carets_and_ofm_comments() {
    let (vault_tmp, _cache_tmp, prof) = setup_float_vault();
    write_vault_file(
        vault_tmp.path(),
        "docs/Target.md",
        "---\ndescription: Target concept.\n---\nTarget body.\n",
    );
    write_vault_file(
        vault_tmp.path(),
        "docs/Caller.md",
        "---\ndescription: Caller note.\n---\nSee [[Target]] here. ^keep-anchor\n\n%%hidden comment%%\n\n```regex\n^literal-caret-token\n```\n",
    );
    sync_vault(&prof, SyncOptions::default()).unwrap();

    // First verify normal rendering: block ID stripped from prose, preserved in fenced code, comment stripped.
    let (_, initial_out) = query_float_card(&prof, "Caller", false, false, 10).unwrap();
    let FloatGetOutcome::Concept { bundle: initial } = initial_out else {
        panic!("expected Concept outcome");
    };
    assert!(
        initial
            .rendered_html
            .contains("data-note-id=\"docs/Target.md\"")
    );
    assert!(!initial.rendered_html.contains("^keep-anchor"));
    assert!(!initial.rendered_html.contains("hidden comment"));
    assert!(
        initial.rendered_html.contains("^literal-caret-token"),
        "caret token inside fenced code block must remain intact: {}",
        initial.rendered_html
    );

    // Prepend text on disk to shift `[[Target]]` byte offsets while `refresh.lock` is held!
    write_vault_file(
        vault_tmp.path(),
        "docs/Caller.md",
        "---\ndescription: Caller note.\n---\nPrepended prefix shifting offsets by many bytes before [[Target]] link!\n",
    );
    {
        let _held = acquire_sync_lock(&prof).unwrap();
        let (_, preview_opt) = query_float_preview(&prof, "Caller", false).unwrap();
        let preview = preview_opt.expect("expected preview under contended lock");
        assert!(
            preview
                .rendered_html
                .contains("Prepended prefix shifting offsets"),
            "rendered HTML must reflect fresh disk content"
        );
        assert!(
            preview
                .rendered_html
                .contains("data-note-id=\"docs/Target.md\"")
                && !preview.rendered_html.contains("[[Target]]"),
            "fresh rescan on blake3 mismatch must render shifted wikilink cleanly: {}",
            preview.rendered_html
        );
    }
}
