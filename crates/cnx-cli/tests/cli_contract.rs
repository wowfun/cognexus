use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn cnx_bin() -> &'static str {
    env!("CARGO_BIN_EXE_cnx")
}

fn setup_test_vault(visibility: &str) -> (TempDir, TempDir) {
    let vault_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    fs::create_dir_all(vault_dir.path().join("docs")).unwrap();
    fs::create_dir_all(vault_dir.path().join("notes")).unwrap();
    fs::create_dir_all(vault_dir.path().join(".agents/config/cognexus")).unwrap();
    fs::write(
        vault_dir.path().join(".agents/config/cognexus/config.toml"),
        format!(
            "schema_version = 1\nvisibility = \"{visibility}\"\nindex_roots = [\"docs\", \"notes\"]\nwrite_roots = [\"docs\"]\ncorpus_only_globs = [\"docs/Inbox.md\"]\n"
        ),
    )
    .unwrap();
    fs::write(
        vault_dir.path().join("docs/Alpha.md"),
        "---\ndescription: Alpha concept definition.\n---\nAlpha body.\n",
    )
    .unwrap();
    fs::write(vault_dir.path().join("docs/Shared.md"), "Docs shared.\n").unwrap();
    fs::write(vault_dir.path().join("notes/Shared.md"), "Notes shared.\n").unwrap();
    (vault_dir, cache_dir)
}

#[test]
fn cli_bare_prints_help_and_unknown_flag_is_rejected() {
    let empty_dir = TempDir::new().unwrap();

    let bare = Command::new(cnx_bin())
        .current_dir(empty_dir.path())
        .output()
        .unwrap();
    assert_eq!(bare.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&bare.stdout).contains("Usage: cnx"));

    let bad_flag = Command::new(cnx_bin())
        .current_dir(empty_dir.path())
        .args(["--hel", "--json"])
        .output()
        .unwrap();
    assert_eq!(bad_flag.status.code(), Some(1));
    let err_json: serde_json::Value = serde_json::from_slice(&bad_flag.stdout).unwrap();
    assert_eq!(err_json["error_code"], "unknown_flag");
}

#[test]
fn cli_shorthand_global_flags_local_private_cap_routing_and_clean_envelopes() {
    let (pub_vault, pub_cache) = setup_test_vault("public");

    // 1. Shorthand `cnx Alpha --vault <dir> --json` works with trailing global `--vault`!
    let short_ok = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", pub_cache.path())
        .arg("Alpha")
        .arg("--vault")
        .arg(pub_vault.path())
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(short_ok.status.code(), Some(0));
    let short_json: serde_json::Value = serde_json::from_slice(&short_ok.stdout).unwrap();
    assert_eq!(short_json["ok"], true);
    assert_eq!(short_json["data"]["card"]["id"], "docs/Alpha.md");
    let meta_obj = short_json["meta"].as_object().unwrap();
    assert!(meta_obj.get("index_generation").unwrap().as_u64().unwrap() >= 1);
    assert!(!meta_obj.contains_key("dict_generation"));

    // 2. `cnx rel Alpha --json` alias emits identical data payload to `cnx links Alpha --json`,
    //    and global `cnx links --display-graph --json` works without `<term>`!
    let rel_ok = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", pub_cache.path())
        .arg("--vault")
        .arg(pub_vault.path())
        .args(["rel", "Alpha", "--json"])
        .output()
        .unwrap();
    assert_eq!(rel_ok.status.code(), Some(0));
    let links_ok = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", pub_cache.path())
        .arg("--vault")
        .arg(pub_vault.path())
        .args(["links", "Alpha", "--json"])
        .output()
        .unwrap();
    assert_eq!(links_ok.status.code(), Some(0));
    let rel_json: serde_json::Value = serde_json::from_slice(&rel_ok.stdout).unwrap();
    let links_json: serde_json::Value = serde_json::from_slice(&links_ok.stdout).unwrap();
    assert_eq!(rel_json["data"], links_json["data"]);

    let global_dg = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", pub_cache.path())
        .arg("--vault")
        .arg(pub_vault.path())
        .args(["links", "--display-graph", "--max-nodes", "16", "--json"])
        .output()
        .unwrap();
    assert_eq!(global_dg.status.code(), Some(0));
    let global_dg_json: serde_json::Value = serde_json::from_slice(&global_dg.stdout).unwrap();
    assert_eq!(global_dg_json["ok"], true);
    assert!(global_dg_json["data"]["total_nodes"].as_u64().unwrap() >= 2);

    // 3. Typo `cnx gett Alpha` suggests `cnx get`
    let typo = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", pub_cache.path())
        .arg("--vault")
        .arg(pub_vault.path())
        .args(["gett", "Alpha"])
        .output()
        .unwrap();
    assert_eq!(typo.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&typo.stderr).contains("did you mean `cnx get`?"));

    // 4. Writing to a public vault without `--allow-public-write` emits Contract 1.3 JSON error envelope
    let refused = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", pub_cache.path())
        .arg("--vault")
        .arg(pub_vault.path())
        .args(["new", "Beta", "--json"])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(1));
    let ref_json: serde_json::Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(ref_json["ok"], false);
    assert_eq!(ref_json["error_code"], "public_vault_write_refused");
    assert_eq!(ref_json["visibility"], "public");
    assert_eq!(ref_json["required_flag"], "--allow-public-write");

    // 5. `cnx cap` from a PUBLIC cwd reroutes to the private vault switched via `cnx active`,
    //    while `cnx cap` inside another LOCAL PRIVATE vault stays in that local private vault!
    let (default_priv_vault, default_priv_cache) = setup_test_vault("private");
    let (local_priv_vault, local_priv_cache) = setup_test_vault("private");
    let xdg_dir = TempDir::new().unwrap();
    let set_active = Command::new(cnx_bin())
        .env("XDG_CONFIG_HOME", xdg_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .env_remove("CNX_VAULT")
        .arg("active")
        .arg(default_priv_vault.path())
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(set_active.status.code(), Some(0));

    let routed_from_pub = Command::new(cnx_bin())
        .current_dir(pub_vault.path())
        .env("XDG_CONFIG_HOME", xdg_dir.path())
        .env("CNX_CACHE_DIR", default_priv_cache.path())
        .env_remove("CNX_VAULT")
        .args([
            "cap",
            "Captured from public repo into default private vault discussing Alpha.",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(routed_from_pub.status.code(), Some(0));
    let cap_json: serde_json::Value = serde_json::from_slice(&routed_from_pub.stdout).unwrap();
    assert!(
        cap_json["data"].get("meta").is_none(),
        "write payload must not duplicate top-level meta inside data"
    );
    let daily_rel = cap_json["data"]["rel_path"].as_str().unwrap().to_string();
    assert!(
        daily_rel.starts_with("docs/Daily/") && daily_rel.ends_with(".md"),
        "expected default daily note path, got {daily_rel}"
    );
    assert!(default_priv_vault.path().join(&daily_rel).is_file());
    assert!(!pub_vault.path().join(&daily_rel).exists());

    let stayed_in_local_priv = Command::new(cnx_bin())
        .current_dir(local_priv_vault.path())
        .env("XDG_CONFIG_HOME", xdg_dir.path())
        .env("CNX_CACHE_DIR", local_priv_cache.path())
        .env_remove("CNX_VAULT")
        .args(["cap", "Captured into local private vault.", "--json"])
        .output()
        .unwrap();
    assert_eq!(stayed_in_local_priv.status.code(), Some(0));
    let local_cap_json: serde_json::Value =
        serde_json::from_slice(&stayed_in_local_priv.stdout).unwrap();
    let local_daily_rel = local_cap_json["data"]["rel_path"].as_str().unwrap();
    assert!(local_priv_vault.path().join(local_daily_rel).is_file());

    // 6. `cnx link --apply` without `<path>` or `--all` refuses whole-vault rewrite;
    //    passing `<path>` drains deferred `dirty_paths.log` and materializes `[[Alpha]]`!
    let missing_scope = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", default_priv_cache.path())
        .arg("--vault")
        .arg(default_priv_vault.path())
        .args(["link", "--apply", "--json"])
        .output()
        .unwrap();
    assert_eq!(missing_scope.status.code(), Some(1));
    let missing_scope_json: serde_json::Value =
        serde_json::from_slice(&missing_scope.stdout).unwrap();
    assert_eq!(missing_scope_json["error_code"], "missing_target_scope");

    let applied = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", default_priv_cache.path())
        .arg("--vault")
        .arg(default_priv_vault.path())
        .args(["link", &daily_rel, "--apply", "--json"])
        .output()
        .unwrap();
    assert_eq!(applied.status.code(), Some(0));
    let applied_json: serde_json::Value = serde_json::from_slice(&applied.stdout).unwrap();
    assert!(applied_json["data"].get("meta").is_none());
    let daily_after = fs::read_to_string(default_priv_vault.path().join(&daily_rel)).unwrap();
    assert!(daily_after.contains("[[Alpha]]"));
    assert!(daily_after.contains("tags:\n  - Daily\n---"));

    // 7. Leading-dash positionals after `--` (`cnx cap -- "- buy milk"` and `cnx search -- "-flag"`) succeed
    //    and write verbatim text on a new line without prepending a bullet or timestamp!
    let dash_cap = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", default_priv_cache.path())
        .arg("--vault")
        .arg(default_priv_vault.path())
        .args(["cap", "--json", "--", "- buy milk"])
        .output()
        .unwrap();
    assert_eq!(dash_cap.status.code(), Some(0));
    let daily_with_dash = fs::read_to_string(default_priv_vault.path().join(&daily_rel)).unwrap();
    assert!(daily_with_dash.ends_with("\n- buy milk\n"));

    let dash_flag_cap = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", default_priv_cache.path())
        .arg("--vault")
        .arg(default_priv_vault.path())
        .args(["cap", "--json", "--", "-leading-dash note"])
        .output()
        .unwrap();
    assert_eq!(dash_flag_cap.status.code(), Some(0));

    let dash_search = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", default_priv_cache.path())
        .arg("--vault")
        .arg(default_priv_vault.path())
        .args(["search", "--segments", "--json", "--", "-leading-dash"])
        .output()
        .unwrap();
    assert_eq!(dash_search.status.code(), Some(0));
    let dash_search_json: serde_json::Value = serde_json::from_slice(&dash_search.stdout).unwrap();
    assert_eq!(
        dash_search_json["data"]["concordance"]["occurrence_count"],
        1
    );
}

#[test]
fn cli_flag_validation_consistent_ambiguous_exit_code_2_and_ob_json_hoisting() {
    let (vault_dir, cache_dir) = setup_test_vault("private");

    // Removed `--dry-run` flag is rejected as `unknown_flag`, and `--all` without `--apply`
    // is rejected by clap `requires = "apply"`.
    let removed_dry_run = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .arg("--vault")
        .arg(vault_dir.path())
        .args(["link", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert_eq!(removed_dry_run.status.code(), Some(1));
    let removed_json: serde_json::Value = serde_json::from_slice(&removed_dry_run.stdout).unwrap();
    assert_eq!(removed_json["error_code"], "unknown_flag");

    let orphan_all = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .arg("--vault")
        .arg(vault_dir.path())
        .args(["link", "--all", "--json"])
        .output()
        .unwrap();
    assert_eq!(orphan_all.status.code(), Some(1));
    let orphan_all_json: serde_json::Value = serde_json::from_slice(&orphan_all.stdout).unwrap();
    assert_eq!(orphan_all_json["error_code"], "invalid_argument");
    assert!(
        orphan_all_json["message"]
            .as_str()
            .unwrap_or_default()
            .contains("--apply")
    );

    // Huge `--limit` clamps safely to `MAX_CLI_LIMIT` without panic or failure.
    let huge_limit = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .arg("--vault")
        .arg(vault_dir.path())
        .args(["search", "Alpha", "--limit", "999999", "--json"])
        .output()
        .unwrap();
    assert_eq!(huge_limit.status.code(), Some(0));

    // `--expect-blake3` without `--apply` is rejected immediately by clap `requires = "apply"`
    let orphan_expect = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .arg("--vault")
        .arg(vault_dir.path())
        .args([
            "link",
            "docs/Alpha.md",
            "--expect-blake3",
            "deadbeef",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(orphan_expect.status.code(), Some(1));
    let orphan_json: serde_json::Value = serde_json::from_slice(&orphan_expect.stdout).unwrap();
    assert_eq!(orphan_json["error_code"], "invalid_argument");
    assert!(
        orphan_json["message"]
            .as_str()
            .unwrap_or_default()
            .contains("--apply")
    );

    // Consistent exit code `2` across ALL ambiguous concept commands (`get`, `links`, `open`, `search --category`)!
    for args in [
        vec!["get", "Shared"],
        vec!["links", "Shared", "--json"],
        vec!["open", "Shared", "--dry-run-uri", "--json"],
        vec!["search", "Alpha", "--category", "Shared", "--json"],
    ] {
        let out = Command::new(cnx_bin())
            .env("CNX_CACHE_DIR", cache_dir.path())
            .arg("--vault")
            .arg(vault_dir.path())
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected exit code 2 for ambiguous command {args:?}, got {:?}",
            out
        );
    }

    // `cnx ob version --json` hoists `--json` instead of passing `--json` to `Obsidian.com`!
    let ob_json_out = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env(
            "CNX_OBSIDIAN_BIN",
            vault_dir.path().join("missing-obsidian"),
        )
        .arg("--vault")
        .arg(vault_dir.path())
        .args(["ob", "version", "--json"])
        .output()
        .unwrap();
    assert_eq!(ob_json_out.status.code(), Some(1));
    let ob_parsed: serde_json::Value = serde_json::from_slice(&ob_json_out.stdout).unwrap();
    assert_eq!(ob_parsed["ok"], true);
    assert_eq!(ob_parsed["data"]["state"], "not_installed");

    // `cnx open Alpha --dry-run-uri --json` emits vault-bound `obsidian://open?path=...`
    let open_uri = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env(
            "CNX_OBSIDIAN_BIN",
            vault_dir.path().join("missing-obsidian"),
        )
        .arg("--vault")
        .arg(vault_dir.path())
        .args(["open", "Alpha", "--dry-run-uri", "--json"])
        .output()
        .unwrap();
    assert_eq!(open_uri.status.code(), Some(0));
    let open_json: serde_json::Value = serde_json::from_slice(&open_uri.stdout).unwrap();
    assert!(
        open_json["data"]["uri"]
            .as_str()
            .unwrap()
            .starts_with("obsidian://open?path=")
    );
}

#[test]
fn cli_obsidian_registry_discovery_vault_commands_and_unbound_ob() {
    let parent = TempDir::new().unwrap();
    let empty_cwd = TempDir::new().unwrap();
    let xdg_empty = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();

    // Two vaults registered in obsidian.json: `cognexus-pub` (open, public) and `personal-kb` (closed, plain private vault).
    let pub_vault = parent.path().join("cognexus-pub");
    fs::create_dir_all(pub_vault.join("docs")).unwrap();
    fs::create_dir_all(pub_vault.join(".agents/config/cognexus")).unwrap();
    fs::write(
        pub_vault.join(".agents/config/cognexus/config.toml"),
        "schema_version = 1\nvisibility = \"public\"\nindex_roots = [\"docs\"]\nwrite_roots = [\"docs\"]\n",
    )
    .unwrap();
    fs::write(pub_vault.join("docs/Alpha.md"), "Alpha public note.\n").unwrap();

    let priv_vault = parent.path().join("personal-kb");
    fs::create_dir_all(&priv_vault).unwrap();
    fs::write(priv_vault.join("Scratch.md"), "Plain private note.\n").unwrap();

    let obsidian_cfg = parent.path().join("obsidian.json");
    let cfg_json = serde_json::json!({
        "vaults": {
            "aaa111": {
                "path": pub_vault.to_string_lossy(),
                "ts": 2000,
                "open": true
            },
            "bbb222": {
                "path": priv_vault.to_string_lossy(),
                "ts": 1000,
                "open": false
            }
        }
    });
    fs::write(
        &obsidian_cfg,
        serde_json::to_string_pretty(&cfg_json).unwrap(),
    )
    .unwrap();

    // 1. `cnx vaults` from outside any vault lists registered Obsidian vaults cleanly.
    let vaults_out = Command::new(cnx_bin())
        .current_dir(empty_cwd.path())
        .env("XDG_CONFIG_HOME", xdg_empty.path())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", &obsidian_cfg)
        .env_remove("CNX_VAULT")
        .args(["vaults"])
        .output()
        .unwrap();
    assert_eq!(vaults_out.status.code(), Some(0));
    let vaults_txt = String::from_utf8_lossy(&vaults_out.stdout);
    assert_eq!(
        vaults_txt.lines().collect::<Vec<_>>(),
        vec!["cognexus-pub", "personal-kb"]
    );

    let vaults_total = Command::new(cnx_bin())
        .current_dir(empty_cwd.path())
        .env("XDG_CONFIG_HOME", xdg_empty.path())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", &obsidian_cfg)
        .env_remove("CNX_VAULT")
        .args(["vaults", "total"])
        .output()
        .unwrap();
    assert_eq!(vaults_total.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&vaults_total.stdout).trim(), "2");

    // An unregistered selection remains available alongside the Obsidian choices.
    let external = parent.path().join("external");
    fs::create_dir(&external).unwrap();
    let available = Command::new(cnx_bin())
        .current_dir(empty_cwd.path())
        .env("XDG_CONFIG_HOME", xdg_empty.path())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", &obsidian_cfg)
        .env("CNX_VAULT", &external)
        .args(["vaults", "--json"])
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&available.stdout).unwrap();
    let choices = json["data"]["vaults"].as_array().unwrap();
    assert_eq!(choices.len(), 3);
    assert_eq!(choices[0]["active"], false);
    assert_eq!(choices[2]["name"], "external");
    assert_eq!(choices[2]["active"], true);
    assert_eq!(choices[2]["source"], "configured");

    // 2. `cnx vault` falls back to Obsidian's open vault automatically; `info=name` and `vault=<name>` work!
    let vault_out = Command::new(cnx_bin())
        .current_dir(empty_cwd.path())
        .env("XDG_CONFIG_HOME", xdg_empty.path())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", &obsidian_cfg)
        .env_remove("CNX_VAULT")
        .args(["vault"])
        .output()
        .unwrap();
    assert_eq!(vault_out.status.code(), Some(0));
    let vault_txt = String::from_utf8_lossy(&vault_out.stdout);
    assert!(vault_txt.contains("name\tcognexus-pub"));
    assert!(vault_txt.contains("files\t1"));

    let by_name = Command::new(cnx_bin())
        .current_dir(empty_cwd.path())
        .env("XDG_CONFIG_HOME", xdg_empty.path())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", &obsidian_cfg)
        .env_remove("CNX_VAULT")
        .args(["vault=personal-kb", "vault", "info=name"])
        .output()
        .unwrap();
    assert_eq!(by_name.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&by_name.stdout).trim(),
        "personal-kb"
    );

    // 3. Public vault write guard remains strictly enforced even when discovered via obsidian.json!
    let pub_refused = Command::new(cnx_bin())
        .current_dir(empty_cwd.path())
        .env("XDG_CONFIG_HOME", xdg_empty.path())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", &obsidian_cfg)
        .env_remove("CNX_VAULT")
        .args(["create", "name=BlockedNote", "content=hello", "format=json"])
        .output()
        .unwrap();
    assert_eq!(pub_refused.status.code(), Some(1));
    let refused_json: serde_json::Value = serde_json::from_slice(&pub_refused.stdout).unwrap();
    assert_eq!(refused_json["error_code"], "public_vault_write_refused");

    // 4. `cnx ob vault` and `cnx ob vaults` work even with ZERO vaults configured (`CNX_OBSIDIAN_CONFIG=""`)!
    #[cfg(unix)]
    let mock_ob = {
        use std::os::unix::fs::PermissionsExt;
        let p = parent.path().join("mock-obsidian");
        fs::write(
            &p,
            b"#!/usr/bin/env bash\nprintf 'args:%s\\n' \"$*\"\nexit 0\n",
        )
        .unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    };
    #[cfg(windows)]
    let mock_ob = {
        let p = parent.path().join("mock-obsidian.cmd");
        // Print the parsed arguments, without cmd.exe quoting around key=value.
        fs::write(&p, b"@echo off\r\necho args:%~1 %~2 %~3\r\nexit /b 0\r\n").unwrap();
        p
    };

    let ob_unbound = Command::new(cnx_bin())
        .current_dir(empty_cwd.path())
        .env("XDG_CONFIG_HOME", xdg_empty.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .env("CNX_OBSIDIAN_BIN", &mock_ob)
        .env_remove("CNX_VAULT")
        .args(["ob", "vault"])
        .output()
        .unwrap();
    assert_eq!(ob_unbound.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&ob_unbound.stdout).trim(),
        "args:vault"
    );

    let ob_global_vaults = Command::new(cnx_bin())
        .current_dir(empty_cwd.path())
        .env("XDG_CONFIG_HOME", xdg_empty.path())
        .env("CNX_OBSIDIAN_CONFIG", &obsidian_cfg)
        .env("CNX_OBSIDIAN_BIN", &mock_ob)
        .env_remove("CNX_VAULT")
        .args(["ob", "vaults"])
        .output()
        .unwrap();
    assert_eq!(ob_global_vaults.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&ob_global_vaults.stdout).trim(),
        "args:vaults"
    );

    // A configured CogNexus folder need not be registered in Obsidian.
    fs::write(external.join("Harness.md"), "# Harness").unwrap();
    let open = |root: &Path, binary: &Path| {
        Command::new(cnx_bin())
            .current_dir(empty_cwd.path())
            .env("XDG_CONFIG_HOME", xdg_empty.path())
            .env("CNX_OBSIDIAN_CONFIG", &obsidian_cfg)
            .env("CNX_OBSIDIAN_BIN", binary)
            .env("CNX_CACHE_DIR", cache_dir.path())
            .env("CNX_VAULT", root)
            .args(["open", "Harness", "--json"])
            .output()
            .unwrap()
    };
    let missing = open(&external, &mock_ob);
    assert_eq!(missing.status.code(), Some(1));
    let missing: serde_json::Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert_eq!(missing["error_code"], "obsidian_vault_not_registered");

    let mut registered = cfg_json;
    registered["vaults"]["extra"] = serde_json::json!({ "path": external });
    fs::write(&obsidian_cfg, registered.to_string()).unwrap();
    let found = open(&external, &mock_ob);
    assert_eq!(found.status.code(), Some(0));
    let found: serde_json::Value = serde_json::from_slice(&found.stdout).unwrap();
    assert_eq!(
        found["data"]["stdout"],
        "args:vault=external open path=Harness.md\n"
    );

    // Registration IDs prevent two same-name vaults from opening each other's notes.
    let duplicate = parent.path().join("another/external");
    fs::create_dir_all(&duplicate).unwrap();
    registered["vaults"]["duplicate"] = serde_json::json!({ "path": duplicate });
    fs::write(&obsidian_cfg, registered.to_string()).unwrap();
    let by_id = open(&external, &mock_ob);
    let by_id: serde_json::Value = serde_json::from_slice(&by_id.stdout).unwrap();
    assert_eq!(
        by_id["data"]["stdout"],
        "args:vault=extra open path=Harness.md\n"
    );

    // Obsidian.com can report a missing vault on stdout with exit status zero.
    #[cfg(unix)]
    fs::write(&mock_ob, "#!/bin/sh\necho 'Vault not found.'\n").unwrap();
    #[cfg(windows)]
    fs::write(&mock_ob, "@echo off\r\necho Vault not found.\r\n").unwrap();
    let stale = open(&external, &mock_ob);
    assert_eq!(stale.status.code(), Some(1));
    let stale: serde_json::Value = serde_json::from_slice(&stale.stdout).unwrap();
    assert_eq!(stale["error_code"], "obsidian_vault_not_registered");
}

#[test]
fn cli_obsidian_aligned_ordinary_notes_files_read_append_backlinks_and_orphans() {
    let vault_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    fs::create_dir_all(vault_dir.path().join("notes")).unwrap();
    fs::write(vault_dir.path().join("Alpha.md"), "Alpha base note.\n").unwrap();
    fs::write(vault_dir.path().join("Island.md"), "Unlinked note.\n").unwrap();

    // 1. Create an ordinary plain-Markdown note with Obsidian CLI syntax (`create`, `name=`, `content=`).
    let created = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .arg(format!("vault={}", vault_dir.path().display()))
        .args([
            "create",
            "name=Meeting Notes",
            r"content=# Agenda\n- Discuss [[Alpha]] and [[MissingTopic]]",
            "format=json",
        ])
        .output()
        .unwrap();
    assert_eq!(
        created.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    let disk_after_create = fs::read_to_string(vault_dir.path().join("Meeting Notes.md")).unwrap();
    assert!(
        !disk_after_create.starts_with("---"),
        "ordinary note without metadata must not inject frontmatter"
    );
    assert_eq!(
        disk_after_create,
        "# Agenda\n- Discuss [[Alpha]] and [[MissingTopic]]\n"
    );

    // 2. Append verbatim multi-line text via `cnx append file=... content=...`.
    let appended = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .arg("--vault")
        .arg(vault_dir.path())
        .args([
            "append",
            "file=Meeting Notes",
            r"content=- Follow up\n- Ship release",
        ])
        .output()
        .unwrap();
    assert_eq!(appended.status.code(), Some(0));

    // 3. `cnx read file=...` returns raw Markdown verbatim.
    let read_out = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .arg("--vault")
        .arg(vault_dir.path())
        .args(["read", "file=Meeting Notes"])
        .output()
        .unwrap();
    assert_eq!(read_out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&read_out.stdout),
        "# Agenda\n- Discuss [[Alpha]] and [[MissingTopic]]\n- Follow up\n- Ship release\n"
    );

    // 4. Inline append to a nested ordinary note via `path=` + `inline`.
    let nested1 = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .arg("--vault")
        .arg(vault_dir.path())
        .args(["append", "path=notes/Log.md", "content=Start", "inline"])
        .output()
        .unwrap();
    assert_eq!(nested1.status.code(), Some(0));
    let nested2 = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .arg("--vault")
        .arg(vault_dir.path())
        .args(["append", "path=notes/Log.md", "content= + end", "inline"])
        .output()
        .unwrap();
    assert_eq!(nested2.status.code(), Some(0));
    assert_eq!(
        fs::read_to_string(vault_dir.path().join("notes/Log.md")).unwrap(),
        "Start + end"
    );

    // 5. `cnx files`, `cnx file`, `cnx search query=... path=...`, `cnx backlinks`, `cnx unresolved`, `cnx orphans`.
    let folder_files = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .arg("--vault")
        .arg(vault_dir.path())
        .args(["files", "folder=notes"])
        .output()
        .unwrap();
    assert_eq!(folder_files.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&folder_files.stdout).trim(),
        "notes/Log.md"
    );

    let file_meta = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .arg("--vault")
        .arg(vault_dir.path())
        .args(["file", "file=Alpha", "format=json"])
        .output()
        .unwrap();
    assert_eq!(file_meta.status.code(), Some(0));
    let file_json: serde_json::Value = serde_json::from_slice(&file_meta.stdout).unwrap();
    assert_eq!(file_json["data"]["path"], "Alpha.md");
    assert_eq!(file_json["data"]["backlink_count"], 1);

    let backlinks = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .arg("--vault")
        .arg(vault_dir.path())
        .args(["backlinks", "file=Alpha", "counts"])
        .output()
        .unwrap();
    assert_eq!(backlinks.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&backlinks.stdout).trim(),
        "Meeting Notes.md\t1"
    );

    let unresolved_counts = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .arg("--vault")
        .arg(vault_dir.path())
        .args(["unresolved", "counts"])
        .output()
        .unwrap();
    assert_eq!(unresolved_counts.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&unresolved_counts.stdout).trim(),
        "MissingTopic\t1"
    );

    let orphans = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .arg("--vault")
        .arg(vault_dir.path())
        .args(["orphans"])
        .output()
        .unwrap();
    assert_eq!(orphans.status.code(), Some(0));
    let orphan_lines: Vec<&str> = std::str::from_utf8(&orphans.stdout)
        .unwrap()
        .lines()
        .collect();
    assert!(orphan_lines.contains(&"Island.md"));
    assert!(!orphan_lines.contains(&"Alpha.md"));

    let path_search = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .arg("--vault")
        .arg(vault_dir.path())
        .args(["search", "query=Start", "path=notes", "format=json"])
        .output()
        .unwrap();
    assert_eq!(path_search.status.code(), Some(0));
    let ps_json: serde_json::Value = serde_json::from_slice(&path_search.stdout).unwrap();
    assert_eq!(ps_json["data"]["concordance"]["occurrence_count"], 1);
    assert_eq!(
        ps_json["data"]["concordance"]["passages"][0]["source_id"],
        "notes/Log.md"
    );

    // 6. `create ... overwrite` atomically replaces an existing note.
    let overwritten = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .arg("--vault")
        .arg(vault_dir.path())
        .args([
            "create",
            "name=Meeting Notes",
            "content=Replaced body",
            "overwrite",
        ])
        .output()
        .unwrap();
    assert_eq!(overwritten.status.code(), Some(0));
    assert_eq!(
        fs::read_to_string(vault_dir.path().join("Meeting Notes.md")).unwrap(),
        "Replaced body\n"
    );

    // 7. `cnx cap` uses `.obsidian/daily-notes.json` when configured (and falls back to built-in template).
    fs::create_dir_all(vault_dir.path().join(".obsidian")).unwrap();
    fs::write(
        vault_dir.path().join(".obsidian/daily-notes.json"),
        r#"{"folder":"Journal","format":"YYYY/YYYY-MM-DD"}"#,
    )
    .unwrap();
    let cap_out = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .arg("--vault")
        .arg(vault_dir.path())
        .args(["cap", "Daily note test entry", "format=json"])
        .output()
        .unwrap();
    assert_eq!(cap_out.status.code(), Some(0));
    let cap_val: serde_json::Value = serde_json::from_slice(&cap_out.stdout).unwrap();
    let rel = cap_val["data"]["rel_path"].as_str().unwrap();
    assert!(rel.starts_with("Journal/") && rel.ends_with(".md"));
    let daily_body = fs::read_to_string(vault_dir.path().join(rel)).unwrap();
    assert!(daily_body.starts_with("---\ncreated: \""));
    assert!(daily_body.contains("tags:\n  - Daily\n---\nDaily note test entry\n"));

    // 8. Common escape sequences (`\n`, `\t`, `\\`, `\"`, `\uXXXX`) decode on positional `cnx cap`,
    //    preserving leading `\t`, while `--raw` preserves backslashes verbatim.
    let esc_cap = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .arg("--vault")
        .arg(vault_dir.path())
        .args(["cap", r#"\tIndented\nCol1\tCol2 \"ok\" \\path \u2192 done"#])
        .output()
        .unwrap();
    assert_eq!(esc_cap.status.code(), Some(0));

    let raw_cap = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .arg("--vault")
        .arg(vault_dir.path())
        .args(["cap", "--raw", r"C:\new\tab"])
        .output()
        .unwrap();
    assert_eq!(raw_cap.status.code(), Some(0));

    let daily_after_esc = fs::read_to_string(vault_dir.path().join(rel)).unwrap();
    assert!(daily_after_esc.ends_with(
        "Daily note test entry\n\tIndented\nCol1\tCol2 \"ok\" \\path \u{2192} done\nC:\\new\\tab\n"
    ));
}

#[test]
fn cli_init_and_active_vault_switching_lifecycle() {
    let parent = TempDir::new().unwrap();
    let xdg_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let outside_cwd = TempDir::new().unwrap();

    let vault_one = parent.path().join("alpha-vault");
    let vault_two = parent.path().join("beta-vault");
    let pub_repo = parent.path().join("pub-site");
    fs::create_dir_all(&vault_one).unwrap();
    fs::create_dir_all(&vault_two).unwrap();
    fs::create_dir_all(pub_repo.join(".github")).unwrap();
    fs::create_dir_all(pub_repo.join("docs")).unwrap();
    fs::write(vault_one.join("Welcome.md"), "Hello from alpha-vault.\n").unwrap();
    fs::write(vault_two.join("Notes.md"), "Hello from beta-vault.\n").unwrap();
    fs::write(
        pub_repo.join(".github/jekyll-obsidian.yml"),
        "website:\n  source: docs\n",
    )
    .unwrap();
    fs::write(pub_repo.join("docs/Index.md"), "Public docs home.\n").unwrap();

    // 1. `cnx init` initializes current folder as a private vault and indexes existing notes.
    let init1 = Command::new(cnx_bin())
        .current_dir(&vault_one)
        .env("XDG_CONFIG_HOME", xdg_dir.path())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .env_remove("CNX_VAULT")
        .args(["init", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        init1.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&init1.stderr)
    );
    let init1_json: serde_json::Value = serde_json::from_slice(&init1.stdout).unwrap();
    assert_eq!(init1_json["data"]["vault_name"], "alpha-vault");
    assert_eq!(init1_json["data"]["visibility"], "private");
    assert_eq!(init1_json["data"]["indexed_notes"], 1);
    assert!(
        vault_one
            .join(".agents/config/cognexus/config.toml")
            .is_file()
    );

    // 2. Re-running `cnx init` without `--force` refuses cleanly.
    let init_dup = Command::new(cnx_bin())
        .current_dir(&vault_one)
        .env("XDG_CONFIG_HOME", xdg_dir.path())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .env_remove("CNX_VAULT")
        .args(["init", "--json"])
        .output()
        .unwrap();
    assert_eq!(init_dup.status.code(), Some(1));
    let dup_json: serde_json::Value = serde_json::from_slice(&init_dup.stdout).unwrap();
    assert_eq!(dup_json["error_code"], "vault_already_initialized");

    // 3. `cnx init --active` initializes `beta-vault` and activates it immediately.
    let init2 = Command::new(cnx_bin())
        .current_dir(&vault_two)
        .env("XDG_CONFIG_HOME", xdg_dir.path())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .env_remove("CNX_VAULT")
        .args(["init", "--active", "--json"])
        .output()
        .unwrap();
    assert_eq!(init2.status.code(), Some(0));
    let init2_json: serde_json::Value = serde_json::from_slice(&init2.stdout).unwrap();
    assert_eq!(init2_json["data"]["active_set"], true);

    // 4. `cnx init` auto-detects `.github/jekyll-obsidian.yml` -> public visibility + `docs` root.
    let init_pub = Command::new(cnx_bin())
        .current_dir(&pub_repo)
        .env("XDG_CONFIG_HOME", xdg_dir.path())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .env_remove("CNX_VAULT")
        .args(["init", "--json"])
        .output()
        .unwrap();
    assert_eq!(init_pub.status.code(), Some(0));
    let pub_json: serde_json::Value = serde_json::from_slice(&init_pub.stdout).unwrap();
    assert_eq!(pub_json["data"]["visibility"], "public");
    assert_eq!(pub_json["data"]["index_roots"], serde_json::json!(["docs"]));

    // 5. Outside any vault, commands operate on the active vault (`beta-vault`).
    let outside_beta = Command::new(cnx_bin())
        .current_dir(outside_cwd.path())
        .env("XDG_CONFIG_HOME", xdg_dir.path())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .env_remove("CNX_VAULT")
        .args(["vault", "info=name"])
        .output()
        .unwrap();
    assert_eq!(outside_beta.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&outside_beta.stdout).trim(),
        "beta-vault"
    );

    // 6. Inside `alpha-vault`, local workspace takes precedence over global `cnx active` (`beta-vault`).
    let inside_alpha = Command::new(cnx_bin())
        .current_dir(&vault_one)
        .env("XDG_CONFIG_HOME", xdg_dir.path())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .env_remove("CNX_VAULT")
        .args(["vault", "info=name"])
        .output()
        .unwrap();
    assert_eq!(inside_alpha.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&inside_alpha.stdout).trim(),
        "alpha-vault"
    );

    // 7. `cnx active <alpha-vault>` switches default active vault; `cnx active` inspects it; `--clear` unsets it.
    let switch = Command::new(cnx_bin())
        .current_dir(outside_cwd.path())
        .env("XDG_CONFIG_HOME", xdg_dir.path())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .env_remove("CNX_VAULT")
        .arg("active")
        .arg(&vault_one)
        .output()
        .unwrap();
    assert_eq!(switch.status.code(), Some(0));

    let outside_alpha = Command::new(cnx_bin())
        .current_dir(outside_cwd.path())
        .env("XDG_CONFIG_HOME", xdg_dir.path())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .env_remove("CNX_VAULT")
        .args(["vault", "info=name"])
        .output()
        .unwrap();
    assert_eq!(outside_alpha.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&outside_alpha.stdout).trim(),
        "alpha-vault"
    );

    let show_active = Command::new(cnx_bin())
        .current_dir(outside_cwd.path())
        .env("XDG_CONFIG_HOME", xdg_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .env_remove("CNX_VAULT")
        .args(["active", "format=json"])
        .output()
        .unwrap();
    assert_eq!(show_active.status.code(), Some(0));
    let active_json: serde_json::Value = serde_json::from_slice(&show_active.stdout).unwrap();
    assert_eq!(active_json["data"]["active_vault"]["name"], "alpha-vault");

    let cleared = Command::new(cnx_bin())
        .current_dir(outside_cwd.path())
        .env("XDG_CONFIG_HOME", xdg_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .env_remove("CNX_VAULT")
        .args(["active", "--clear"])
        .output()
        .unwrap();
    assert_eq!(cleared.status.code(), Some(0));

    let after_clear = Command::new(cnx_bin())
        .current_dir(outside_cwd.path())
        .env("XDG_CONFIG_HOME", xdg_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .env_remove("CNX_VAULT")
        .args(["vault", "--json"])
        .output()
        .unwrap();
    assert_eq!(after_clear.status.code(), Some(1));
    let after_clear_json: serde_json::Value = serde_json::from_slice(&after_clear.stdout).unwrap();
    assert_eq!(after_clear_json["error_code"], "vault_not_configured");
}

#[test]
fn cli_unified_short_option_aliases_work_across_subcommands() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let xdg_dir = tempfile::tempdir().unwrap();
    let vault = dir.path().join("short-flags-vault");
    fs::create_dir_all(&vault).unwrap();

    // 1. `cnx init -p <dir>`
    let init_out = Command::new(cnx_bin())
        .current_dir(dir.path())
        .env("XDG_CONFIG_HOME", xdg_dir.path())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .env_remove("CNX_VAULT")
        .arg("init")
        .arg("-p")
        .arg(&vault)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(init_out.status.code(), Some(0));

    // 2. Create category note using `-N` and `-D`
    let cat_create = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .arg("--vault")
        .arg(&vault)
        .args([
            "create",
            "-N",
            "Systems",
            "-D",
            "Systems category",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(cat_create.status.code(), Some(0));

    // 3. Create concept note using `-p`, `-A`, `-D`, `-C` and verify frontmatter
    let note_create = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .arg("--vault")
        .arg(&vault)
        .args([
            "new",
            "-p",
            "notes/ShortAlias.md",
            "-A",
            "SA",
            "-A",
            "Short Alias",
            "-D",
            "Defined via short flags",
            "-C",
            "Systems",
            "--body",
            "Mentions Systems inline.",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(note_create.status.code(), Some(0));
    let created_json: serde_json::Value = serde_json::from_slice(&note_create.stdout).unwrap();
    assert_eq!(created_json["data"]["rel_path"], "notes/ShortAlias.md");

    // 4. `cnx read -p`, `cnx file -p`, `cnx get -p`
    let read_out = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .arg("--vault")
        .arg(&vault)
        .args(["read", "-p", "notes/ShortAlias.md"])
        .output()
        .unwrap();
    assert_eq!(read_out.status.code(), Some(0));
    let read_text = String::from_utf8_lossy(&read_out.stdout);
    assert!(read_text.contains(r#"description: "Defined via short flags""#));
    assert!(read_text.contains(r#"- "SA""#));
    assert!(read_text.contains(r#"- "Short Alias""#));
    assert!(read_text.contains(r#"- "[[Systems]]""#));
    assert!(read_text.contains("---\nMentions Systems inline.\n"));

    let file_out = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .arg("--vault")
        .arg(&vault)
        .args(["file", "-p", "notes/ShortAlias.md", "--json"])
        .output()
        .unwrap();
    assert_eq!(file_out.status.code(), Some(0));
    let file_json: serde_json::Value = serde_json::from_slice(&file_out.stdout).unwrap();
    assert_eq!(file_json["data"]["path"], "notes/ShortAlias.md");

    let get_out = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .arg("--vault")
        .arg(&vault)
        .args(["get", "-p", "notes/ShortAlias.md", "--json"])
        .output()
        .unwrap();
    assert_eq!(get_out.status.code(), Some(0));
    let get_json: serde_json::Value = serde_json::from_slice(&get_out.stdout).unwrap();
    assert_eq!(get_json["data"]["card"]["id"], "notes/ShortAlias.md");

    // 5. `cnx search -p <dir> -C <cat>`
    let search_out = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .arg("--vault")
        .arg(&vault)
        .args(["search", "-p", "notes", "-C", "Systems", "SA", "--json"])
        .output()
        .unwrap();
    assert_eq!(search_out.status.code(), Some(0));
    let search_json: serde_json::Value = serde_json::from_slice(&search_out.stdout).unwrap();
    let hits = search_json["data"]["concept_hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["id"], "notes/ShortAlias.md");

    // 6. `cnx links -p`, `cnx backlinks -p`, `cnx link -p`
    let links_out = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .arg("--vault")
        .arg(&vault)
        .args(["links", "-p", "notes/ShortAlias.md", "--json"])
        .output()
        .unwrap();
    assert_eq!(links_out.status.code(), Some(0));

    let backlinks_out = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .arg("--vault")
        .arg(&vault)
        .args(["backlinks", "-p", "Systems.md", "counts"])
        .output()
        .unwrap();
    assert_eq!(backlinks_out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&backlinks_out.stdout).contains("notes/ShortAlias.md\t1"));

    let link_preview = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .arg("--vault")
        .arg(&vault)
        .args(["link", "-p", "notes/ShortAlias.md", "--json"])
        .output()
        .unwrap();
    assert_eq!(link_preview.status.code(), Some(0));

    // 7. `cnx append -p`, `cnx cap -p`, `cnx open -p --dry-run-uri`
    let append_out = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .arg("--vault")
        .arg(&vault)
        .args([
            "append",
            "-p",
            "notes/ShortAlias.md",
            "Appended via -p",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(append_out.status.code(), Some(0));

    let cap_out = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .arg("--vault")
        .arg(&vault)
        .args([
            "cap",
            "-p",
            "notes/QuickCap.md",
            "Captured via -p",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(cap_out.status.code(), Some(0));
    assert_eq!(
        fs::read_to_string(vault.join("notes/QuickCap.md")).unwrap(),
        "Captured via -p\n"
    );

    let open_out = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_BIN", dir.path().join("missing-obsidian.com"))
        .arg("--vault")
        .arg(&vault)
        .args([
            "open",
            "-p",
            "notes/ShortAlias.md",
            "--dry-run-uri",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(open_out.status.code(), Some(0));
    let open_json: serde_json::Value = serde_json::from_slice(&open_out.stdout).unwrap();
    assert_eq!(open_json["data"]["target_rel_path"], "notes/ShortAlias.md");
}

#[test]
fn cli_review_hardening_bare_word_safety_json_envelopes_ansi_sanitization_and_stale_active() {
    let dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let cfg_dir = TempDir::new().unwrap();
    let vault = dir.path().join("safe-vault");
    fs::create_dir_all(&vault).unwrap();

    // 1. `cnx init force` / `cnx init active` must treat bare words as target directory paths,
    //    NOT coerce them into `--force` / `--active` flags on the current directory.
    for sub in ["force", "active"] {
        let out = Command::new(cnx_bin())
            .current_dir(&vault)
            .env("CNX_CACHE_DIR", cache_dir.path())
            .env("XDG_CONFIG_HOME", cfg_dir.path())
            .env("CNX_OBSIDIAN_CONFIG", "")
            .args(["init", sub])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0));
        assert!(
            vault
                .join(sub)
                .join(".agents/config/cognexus/config.toml")
                .is_file(),
            "`cnx init {sub}` must initialize ./{sub} rather than coercing to --{sub}"
        );
        assert!(
            !vault.join(".agents/config/cognexus/config.toml").is_file(),
            "`cnx init {sub}` must not initialize the parent cwd"
        );
        fs::remove_dir_all(vault.join(sub)).unwrap();
    }
    assert!(
        !cfg_dir.path().join("cnx/state.toml").exists(),
        "`cnx init active` must not write global active vault state"
    );

    // Properly initialize vault
    let init_ok = Command::new(cnx_bin())
        .current_dir(&vault)
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("XDG_CONFIG_HOME", cfg_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .args(["init", "--active"])
        .output()
        .unwrap();
    assert_eq!(init_ok.status.code(), Some(0));

    // 2. `cnx append file=Note inline` treats `inline` as literal content, not `--inline` flag.
    fs::write(vault.join("Note.md"), "Line 1\n").unwrap();
    let app_out = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .arg("--vault")
        .arg(&vault)
        .args(["append", "file=Note", "inline"])
        .output()
        .unwrap();
    assert_eq!(app_out.status.code(), Some(0));
    assert_eq!(
        fs::read_to_string(vault.join("Note.md")).unwrap(),
        "Line 1\ninline\n"
    );

    // 3. `cnx vault info=bogus --json` returns structured JSON error (ok: false).
    let bogus_info = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .arg("--vault")
        .arg(&vault)
        .args(["vault", "info=bogus", "--json"])
        .output()
        .unwrap();
    assert_ne!(bogus_info.status.code(), Some(0));
    let bogus_json: serde_json::Value = serde_json::from_slice(&bogus_info.stdout).unwrap();
    assert_eq!(bogus_json["ok"], false);

    // 4. `cnx unresolved --json` exposes `{ total_distinct, items }` with ANSI sanitization in human output only.
    fs::write(
        vault.join("Escapes.md"),
        "---\ndescription: \"Danger \\u001b[31mRED\\u001b[0m text\"\n---\nLinks [[MissingOne]].\n",
    )
    .unwrap();
    let unr_out = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .arg("--vault")
        .arg(&vault)
        .args(["unresolved", "--sync", "--json"])
        .output()
        .unwrap();
    assert_eq!(unr_out.status.code(), Some(0));
    let unr_json: serde_json::Value = serde_json::from_slice(&unr_out.stdout).unwrap();
    assert_eq!(unr_json["data"]["total_distinct"], 1);
    assert_eq!(unr_json["data"]["items"][0]["target"], "MissingOne");

    let human_get = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .arg("--vault")
        .arg(&vault)
        .args(["get", "Escapes"])
        .output()
        .unwrap();
    assert_eq!(human_get.status.code(), Some(0));
    let human_stdout = String::from_utf8_lossy(&human_get.stdout);
    assert!(
        !human_stdout.contains('\x1b'),
        "human CLI output must sanitize ANSI escape sequences: {human_stdout:?}"
    );
    assert!(human_stdout.contains("Danger"));

    // 5. Deleting active vault directory lets `cnx active` report missing gracefully instead of erroring.
    fs::remove_dir_all(&vault).unwrap();
    let stale_active = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("XDG_CONFIG_HOME", cfg_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .args(["active", "--json"])
        .output()
        .unwrap();
    assert_eq!(stale_active.status.code(), Some(0));
    let stale_json: serde_json::Value = serde_json::from_slice(&stale_active.stdout).unwrap();
    assert!(stale_json["data"]["active_vault"].is_null());
    assert!(
        stale_json["data"]["stale_active_path"]
            .as_str()
            .is_some_and(|s| s.contains("safe-vault"))
    );
}

#[test]
fn no_sync_flag_refuses_cold_initialization_and_config_reports_winning_manifest() {
    let tmp = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let vault = tmp.path().join("cold-vault");
    fs::create_dir_all(&vault).unwrap();
    fs::write(
        vault.join(".cnx.toml"),
        "schema_version = 1\nvisibility = \"private\"\nindex_roots = [\".\"]\nwrite_roots = [\".\"]\n",
    )
    .unwrap();
    fs::write(vault.join("Concept.md"), "Cold note body.\n").unwrap();

    // 1. `cnx config --json` reports `.cnx.toml` as the winning `manifest_path`.
    let cfg_out = Command::new(cnx_bin())
        .env("CNX_CACHE_DIR", cache_dir.path())
        .env("CNX_OBSIDIAN_CONFIG", "")
        .arg("--vault")
        .arg(&vault)
        .args(["config", "--json"])
        .output()
        .unwrap();
    assert_eq!(cfg_out.status.code(), Some(0));
    let cfg_json: serde_json::Value = serde_json::from_slice(&cfg_out.stdout).unwrap();
    assert_eq!(cfg_json["data"]["manifest_path"], ".cnx.toml");
    let vault_id = cfg_json["data"]["vault_id"].as_str().unwrap();
    let sqlite_path = cache_dir.path().join(vault_id).join("index.sqlite3");
    assert!(!sqlite_path.exists());

    // 2. `cnx search --no-sync` and `cnx doctor --no-sync` on an unindexed vault fail immediately
    //    with `index_not_initialized` without creating `index.sqlite3`.
    for args in [
        &["search", "Cold", "--no-sync", "--json"][..],
        &["doctor", "--no-sync", "--json"][..],
    ] {
        let out = Command::new(cnx_bin())
            .env("CNX_CACHE_DIR", cache_dir.path())
            .env("CNX_OBSIDIAN_CONFIG", "")
            .arg("--vault")
            .arg(&vault)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "args={args:?}");
        let err_json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(err_json["ok"], false);
        assert_eq!(err_json["error_code"], "index_not_initialized");
        assert!(
            !sqlite_path.exists(),
            "--no-sync must not create SQLite DB on cold vault"
        );
    }
}
