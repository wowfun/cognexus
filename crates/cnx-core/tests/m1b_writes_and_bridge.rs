use cnx_core::obsidian::{
    ObsidianBridgeError, ObsidianBridgeState, ObsidianRunnerOptions,
    classify_obsidian_process_output, exec_obsidian_cli, open_note_in_obsidian,
};
use cnx_core::profile::{ResolvedVaultProfile, VAULT_CONFIG_REL_PATH};
use cnx_core::query::{GetOutcome, get_term, preview_autolinks};
use cnx_core::sync::{SyncOptions, sync_vault};
use cnx_core::write_tx::{
    CaptureInput, NewNoteInput, WriteError, WriteGateFlags, append_capture, apply_autolinks,
    apply_patch_proposals, apply_patch_proposals_with_fault_hook, create_concept_note,
    list_note_folders,
};
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

fn write_file(root: &Path, rel: &str, body: &str) {
    let full = root.join(rel);
    if let Some(p) = full.parent() {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(full, body.as_bytes()).unwrap();
}

fn setup_local_vault(
    visibility: &str,
    write_owner: Option<&str>,
) -> (TempDir, TempDir, ResolvedVaultProfile) {
    let vault_tmp = TempDir::new().unwrap();
    let cache_tmp = TempDir::new().unwrap();
    let owner_line = write_owner
        .map(|o| format!("write_owner = \"{o}\"\n"))
        .unwrap_or_default();
    let cfg = format!(
        "schema_version = 1\nvisibility = \"{visibility}\"\n{owner_line}index_roots = [\"docs\"]\nwrite_roots = [\"docs\"]\ncorpus_only_globs = [\"docs/Inbox.md\"]\n"
    );
    write_file(vault_tmp.path(), VAULT_CONFIG_REL_PATH, &cfg);
    fs::create_dir_all(vault_tmp.path().join("docs")).unwrap();
    let prof = ResolvedVaultProfile::from_vault_root_with_cache_override(
        vault_tmp.path(),
        Some(cache_tmp.path()),
    )
    .unwrap();
    (vault_tmp, cache_tmp, prof)
}

#[test]
fn note_folders_include_empty_directories_and_respect_write_scope_without_an_index() {
    let (vault, _cache, mut profile) = setup_local_vault("private", None);
    for dir in [
        "docs/Daily/2026",
        "docs/.temp",
        "docs/node_modules",
        "outside",
        "target",
    ] {
        fs::create_dir_all(vault.path().join(dir)).unwrap();
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(vault.path(), vault.path().join("docs/loop")).unwrap();
    assert_eq!(profile.default_note_folder(), "docs");
    assert_eq!(
        list_note_folders(&profile).unwrap(),
        ["docs", "docs/Daily", "docs/Daily/2026"]
    );
    fs::remove_dir(vault.path().join("docs/Daily/2026")).unwrap();
    profile.write_roots = vec!["docs/Daily".into()];
    assert_eq!(list_note_folders(&profile).unwrap(), ["docs/Daily"]);
    profile.write_roots.push(String::new());
    assert_eq!(profile.default_note_folder(), "");
    assert_eq!(
        list_note_folders(&profile).unwrap(),
        ["", "docs", "docs/Daily", "outside"]
    );
}

#[test]
fn owning_os_and_public_vault_write_gates_enforced() {
    // 1. Public vault refuses writes without `allow_public_write`
    let (_v_pub, _c_pub, prof_pub) = setup_local_vault("public", None);
    let pub_err = create_concept_note(
        &prof_pub,
        &NewNoteInput {
            title_or_path: "ConceptA".to_string(),
            aliases: vec!["AliasA".to_string()],
            description: Some("Public concept.".to_string()),
            categories: vec!["Core".to_string()],
            body: Some("Body.".to_string()),
            gates: WriteGateFlags::default(),
        },
    )
    .unwrap_err();
    assert!(matches!(
        pub_err,
        WriteError::PublicVaultWriteRefused { .. }
    ));

    // Passing `allow_public_write = true` permits the write even when `write_owner` is omitted (`None`)
    let ok_pub = create_concept_note(
        &prof_pub,
        &NewNoteInput {
            title_or_path: "ConceptA".to_string(),
            aliases: vec!["AliasA".to_string()],
            description: Some("Public concept.".to_string()),
            categories: vec!["Core".to_string()],
            body: Some("Body.".to_string()),
            gates: WriteGateFlags {
                allow_public_write: true,
                ..WriteGateFlags::default()
            },
        },
    )
    .unwrap();
    assert_eq!(ok_pub.rel_path, "docs/ConceptA.md");
    assert!(!ok_pub.written_index_pending);

    // 2. Explicit foreign OS (`write_owner` opposite to current host) refuses `new`, `cap`, and `link --apply`
    let foreign_owner = if cfg!(windows) { "linux" } else { "windows" };
    let (_v_win, _c_win, prof_win) = setup_local_vault("private", Some(foreign_owner));
    let foreign_new = create_concept_note(
        &prof_win,
        &NewNoteInput {
            title_or_path: "Blocked".to_string(),
            aliases: Vec::new(),
            description: None,
            categories: Vec::new(),
            body: None,
            gates: WriteGateFlags::default(),
        },
    )
    .unwrap_err();
    assert!(matches!(
        foreign_new,
        WriteError::NonOwningOsReadonly { .. }
    ));

    let foreign_cap = append_capture(
        &prof_win,
        &CaptureInput {
            text: "Blocked capture".to_string(),
            target_file: None,
            gates: WriteGateFlags::default(),
        },
    )
    .unwrap_err();
    assert!(matches!(
        foreign_cap,
        WriteError::NonOwningOsReadonly { .. }
    ));

    // `allow_foreign_fs_write = true` enables `append_capture` with post-append tail verification
    let forced_cap = append_capture(
        &prof_win,
        &CaptureInput {
            text: "Allowed foreign capture".to_string(),
            target_file: None,
            gates: WriteGateFlags {
                allow_foreign_fs_write: true,
                ..WriteGateFlags::default()
            },
        },
    )
    .unwrap();
    assert!(
        forced_cap.rel_path.starts_with("docs/Daily/") && forced_cap.rel_path.ends_with(".md"),
        "expected default daily note path under write_roots, got {}",
        forced_cap.rel_path
    );
    assert!(forced_cap.appended_line.contains("Allowed foreign capture"));
    let created_daily = fs::read_to_string(prof_win.vault_root.join(&forced_cap.rel_path)).unwrap();
    assert!(created_daily.contains("tags:\n  - Daily\n---"));
}

#[test]
fn stale_preview_conflict_idempotent_apply_and_written_index_pending_recovery() {
    let (vault_tmp, _cache_tmp, prof) = setup_local_vault("private", None);

    // 1. Create concept with simulated index refresh failure -> `written_index_pending = true`,
    //    then run `sync_vault` to repair index without rewriting file!
    let created = create_concept_note(
        &prof,
        &NewNoteInput {
            title_or_path: "Epistemic Horizon".to_string(),
            aliases: vec!["认知视界".to_string()],
            description: Some("Boundary of currently articulated knowledge.".to_string()),
            categories: vec!["Core Concept".to_string()],
            body: Some("Core explanation.".to_string()),
            gates: WriteGateFlags {
                simulate_index_refresh_failure: true,
                ..WriteGateFlags::default()
            },
        },
    )
    .unwrap();
    assert!(created.written_index_pending);
    let mtime_before_sync = fs::metadata(vault_tmp.path().join("docs/Epistemic Horizon.md"))
        .unwrap()
        .modified()
        .unwrap();

    sync_vault(&prof, SyncOptions::default()).unwrap();
    let mtime_after_sync = fs::metadata(vault_tmp.path().join("docs/Epistemic Horizon.md"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(mtime_before_sync, mtime_after_sync);

    // 2. Append two non-blocking clippings mentioning `Epistemic Horizon` and `认知视界` into today's daily note
    let cap1 = append_capture(
        &prof,
        &CaptureInput {
            text: "First clipping mentioning Epistemic Horizon in notes.".to_string(),
            target_file: None,
            gates: WriteGateFlags::default(),
        },
    )
    .unwrap();
    let cap2 = append_capture(
        &prof,
        &CaptureInput {
            text: "Second clipping repeating 认知视界 in same file.".to_string(),
            target_file: None,
            gates: WriteGateFlags::default(),
        },
    )
    .unwrap();
    assert_eq!(cap1.rel_path, cap2.rel_path);
    let daily_rel = cap1.rel_path;

    // `preview_autolinks` automatically drains `dirty_paths.log` on read!
    let (_, proposals) = preview_autolinks(&prof, Some(&daily_rel), false).unwrap();
    assert_eq!(proposals.len(), 1);

    // 3. Mutate the daily note on disk before applying `proposals` -> must fail with `StaleSourceConflict`!
    let original_daily = fs::read_to_string(vault_tmp.path().join(&daily_rel)).unwrap();
    assert_eq!(
        original_daily.matches("tags:\n  - Daily").count(),
        1,
        "daily note template must only be emitted once on creation"
    );
    write_file(
        vault_tmp.path(),
        &daily_rel,
        &format!("{original_daily}\n- Concurrent edit in Obsidian.\n"),
    );
    let conflict =
        apply_patch_proposals(&prof, &proposals, &WriteGateFlags::default()).unwrap_err();
    assert!(matches!(conflict, WriteError::StaleSourceConflict { .. }));

    // 4. Apply fresh autolinks -> 1st run applies 1 replacement cleanly with zero cache plaintext copies;
    //    2nd consecutive run applies 0 replacements (100% idempotent)!
    let first_apply =
        apply_autolinks(&prof, Some(&daily_rel), None, &WriteGateFlags::default()).unwrap();
    assert_eq!(first_apply.files_modified, 1);
    assert_eq!(first_apply.total_replacements, 1);
    assert!(
        !prof.cache_dir.join("journal").exists(),
        "atomic writes must never copy note plaintext into cache_dir/journal"
    );

    let second_apply =
        apply_autolinks(&prof, Some(&daily_rel), None, &WriteGateFlags::default()).unwrap();
    assert_eq!(second_apply.files_modified, 0);
    assert_eq!(second_apply.total_replacements, 0);

    // Both mentions (1 explicit + 1 implicit) remain visible on the concept card!
    let (_, outcome) = get_term(&prof, "Epistemic Horizon", false, false, 20).unwrap();
    match outcome {
        GetOutcome::Concept { card } => {
            assert_eq!(card.mention_counts.explicit_body, 1);
            assert_eq!(card.mention_counts.implicit_mention, 1);
        }
        other => panic!("expected Concept, got {other:?}"),
    }
}

#[test]
fn expect_blake3_cas_partial_apply_reindexing_symlink_escape_and_nfd_writes() {
    let (vault_tmp, _cache_tmp, prof) = setup_local_vault("private", None);
    write_file(vault_tmp.path(), "docs/Alpha.md", "Alpha concept.\n");
    write_file(
        vault_tmp.path(),
        "docs/Note1.md",
        "Original Note1 mentioning Alpha.\n",
    );
    write_file(
        vault_tmp.path(),
        "docs/Note2.md",
        "Original Note2 mentioning Alpha.\n",
    );
    sync_vault(&prof, SyncOptions::default()).unwrap();

    let stale_hash = blake3::hash(b"Original Note1 mentioning Alpha.\n")
        .to_hex()
        .to_string();

    // 1. H3: Externally edit `Note1.md` shifting byte offsets BEFORE `Alpha`, WITHOUT running `cnx sync`.
    let edited_note1 =
        "Prepended external editor paragraph!\n\nEdited Note1 mentioning Alpha safely.\n";
    write_file(vault_tmp.path(), "docs/Note1.md", edited_note1);
    let fresh_hash = blake3::hash(edited_note1.as_bytes()).to_hex().to_string();

    // Passing stale blake3 MUST fail with `StaleSourceConflict`
    let stale_err = apply_autolinks(
        &prof,
        Some("docs/Note1.md"),
        Some(&stale_hash),
        &WriteGateFlags::default(),
    )
    .unwrap_err();
    assert!(matches!(stale_err, WriteError::StaleSourceConflict { .. }));

    // Passing fresh on-disk blake3 MUST re-sync targeted byte offsets FIRST and apply cleanly without slice corruption!
    let fresh_ok = apply_autolinks(
        &prof,
        Some("docs/Note1.md"),
        Some(&fresh_hash),
        &WriteGateFlags::default(),
    )
    .unwrap();
    assert_eq!(fresh_ok.files_modified, 1);
    assert_eq!(
        fs::read_to_string(vault_tmp.path().join("docs/Note1.md")).unwrap(),
        "Prepended external editor paragraph!\n\nEdited Note1 mentioning [[Alpha]] safely.\n"
    );

    // 2. Partial multi-file apply re-indexes already-modified files before returning `WriteError::PartialApply`
    write_file(
        vault_tmp.path(),
        "docs/BatchA.md",
        "BatchA mentions Alpha here.\n",
    );
    write_file(
        vault_tmp.path(),
        "docs/BatchB.md",
        "BatchB mentions Alpha here.\n",
    );
    sync_vault(&prof, SyncOptions::default()).unwrap();
    let (_, batch_props) = preview_autolinks(&prof, None, false).unwrap();
    let batch_ab: Vec<_> = batch_props
        .into_iter()
        .filter(|p| p.source_rel_path.starts_with("docs/Batch"))
        .collect();
    assert_eq!(batch_ab.len(), 2);

    // Also place a backdated orphaned `.tmp` file in `docs/` to verify automatic stale temp sweep
    let stale_tmp = vault_tmp.path().join("docs/.BatchA.md.cnx-stale.tmp");
    fs::write(&stale_tmp, b"orphaned").unwrap();
    let old_time = SystemTime::now() - Duration::from_secs(120);
    fs::File::options()
        .write(true)
        .open(&stale_tmp)
        .unwrap()
        .set_modified(old_time)
        .unwrap();

    let partial_err = apply_patch_proposals_with_fault_hook(
        &prof,
        &batch_ab,
        &WriteGateFlags::default(),
        Some(&|rel| {
            if rel == "docs/BatchB.md" {
                Err(std::io::Error::other("injected disk full on BatchB"))
            } else {
                Ok(())
            }
        }),
    )
    .unwrap_err();
    assert!(matches!(
        partial_err,
        WriteError::PartialApply {
            ref failed_rel_path,
            ref applied_files,
            ..
        } if failed_rel_path == "docs/BatchB.md" && applied_files.len() == 1
    ));
    // `BatchA.md` was already mutated on disk AND must already be re-indexed in SQLite (0 remaining proposals for BatchA)!
    let (_, remaining_a) = preview_autolinks(&prof, Some("docs/BatchA.md"), false).unwrap();
    assert!(remaining_a.is_empty());

    // Orphaned `.cnx-*.tmp` sweep runs during `sync_vault` directory walk (rather than adding I/O to every write)
    sync_vault(&prof, SyncOptions::default()).unwrap();
    assert!(!stale_tmp.exists(), "stale .cnx-*.tmp file must be swept");

    // 3. `cnx new` catches UNINDEXED on-disk duplicate basenames (syncs before collision check),
    //    rejects illegal filename characters, and blocks Windows reserved device names (`CON`, `COM1.md`)!
    write_file(
        vault_tmp.path(),
        "docs/sub/NestedTerm.md",
        "Existing nested concept not yet manually synced.\n",
    );

    let dup_err = create_concept_note(
        &prof,
        &NewNoteInput {
            title_or_path: "NestedTerm".to_string(),
            aliases: Vec::new(),
            description: None,
            categories: Vec::new(),
            body: None,
            gates: WriteGateFlags::default(),
        },
    )
    .unwrap_err();
    assert!(matches!(
        dup_err,
        WriteError::AmbiguousConceptCollision { .. }
    ));

    for bad_title in [
        "Bad|Pipe",
        "Bad#Hash",
        "Bad^Caret",
        "Bad[Bracket]",
        "CON",
        "docs/COM1.md",
    ] {
        let bad_err = create_concept_note(
            &prof,
            &NewNoteInput {
                title_or_path: bad_title.to_string(),
                aliases: Vec::new(),
                description: None,
                categories: Vec::new(),
                body: None,
                gates: WriteGateFlags::default(),
            },
        )
        .unwrap_err();
        assert!(matches!(bad_err, WriteError::InvalidInput { .. }));
    }

    // 4. Symlink ancestor escape outside `write_roots` (even when target stays inside `vault_root`)
    #[cfg(unix)]
    {
        fs::create_dir_all(vault_tmp.path().join("outside_archive")).unwrap();
        std::os::unix::fs::symlink(
            vault_tmp.path().join("outside_archive"),
            vault_tmp.path().join("docs/escape_link"),
        )
        .unwrap();

        let escape_err = create_concept_note(
            &prof,
            &NewNoteInput {
                title_or_path: "docs/escape_link/newsubdir/Escaped.md".to_string(),
                aliases: Vec::new(),
                description: None,
                categories: Vec::new(),
                body: None,
                gates: WriteGateFlags::default(),
            },
        )
        .unwrap_err();
        assert!(matches!(escape_err, WriteError::OutsideWriteRoots { .. }));
    }

    // 5. NFD filename on disk (`Cafe\u{301}.md`) preserved & mutated cleanly without ENOENT or NFC duplicate!
    let nfd_rel = "docs/Cafe\u{301}.md";
    write_file(vault_tmp.path(), nfd_rel, "NFD file mentioning Alpha.\n");
    sync_vault(&prof, SyncOptions::default()).unwrap();

    let nfd_apply = apply_autolinks(
        &prof,
        Some("docs/Café.md"),
        None,
        &WriteGateFlags::default(),
    )
    .unwrap();
    assert_eq!(nfd_apply.files_modified, 1);
    assert_eq!(nfd_apply.applied_files[0].rel_path, nfd_rel);
    assert!(
        fs::read_to_string(vault_tmp.path().join(nfd_rel))
            .unwrap()
            .contains("[[Alpha]]")
    );
}

#[cfg(any(unix, windows))]
#[test]
fn obsidian_six_states_vault_first_arg_and_dual_vault_same_filename_isolation() {
    let (v_a, _c_a, prof_a) = setup_local_vault("private", None);
    write_file(v_a.path(), "docs/Shared.md", "Vault A Shared.\n");
    sync_vault(&prof_a, SyncOptions::default()).unwrap();

    // Mock script verifying `vault=<name>` is passed FIRST (`$1` / `%1`) and `open` passes `path=docs/Shared.md`
    let bin_dir = TempDir::new().unwrap();
    #[cfg(unix)]
    let (mock_bin, fail_script, hang_open_script) = {
        use std::os::unix::fs::PermissionsExt;
        let mock = bin_dir.path().join("mock-obsidian");
        let script = r#"#!/usr/bin/env bash
first="$1"
if [[ "$first" == vault=* ]]; then
  shift
fi
mode="$1"
if [ "$mode" = "disabled" ]; then
  printf "Error: Command line interface is disabled in settings\r\n" >&2
  exit 1
elif [ "$mode" = "starting" ]; then
  printf "Starting Obsidian...\r\n"
  exit 0
elif [ "$mode" = "fail" ]; then
  printf "Unknown command\r\n" >&2
  exit 2
elif [ "$mode" = "hang" ]; then
  sleep 5
  exit 0
else
  printf "ok first:%s rest:%s\r\n" "$first" "$*"
  exit 0
fi
"#;
        fs::write(&mock, script.as_bytes()).unwrap();
        fs::set_permissions(&mock, fs::Permissions::from_mode(0o755)).unwrap();

        let fail = bin_dir.path().join("mock-localized-disabled");
        fs::write(
            &fail,
            b"#!/usr/bin/env bash\nprintf '\xE5\x91\xBD\xE4\xBB\xA4\xE8\xA1\x8C\xE6\x9C\xAA\xE5\x90\xAF\xE7\x94\xA8\\n' >&2\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&fail, fs::Permissions::from_mode(0o755)).unwrap();

        let hang = bin_dir.path().join("mock-always-hang");
        fs::write(&hang, b"#!/usr/bin/env bash\nsleep 5\nexit 0\n").unwrap();
        fs::set_permissions(&hang, fs::Permissions::from_mode(0o755)).unwrap();
        (mock, fail, hang)
    };

    #[cfg(windows)]
    let (mock_bin, fail_script, hang_open_script) = {
        let mock = bin_dir.path().join("mock-obsidian.cmd");
        let script = "@echo off\r\n\
set \"FIRST=%~1\"\r\n\
set \"MODE=%~2\"\r\n\
if \"%MODE%\"==\"disabled\" (\r\n\
  echo Error: Command line interface is disabled in settings 1>&2\r\n\
  exit /b 1\r\n\
)\r\n\
if \"%MODE%\"==\"starting\" (\r\n\
  echo Starting Obsidian...\r\n\
  exit /b 0\r\n\
)\r\n\
if \"%MODE%\"==\"fail\" (\r\n\
  echo Unknown command 1>&2\r\n\
  exit /b 2\r\n\
)\r\n\
if \"%MODE%\"==\"hang\" (\r\n\
  ping -n 6 127.0.0.1 >nul\r\n\
  exit /b 0\r\n\
)\r\n\
echo ok first:%FIRST% rest:%MODE% %~3\r\n\
exit /b 0\r\n";
        fs::write(&mock, script.as_bytes()).unwrap();

        let fail = bin_dir.path().join("mock-localized-disabled.cmd");
        fs::write(
            &fail,
            b"@echo off\r\necho localized error 1>&2\r\nexit /b 1\r\n",
        )
        .unwrap();

        let hang = bin_dir.path().join("mock-always-hang.cmd");
        fs::write(
            &hang,
            b"@echo off\r\nping -n 6 127.0.0.1 >nul\r\nexit /b 0\r\n",
        )
        .unwrap();
        (mock, fail, hang)
    };

    let run_opts = ObsidianRunnerOptions {
        binary_override: Some(mock_bin.clone()),
        timeout: Duration::from_millis(5_000),
        allow_uri_fallback: false,
        launch_uri_with_os: false,
        dry_run_uri: false,
    };
    let hang_opts = ObsidianRunnerOptions {
        binary_override: Some(mock_bin),
        timeout: Duration::from_millis(120),
        allow_uri_fallback: false,
        launch_uri_with_os: false,
        dry_run_uri: false,
    };

    let s_ok = exec_obsidian_cli(&prof_a, &["version".to_string()], &run_opts).unwrap();
    assert_eq!(s_ok.state, ObsidianBridgeState::Succeeded);
    assert!(!s_ok.stdout.contains('\r'), "CRLF must be normalized to LF");
    assert!(
        s_ok.stdout.starts_with("ok first:vault="),
        "vault=<name> must be placed FIRST on the Obsidian CLI command line: {}",
        s_ok.stdout
    );

    let open_cli = open_note_in_obsidian(&prof_a, "Shared", &run_opts).unwrap();
    assert_eq!(open_cli.state, ObsidianBridgeState::Succeeded);
    assert!(
        open_cli.stdout.contains("rest:open path=docs/Shared.md"),
        "open must pass path=<vault_rel_path>: {}",
        open_cli.stdout
    );

    let s_dis = exec_obsidian_cli(&prof_a, &["disabled".to_string()], &run_opts).unwrap();
    assert_eq!(s_dis.state, ObsidianBridgeState::CliDisabled);

    let s_start = exec_obsidian_cli(&prof_a, &["starting".to_string()], &run_opts).unwrap();
    assert_eq!(s_start.state, ObsidianBridgeState::Starting);

    let s_fail = exec_obsidian_cli(&prof_a, &["fail".to_string()], &run_opts).unwrap();
    assert_eq!(s_fail.state, ObsidianBridgeState::ExecFailed);

    let s_hang = exec_obsidian_cli(&prof_a, &["hang".to_string()], &hang_opts).unwrap();
    assert_eq!(s_hang.state, ObsidianBridgeState::TimeoutOutcomeUnknown);

    // Localized `ExecFailed` on `open_note_in_obsidian` falls back to URI when `allow_uri_fallback` is true,
    // whereas `TimeoutOutcomeUnknown` NEVER falls back!
    let open_localized_fb = open_note_in_obsidian(
        &prof_a,
        "Shared",
        &ObsidianRunnerOptions {
            binary_override: Some(fail_script),
            timeout: Duration::from_millis(5_000),
            allow_uri_fallback: true,
            launch_uri_with_os: false,
            dry_run_uri: false,
        },
    )
    .unwrap();
    assert_eq!(open_localized_fb.state, ObsidianBridgeState::ExecFailed);
    assert!(open_localized_fb.used_uri_fallback);

    let open_timeout_no_fb = open_note_in_obsidian(
        &prof_a,
        "Shared",
        &ObsidianRunnerOptions {
            binary_override: Some(hang_open_script.clone()),
            timeout: Duration::from_millis(120),
            allow_uri_fallback: true,
            launch_uri_with_os: false,
            dry_run_uri: false,
        },
    )
    .unwrap();
    assert_eq!(
        open_timeout_no_fb.state,
        ObsidianBridgeState::TimeoutOutcomeUnknown
    );
    assert!(!open_timeout_no_fb.used_uri_fallback);

    // `--dry-run-uri` must NEVER spawn `Obsidian.com` (even if binary hangs) and returns the URI immediately.
    let dry_started = std::time::Instant::now();
    let dry_open = open_note_in_obsidian(
        &prof_a,
        "Shared",
        &ObsidianRunnerOptions {
            binary_override: Some(hang_open_script),
            timeout: Duration::from_millis(5_000),
            allow_uri_fallback: true,
            launch_uri_with_os: false,
            dry_run_uri: true,
        },
    )
    .unwrap();
    assert_eq!(dry_open.state, ObsidianBridgeState::Succeeded);
    assert!(dry_open.used_uri_fallback);
    assert!(
        dry_open
            .uri
            .as_deref()
            .is_some_and(|u| u.starts_with("obsidian://open?path="))
    );
    assert!(
        dry_started.elapsed() < Duration::from_millis(500),
        "dry_run_uri must not invoke Obsidian CLI; took {:?}",
        dry_started.elapsed()
    );
}

#[test]
fn cross_platform_obsidian_classification_uri_isolation_and_vault_arg_guard() {
    assert_eq!(
        classify_obsidian_process_output(false, "", "Error: CLI is not enabled"),
        ObsidianBridgeState::CliDisabled
    );
    assert_eq!(
        classify_obsidian_process_output(true, "Starting Obsidian...", ""),
        ObsidianBridgeState::Starting
    );
    assert_eq!(
        classify_obsidian_process_output(true, "1.8.9", ""),
        ObsidianBridgeState::Succeeded
    );
    assert_eq!(
        classify_obsidian_process_output(false, "", "命令行界面未启用"),
        ObsidianBridgeState::ExecFailed
    );

    let (v_a, _c_a, prof_a) = setup_local_vault("private", None);
    let (v_b, _c_b, prof_b) = setup_local_vault("private", None);
    write_file(v_a.path(), "docs/Shared.md", "Vault A Shared.\n");
    write_file(v_b.path(), "docs/Shared.md", "Vault B Shared.\n");
    sync_vault(&prof_a, SyncOptions::default()).unwrap();
    sync_vault(&prof_b, SyncOptions::default()).unwrap();

    let missing_open_opts = ObsidianRunnerOptions {
        binary_override: Some(v_a.path().join("nonexistent-obsidian-bin")),
        timeout: Duration::from_millis(5_000),
        allow_uri_fallback: true,
        launch_uri_with_os: false,
        dry_run_uri: false,
    };
    let open_a = open_note_in_obsidian(&prof_a, "Shared", &missing_open_opts).unwrap();
    let open_b = open_note_in_obsidian(&prof_b, "Shared", &missing_open_opts).unwrap();
    assert_eq!(open_a.state, ObsidianBridgeState::NotInstalled);
    assert!(open_a.used_uri_fallback);
    assert!(open_a.snapshot_meta.is_some());
    assert_ne!(
        open_a.uri, open_b.uri,
        "two vaults with identically named docs/Shared.md must never emit the same open URI"
    );

    let conflict = exec_obsidian_cli(
        &prof_a,
        &["vault=other_vault".to_string()],
        &missing_open_opts,
    );
    assert!(matches!(
        conflict,
        Err(ObsidianBridgeError::ConflictingVaultArg { .. })
    ));

    // Side-effecting `exec_obsidian_cli` calls must reject `allow_uri_fallback: true`
    let non_open_fb = exec_obsidian_cli(&prof_a, &["version".to_string()], &missing_open_opts);
    assert!(matches!(
        non_open_fb,
        Err(ObsidianBridgeError::NonIdempotentUriFallback { .. })
    ));
}

#[test]
fn concordance_counts_and_ranks_all_matching_passages_before_limiting() {
    let (root, _cache, profile) = setup_local_vault("private", None);
    let repeated = "xy needle needle.\n\n".repeat(810);
    write_file(root.path(), "docs/A.md", &repeated);
    write_file(
        root.path(),
        "docs/Z.md",
        &format!("{repeated}xy xy xy xy xy xy xy\n"),
    );
    sync_vault(&profile, SyncOptions::default()).unwrap();
    let query = |term, path, limit| {
        cnx_core::query::search_vault_with_filters(
            &profile, term, None, path, true, limit, false, false,
        )
        .unwrap()
        .1
        .concordance
    };
    let filtered = query("needle", Some("docs/Z.md"), 1);
    assert_eq!(
        (filtered.segment_count, filtered.occurrence_count),
        (810, 1620)
    );
    assert_eq!(filtered.passages[0].source_id, "docs/Z.md");
    assert_eq!(query("needle", None, 0).occurrence_count, 3240);
    let short = query("xy", Some("docs/Z.md"), 1);
    assert_eq!((short.segment_count, short.occurrence_count), (811, 817));
    assert_eq!(short.passages[0].hits.len(), 7);
    assert_eq!(query("xy", None, 1).passages[0].hits.len(), 7);
    write_file(root.path(), "docs/Fold.md", "ß ß ß\n\ns ß s\n");
    sync_vault(&profile, SyncOptions::default()).unwrap();
    let folded = query("s", Some("docs/Fold.md"), 1);
    assert_eq!((folded.segment_count, folded.occurrence_count), (1, 2));
    assert_eq!(folded.passages[0].hits.len(), 2);
}

#[test]
fn bare_creates_skip_build_artifacts_even_if_unindexed() {
    let (root, _cache, mut profile) = setup_local_vault("private", None);
    profile.index_roots = vec![String::new()];
    sync_vault(&profile, SyncOptions::default()).unwrap();
    write_file(root.path(), ".references/vendor/Meeting.md", "reference");
    write_file(root.path(), "docs/generated/target/CACHEDIR.TAG", "");
    write_file(root.path(), "docs/generated/target/Meeting.md", "artifact");
    create_concept_note(
        &profile,
        &NewNoteInput {
            title_or_path: "Meeting".into(),
            aliases: vec![],
            categories: vec![],
            description: None,
            body: None,
            gates: WriteGateFlags::default(),
        },
    )
    .unwrap();
}

#[test]
fn unreadable_dirty_claim_preserves_both_logs_until_successful_retry() {
    let (root, _cache, profile) = setup_local_vault("private", None);
    sync_vault(&profile, SyncOptions::default()).unwrap();
    let claim = profile.cache_dir.join("dirty_paths.claimed.log");
    fs::write(&claim, [0xff]).unwrap();
    write_file(root.path(), "docs/Deferred.md", "Deferred");
    cnx_core::store::mark_dirty_rel_path(&profile, "docs/Deferred.md").unwrap();
    assert!(cnx_core::sync::sync_paths(&profile, &[]).is_err());
    assert_eq!(fs::read(&claim).unwrap(), [0xff]);
    assert!(cnx_core::store::dirty_paths_log_path(&profile).exists());
    fs::write(&claim, "docs/Older.md\n").unwrap();
    assert_eq!(
        cnx_core::sync::sync_paths(&profile, &[])
            .unwrap()
            .added_notes,
        1
    );
    assert!(!cnx_core::store::has_dirty_rel_paths(&profile));
}

#[test]
fn concurrent_cold_readers_share_a_single_rebuild() {
    let (root, _cache, profile) = setup_local_vault("private", None);
    write_file(root.path(), "docs/Cold.md", "Cold");
    let lock = cnx_core::store::acquire_sync_lock(&profile).unwrap();
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    get_term(&profile, "Cold", false, false, 1)
                        .unwrap()
                        .0
                        .index_generation
                })
            })
            .collect();
        std::thread::sleep(Duration::from_millis(100));
        drop(lock);
        for handle in handles {
            assert_eq!(handle.join().unwrap(), 1);
        }
    });
}

#[test]
fn warm_captures_reuse_cached_lexicon_and_post_write_failure_marks_dirty_log() {
    let (root, _cache, profile) = setup_local_vault("private", None);
    write_file(
        root.path(),
        "docs/Cognitive Load.md",
        "---\naliases:\n  - Working Memory Budget\ndescription: Mental effort bound.\n---\nCore note.\n",
    );
    sync_vault(&profile, SyncOptions::default()).unwrap();

    let hits_before = cnx_core::sync::lexicon_cache_hits_for(&profile.canonical_key);
    // Creating a corpus-only note (`docs/Inbox.md`) does not mutate lexicon symbols, so it hits
    // the cached ConceptLexicon immediately even on first file creation (+1 hit).
    let inbox_cap = append_capture(
        &profile,
        &CaptureInput {
            text: "Inbox capture referencing Working Memory Budget.".to_string(),
            target_file: Some("docs/Inbox.md".to_string()),
            gates: WriteGateFlags::default(),
        },
    )
    .unwrap();
    assert!(!inbox_cap.written_index_pending);
    assert_eq!(
        cnx_core::sync::lexicon_cache_hits_for(&profile.canonical_key),
        hits_before + 1
    );

    // For default daily-note captures (`docs/Daily/<YYYY>/<YYYY-MM-DD>.md`), capture 1 creates the
    // new non-corpus-only daily note (refreshing the symbol table and re-seeding the cache), and
    // consecutive warm captures 2 and 3 hit the cached ConceptLexicon (+2 hits).
    for idx in 1..=3 {
        let cap = append_capture(
            &profile,
            &CaptureInput {
                text: format!("Capture {idx} referencing Working Memory Budget in daily flow."),
                target_file: None,
                gates: WriteGateFlags::default(),
            },
        )
        .unwrap();
        assert!(!cap.written_index_pending);
    }
    let hits_after = cnx_core::sync::lexicon_cache_hits_for(&profile.canonical_key);
    assert_eq!(
        hits_after,
        hits_before + 3,
        "corpus-only creation (+1) and consecutive warm daily-note captures (+2) must deterministically hit the cached ConceptLexicon (before={hits_before}, after={hits_after})"
    );

    // Simulated post-write index refresh failure on `create_concept_note` must append to
    // `dirty_paths.log` so the very next read drains and indexes it automatically without manual `cnx sync`.
    let created = create_concept_note(
        &profile,
        &NewNoteInput {
            title_or_path: "Deferred Concept".to_string(),
            aliases: vec!["AutoDrained".to_string()],
            description: Some("Recovered automatically on next read.".to_string()),
            categories: Vec::new(),
            body: Some("Body.".to_string()),
            gates: WriteGateFlags {
                simulate_index_refresh_failure: true,
                ..WriteGateFlags::default()
            },
        },
    )
    .unwrap();
    assert!(created.written_index_pending);
    assert!(cnx_core::store::has_dirty_rel_paths(&profile));

    let (_, outcome) = get_term(&profile, "AutoDrained", false, false, 10).unwrap();
    assert!(
        matches!(outcome, GetOutcome::Concept { ref card } if card.title == "Deferred Concept")
    );
    assert!(!cnx_core::store::has_dirty_rel_paths(&profile));
}

#[test]
fn init_force_preserves_extended_manifest_keys_and_root_cnx_toml() {
    let vault_tmp = TempDir::new().unwrap();
    let root_manifest = vault_tmp.path().join(".cnx.toml");
    fs::write(
        &root_manifest,
        r#"schema_version = 1
visibility = "private"
index_roots = ["notes"]
write_roots = ["notes"]
corpus_only_globs = ["notes/Archive/**"]
exclude_globs = ["notes/Drafts/**"]

[autolink]
enabled = true
min_cjk_chars = 3
min_ascii_chars = 4
ignore_terms = ["TODO"]
"#,
    )
    .unwrap();
    fs::create_dir_all(vault_tmp.path().join("notes")).unwrap();

    let (reinit_prof, outcome) = cnx_core::profile::init_vault(
        vault_tmp.path(),
        &cnx_core::profile::InitVaultOptions {
            visibility: Some(cnx_core::profile::VaultVisibility::Public),
            index_roots: Vec::new(),
            write_roots: Vec::new(),
            force: true,
        },
    )
    .unwrap();

    assert!(outcome.overwritten);
    assert_eq!(
        reinit_prof.manifest_rel_path.as_deref(),
        Some(".cnx.toml"),
        "init --force must update existing .cnx.toml in place without creating a shadowing config.toml"
    );
    assert!(!vault_tmp.path().join(VAULT_CONFIG_REL_PATH).exists());
    assert_eq!(
        reinit_prof.visibility,
        cnx_core::profile::VaultVisibility::Public
    );
    assert_eq!(reinit_prof.index_roots, vec!["notes".to_string()]);
    assert_eq!(
        reinit_prof.corpus_only_patterns,
        vec!["notes/Archive/**".to_string()]
    );
    assert_eq!(
        reinit_prof.exclude_patterns,
        vec!["notes/Drafts/**".to_string()]
    );
    assert_eq!(reinit_prof.autolink.min_cjk_chars, 3);
    assert_eq!(reinit_prof.autolink.min_ascii_chars, 4);
    assert_eq!(reinit_prof.autolink.ignore_terms, vec!["TODO".to_string()]);
}

#[cfg(unix)]
#[test]
fn unreadable_subdirectory_preserves_previously_indexed_notes() {
    use std::os::unix::fs::PermissionsExt;

    let (root, _cache, profile) = setup_local_vault("private", None);
    write_file(root.path(), "docs/KeepRoot.md", "Root note.\n");
    write_file(root.path(), "docs/locked/Protected.md", "Protected note.\n");
    let first = sync_vault(&profile, SyncOptions::default()).unwrap();
    assert_eq!(first.added_notes, 2);

    let locked_dir = root.path().join("docs/locked");
    fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o000)).unwrap();
    let res = sync_vault(&profile, SyncOptions::default());
    // Restore permissions immediately so TempDir cleanup always succeeds even if assertions fail.
    fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o755)).unwrap();

    let second = res.unwrap();
    // Skip permission assertions when running tests as root (uid 0 bypasses mode 000).
    if !second.scope_warnings.is_empty() {
        assert_eq!(
            second.removed_notes, 0,
            "transiently unreadable subdirectory must not purge previously indexed notes"
        );
        let (_, found) = get_term(&profile, "Protected", false, false, 5).unwrap();
        assert!(matches!(found, GetOutcome::Concept { .. }));
    }
}
