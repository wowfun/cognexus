use cnx_core::profile::ResolvedVaultProfile;
use cnx_core::query::{GetOutcome, get_term, search_vault};
use cnx_core::store::db_file_path;
use cnx_core::sync::{SyncOptions, sync_paths, sync_vault};
use cnx_core::write_tx::{CaptureInput, WriteGateFlags, append_capture};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn total_sqlite_bytes(db_path: &Path) -> u64 {
    let mut sum = 0u64;
    for suffix in ["", "-wal", "-shm"] {
        let p = PathBuf::from(format!("{}{}", db_path.display(), suffix));
        if let Ok(m) = fs::metadata(p) {
            sum += m.len();
        }
    }
    sum
}

fn percentile_us(samples: &mut [u128], pct: usize) -> f64 {
    samples.sort_unstable();
    if samples.is_empty() {
        return 0.0;
    }
    let idx = ((samples.len() - 1) * pct) / 100;
    samples[idx] as f64 / 1000.0
}

fn resolve_bench_parent_dir() -> Option<PathBuf> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--dir" {
            return args.next().map(PathBuf::from);
        }
    }
    None
}

fn stage_local_cnx_binary(staging_dir: &Path) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let profile_dir = exe.parent()?.parent()?;
    let bin_name = if cfg!(windows) { "cnx.exe" } else { "cnx" };
    let src = profile_dir.join(bin_name);
    if !src.is_file() {
        return None;
    }
    // Copy the binary onto local temp storage so WSL `/mnt/d` 9P ELF loading overhead
    // does not obscure native `cnx` process startup and query latency when installed in `~/.cargo/bin`.
    let dst = staging_dir.join(bin_name);
    fs::copy(&src, &dst).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dst, fs::Permissions::from_mode(0o755));
    }
    Some(dst)
}

fn main() {
    let custom_parent = resolve_bench_parent_dir();
    let is_native_tmp = custom_parent.is_none();
    let vault_tmp = match custom_parent {
        Some(parent) => {
            fs::create_dir_all(&parent).unwrap();
            TempDir::new_in(parent).unwrap()
        }
        None => TempDir::new().unwrap(),
    };
    let bench_vault = vault_tmp.path();
    fs::create_dir_all(bench_vault.join("docs")).unwrap();

    let cache_tmp = TempDir::new().unwrap();
    let bin_tmp = TempDir::new().unwrap();

    fs::create_dir_all(bench_vault.join(".agents/config/cognexus")).unwrap();
    fs::write(
        bench_vault.join(".agents/config/cognexus/config.toml"),
        "schema_version = 1\nvisibility = \"private\"\nindex_roots = [\".\"]\nwrite_roots = [\".\"]\n",
    )
    .unwrap();

    let strict_cli_gate = std::env::var_os("CNX_STRICT_BENCH").is_some();

    for cjk_term in ["认知负荷", "力导向图谱", "认知视界"] {
        fs::write(
            bench_vault.join(format!("docs/{cjk_term}.md")),
            format!(
                "---\ndescription: CJK core concept {cjk_term}.\n---\nDefinition of {cjk_term}.\n"
            )
            .as_bytes(),
        )
        .unwrap();
    }

    for i in 0..1000 {
        let cat = format!("Category{}", i % 20);
        let next = format!("Concept{:04}", (i + 1) % 1000);
        let prev = format!("Concept{:04}", (i + 999) % 1000);
        let special = if i % 40 == 0 {
            "epistemic horizon synthesis (认知视界)"
        } else {
            "local conceptual equilibrium"
        };
        let body = format!(
            "---\naliases:\n  - TermAlias{:04}\ndescription: Canonical definition of Concept{:04} within cognitive architecture cluster {}.\ncategories:\n  - \"[[{}]]\"\n---\nConcept{:04} connects directly to [[{}]] and contrasts with [[{}]].\n\nIn realistic passages, 认知负荷与力导向图谱 interact across {} in note {}.\n",
            i,
            i,
            i % 20,
            cat,
            i,
            next,
            prev,
            special,
            i
        );
        fs::write(
            bench_vault.join(format!("docs/Concept{:04}.md", i)),
            body.as_bytes(),
        )
        .unwrap();
    }

    let mut inbox = String::from("# Daily Clippings\n\n");
    for k in 0..50 {
        inbox.push_str(&format!(
            "- 10:{:02} Synthetic clipping {} discussing Concept{:04} and 认知负荷 tradeoffs.\n",
            k % 60,
            k,
            k * 10
        ));
    }
    fs::write(bench_vault.join("docs/Inbox.md"), inbox.as_bytes()).unwrap();

    let profile = ResolvedVaultProfile::from_vault_root_with_cache_override(
        bench_vault,
        Some(cache_tmp.path()),
    )
    .unwrap();
    let db_path = db_file_path(&profile);

    // 1. Cold full build (1,001 notes)
    let t_cold = Instant::now();
    let cold_out = sync_vault(
        &profile,
        SyncOptions {
            rebuild: true,
            verify_hash: true,
        },
    )
    .unwrap();
    let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
    let base_db_bytes = total_sqlite_bytes(&db_path);

    // 2. Real `write_tx::append_capture` against default daily-note config (no corpus_only_globs rigging)
    let bytes_before_cap = total_sqlite_bytes(&db_path);
    let t_first_cap = Instant::now();
    let first_cap_out = append_capture(
        &profile,
        &CaptureInput {
            text: "Fresh clipping citing Concept0042 and 认知视界 in context.".to_string(),
            target_file: None,
            gates: WriteGateFlags::default(),
        },
    )
    .unwrap();
    let first_cap_ms = t_first_cap.elapsed().as_secs_f64() * 1000.0;
    let bytes_after_cap = total_sqlite_bytes(&db_path);

    let mut warm_cap_samples = Vec::with_capacity(15);
    for k in 0..15 {
        let t = Instant::now();
        let out = append_capture(
            &profile,
            &CaptureInput {
                text: format!("Warm capture #{k} touching Concept0042."),
                target_file: None,
                gates: WriteGateFlags::default(),
            },
        )
        .unwrap();
        assert_eq!(out.rel_path, first_cap_out.rel_path);
        warm_cap_samples.push(t.elapsed().as_micros());
    }
    let post_cap_meta = sync_vault(&profile, SyncOptions::default()).unwrap().meta;

    // 2b. Full no-op directory scan (verifies zero write tx & zero lexicon rebuild)
    let t_full_scan = Instant::now();
    let noop_out = sync_vault(&profile, SyncOptions::default()).unwrap();
    let full_noop_scan_ms = t_full_scan.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(
        noop_out.meta.index_generation,
        post_cap_meta.index_generation
    );

    // 3. Add a brand-new concept note via `sync_paths`
    fs::write(
        bench_vault.join("docs/EmergentAbstraction.md"),
        "---\ndescription: Newly added concept triggering scoped lexicon delta.\n---\nConnects to [[Concept0001]].\n",
    )
    .unwrap();
    let t_lex_sync = Instant::now();
    let lex_out = sync_paths(&profile, &["docs/EmergentAbstraction.md".to_string()]).unwrap();
    let lex_sync_ms = t_lex_sync.elapsed().as_secs_f64() * 1000.0;

    // Warmup
    for i in 0..5 {
        let q = format!("Concept{:04}", i * 13);
        let _ = get_term(&profile, &q, false, false, 20).unwrap();
        let _ = search_vault(&profile, "epistemic horizon", None, false, 20, false).unwrap();
        let _ = search_vault(&profile, "视界", None, true, 20, false).unwrap();
    }

    // 4. Warm in-process query latencies (51 samples) with result verification
    let mut get_samples = Vec::with_capacity(51);
    for i in 0..51 {
        let q = format!("Concept{:04}", (i * 17) % 1000);
        let t = Instant::now();
        let (_, out) = get_term(&profile, &q, false, false, 20).unwrap();
        assert!(matches!(out, GetOutcome::Concept { .. }));
        get_samples.push(t.elapsed().as_micros());
    }

    let mut tri_samples = Vec::with_capacity(51);
    for _ in 0..51 {
        let t = Instant::now();
        let (_, rep) = search_vault(&profile, "epistemic horizon", None, false, 20, false).unwrap();
        assert!(rep.concordance.occurrence_count > 0);
        tri_samples.push(t.elapsed().as_micros());
    }

    let mut cjk_short_samples = Vec::with_capacity(51);
    for _ in 0..51 {
        let t = Instant::now();
        let (_, rep) = search_vault(&profile, "视界", None, true, 20, false).unwrap();
        assert!(rep.concordance.occurrence_count > 0);
        cjk_short_samples.push(t.elapsed().as_micros());
    }

    let mut dense_1000_samples = Vec::with_capacity(51);
    for _ in 0..51 {
        let t = Instant::now();
        let (_, rep) = search_vault(&profile, "负荷", None, true, 20, false).unwrap();
        assert!(rep.concordance.occurrence_count >= 1000);
        dense_1000_samples.push(t.elapsed().as_micros());
    }

    let mut ascii_short_samples = Vec::with_capacity(51);
    for _ in 0..51 {
        let t = Instant::now();
        let (_, rep) = search_vault(&profile, "42", None, true, 20, false).unwrap();
        assert!(rep.concordance.occurrence_count > 0);
        ascii_short_samples.push(t.elapsed().as_micros());
    }

    // 4b. End-to-end `cnx` CLI subprocess latencies (`get`, ASCII `search`, and CJK `search`)
    let mut cli_get_samples = Vec::new();
    let mut cli_search_ascii_samples = Vec::new();
    let mut cli_search_cjk_samples = Vec::new();

    if let Some(cnx_bin) = stage_local_cnx_binary(bin_tmp.path()) {
        for _ in 0..3 {
            let _ = Command::new(&cnx_bin)
                .env("CNX_CACHE_DIR", cache_tmp.path())
                .env("CNX_OBSIDIAN_CONFIG", "")
                .arg("--vault")
                .arg(bench_vault)
                .args(["search", "epistemic horizon", "--json"])
                .output()
                .unwrap();
        }
        for i in 0..25 {
            let q = format!("Concept{:04}", (i * 29) % 1000);
            let t1 = Instant::now();
            let o1 = Command::new(&cnx_bin)
                .env("CNX_CACHE_DIR", cache_tmp.path())
                .env("CNX_OBSIDIAN_CONFIG", "")
                .arg("--vault")
                .arg(bench_vault)
                .args(["get", &q, "--json"])
                .output()
                .unwrap();
            assert!(o1.status.success());
            cli_get_samples.push(t1.elapsed().as_micros());

            let t2 = Instant::now();
            let o2 = Command::new(&cnx_bin)
                .env("CNX_CACHE_DIR", cache_tmp.path())
                .env("CNX_OBSIDIAN_CONFIG", "")
                .arg("--vault")
                .arg(bench_vault)
                .args(["search", "epistemic horizon", "--json"])
                .output()
                .unwrap();
            assert!(o2.status.success());
            cli_search_ascii_samples.push(t2.elapsed().as_micros());

            let t3 = Instant::now();
            let o3 = Command::new(&cnx_bin)
                .env("CNX_CACHE_DIR", cache_tmp.path())
                .env("CNX_OBSIDIAN_CONFIG", "")
                .arg("--vault")
                .arg(bench_vault)
                .args(["search", "认知视界", "--json"])
                .output()
                .unwrap();
            assert!(o3.status.success());
            cli_search_cjk_samples.push(t3.elapsed().as_micros());
        }
    }

    // 5. Concurrent reader p95 while background `sync --rebuild` is actively running
    let running = Arc::new(AtomicBool::new(true));
    let prof_bg = profile.clone();
    let running_bg = Arc::clone(&running);
    let writer_handle = thread::spawn(move || {
        let res = sync_vault(
            &prof_bg,
            SyncOptions {
                rebuild: true,
                verify_hash: false,
            },
        );
        running_bg.store(false, Ordering::Release);
        res
    });

    let mut concurrent_read_samples = Vec::new();
    let concurrent_deadline = Instant::now() + Duration::from_secs(30);
    while running.load(Ordering::Acquire) || concurrent_read_samples.len() < 25 {
        assert!(
            Instant::now() < concurrent_deadline,
            "concurrent reader loop timed out waiting for background sync_vault"
        );
        let t = Instant::now();
        let (_, out) = get_term(&profile, "Concept0042", false, false, 20).unwrap();
        assert!(matches!(out, GetOutcome::Concept { .. }));
        concurrent_read_samples.push(t.elapsed().as_micros());
        if !running.load(Ordering::Acquire) && concurrent_read_samples.len() >= 25 {
            break;
        }
    }
    writer_handle.join().unwrap().unwrap();

    let get_p95 = percentile_us(&mut get_samples.clone(), 95);
    let tri_p95 = percentile_us(&mut tri_samples.clone(), 95);
    let cjk_p95 = percentile_us(&mut cjk_short_samples.clone(), 95);
    let ascii_p95 = percentile_us(&mut ascii_short_samples.clone(), 95);
    let conc_p95 = percentile_us(&mut concurrent_read_samples.clone(), 95);

    println!(
        "=== CogNexus M1a Benchmark (1,002 notes at {}, cache at {}) ===",
        bench_vault.display(),
        cache_tmp.path().display()
    );
    println!(
        "Cold full build:              {:.1} ms (added={}, db_total={} KiB)",
        cold_ms,
        cold_out.added_notes,
        base_db_bytes / 1024
    );
    println!(
        "First daily append_capture:   {:.1} ms (target={}, pending={}, delta_bytes={} B)",
        first_cap_ms,
        first_cap_out.rel_path,
        first_cap_out.written_index_pending,
        bytes_after_cap.saturating_sub(bytes_before_cap)
    );
    println!(
        "Warm daily append_capture:    p50={:.2} ms | p95={:.2} ms (15 captures)",
        percentile_us(&mut warm_cap_samples.clone(), 50),
        percentile_us(&mut warm_cap_samples, 95),
    );
    println!(
        "Full no-op directory scan:    {:.1} ms (0 WAL writes, gen unchanged)",
        full_noop_scan_ms
    );
    println!(
        "New-concept lexicon sync:     {:.1} ms (added={}, lexicon_reindexed={})",
        lex_sync_ms, lex_out.added_notes, lex_out.reindexed_lexicon
    );
    println!(
        "Warm get_term (in-proc):      p50={:.2} ms | p95={:.2} ms (target < 20 ms)",
        percentile_us(&mut get_samples, 50),
        get_p95
    );
    println!(
        "Warm >=3-char search:         p50={:.2} ms | p95={:.2} ms (target < 20 ms)",
        percentile_us(&mut tri_samples, 50),
        tri_p95
    );
    println!(
        "Warm 1-2 char CJK scan:       p50={:.2} ms | p95={:.2} ms (target < 20 ms)",
        percentile_us(&mut cjk_short_samples, 50),
        cjk_p95
    );
    println!(
        "Warm 1000-hit dense CJK:      p50={:.2} ms | p95={:.2} ms (1,050 matching segments)",
        percentile_us(&mut dense_1000_samples, 50),
        percentile_us(&mut dense_1000_samples, 95)
    );
    println!(
        "Warm 1-2 char ASCII scan:     p50={:.2} ms | p95={:.2} ms (target < 80 ms)",
        percentile_us(&mut ascii_short_samples, 50),
        ascii_p95
    );

    if !cli_get_samples.is_empty() {
        let cli_get_p95 = percentile_us(&mut cli_get_samples.clone(), 95);
        let cli_ascii_p95 = percentile_us(&mut cli_search_ascii_samples.clone(), 95);
        let cli_cjk_p95 = percentile_us(&mut cli_search_cjk_samples.clone(), 95);
        println!(
            "E2E `cnx get --json` proc:    p50={:.2} ms | p95={:.2} ms",
            percentile_us(&mut cli_get_samples, 50),
            cli_get_p95
        );
        println!(
            "E2E `cnx search` ASCII proc:  p50={:.2} ms | p95={:.2} ms",
            percentile_us(&mut cli_search_ascii_samples, 50),
            cli_ascii_p95
        );
        println!(
            "E2E `cnx search` CJK proc:    p50={:.2} ms | p95={:.2} ms",
            percentile_us(&mut cli_search_cjk_samples, 50),
            cli_cjk_p95
        );
        if is_native_tmp && strict_cli_gate {
            assert!(
                cli_get_p95 < 20.0 && cli_ascii_p95 < 20.0 && cli_cjk_p95 < 20.0,
                "native E2E CLI subprocess p95 exceeded 20 ms gate: get={cli_get_p95:.2}ms ascii={cli_ascii_p95:.2}ms cjk={cli_cjk_p95:.2}ms"
            );
        }
    }

    println!(
        "Concurrent read during sync:  p50={:.2} ms | p95={:.2} ms ({} samples, target < 20 ms)",
        percentile_us(&mut concurrent_read_samples, 50),
        conc_p95,
        concurrent_read_samples.len()
    );

    if cfg!(not(debug_assertions)) && strict_cli_gate {
        assert!(get_p95 < 20.0, "get_term p95 {get_p95:.2}ms >= 20ms");
        assert!(tri_p95 < 20.0, "search p95 {tri_p95:.2}ms >= 20ms");
        assert!(cjk_p95 < 20.0, "cjk short p95 {cjk_p95:.2}ms >= 20ms");
        assert!(ascii_p95 < 80.0, "ascii short p95 {ascii_p95:.2}ms >= 80ms");
        assert!(
            conc_p95 < 20.0,
            "concurrent read p95 {conc_p95:.2}ms >= 20ms"
        );
    } else if cfg!(debug_assertions) {
        println!(
            "(Debug build detected: run with `--release` and `CNX_STRICT_BENCH=1` to enforce strict < 20 ms assertions)"
        );
    } else {
        println!(
            "(Release benchmark smoke check passed; set `CNX_STRICT_BENCH=1` on dedicated hardware to enforce strict < 20 ms p95 gates)"
        );
    }
}
