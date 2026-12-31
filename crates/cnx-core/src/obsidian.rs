use crate::path_bridge::{canonical_vault_key, is_wsl_environment, to_windows_host_path};
use crate::profile::{ResolvedVaultProfile, obsidian_config_candidates, read_obsidian_registry};
use crate::query::{lookup_concept_ids_in_db, with_snapshot};
use crate::store::{SnapshotMeta, StoreError};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

static CACHED_DEFAULT_OBSIDIAN_BIN: OnceLock<Option<PathBuf>> = OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObsidianBridgeState {
    NotInstalled,
    CliDisabled,
    Starting,
    Succeeded,
    ExecFailed,
    TimeoutOutcomeUnknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsidianBridgeOutcome {
    pub state: ObsidianBridgeState,
    pub bound_vault_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_rel_path: Option<String>,
    pub used_uri_fallback: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    #[serde(skip)]
    pub snapshot_meta: Option<SnapshotMeta>,
}

#[derive(Debug, thiserror::Error)]
pub enum ObsidianBridgeError {
    #[error("Open '{path}' as a vault in Obsidian, then try again.")]
    VaultNotRegistered { path: String },
    #[error("no concept note matched '{query}'")]
    NoteNotFound { query: String },
    #[error("ambiguous concept '{query}' matches multiple notes: {}", candidates.join(", "))]
    AmbiguousNote {
        query: String,
        candidates: Vec<String>,
    },
    #[error(
        "refusing explicit vault argument '{provided}' that conflicts with active vault '{expected}'"
    )]
    ConflictingVaultArg { provided: String, expected: String },
    #[error(
        "URI fallback is restricted strictly to idempotent `open` navigation (got '{command}')"
    )]
    NonIdempotentUriFallback { command: String },
    #[error("{0}")]
    Store(#[from] StoreError),
}

impl ObsidianBridgeError {
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::VaultNotRegistered { .. } => "obsidian_vault_not_registered",
            Self::NoteNotFound { .. } => "concept_not_found",
            Self::AmbiguousNote { .. } => "ambiguous_concept",
            Self::ConflictingVaultArg { .. } => "conflicting_vault_argument",
            Self::NonIdempotentUriFallback { .. } => "non_idempotent_uri_fallback",
            Self::Store(s) => s.error_code(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ObsidianRunnerOptions {
    pub binary_override: Option<PathBuf>,
    pub timeout: Duration,
    pub allow_uri_fallback: bool,
    /// When false (e.g. headless tests or `--dry-run-uri`), computes and returns the fallback URI
    /// without spawning an OS desktop URL handler.
    pub launch_uri_with_os: bool,
    /// When true (`--dry-run-uri`), skips invoking the `Obsidian.com` CLI completely and returns
    /// the resolved `obsidian://open?path=...` URI directly from the local index.
    pub dry_run_uri: bool,
}

impl Default for ObsidianRunnerOptions {
    fn default() -> Self {
        Self {
            binary_override: std::env::var_os("CNX_OBSIDIAN_BIN")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            timeout: Duration::from_millis(4_000),
            allow_uri_fallback: true,
            launch_uri_with_os: true,
            dry_run_uri: false,
        }
    }
}

/// Formats the host-native vault or note path for `Obsidian.com` and `obsidian://open?path=...`
/// (translating WSL `/mnt/<drive>/...` mounts to `D:\...` Windows paths automatically).
pub(crate) fn host_obsidian_path(path: &Path) -> String {
    to_windows_host_path(path).unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// Extracts the vault folder name passed as `vault=<name>` to `Obsidian.com` CLI.
pub(crate) fn vault_cli_name(vault_root: &Path) -> String {
    vault_root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| host_obsidian_path(vault_root))
}

/// Builds a vault-unambiguous `obsidian://open?path=<encoded_full_path>` URI so identically
/// named files across different vaults can never cross-open.
pub(crate) fn build_obsidian_open_uri(abs_note_path: &Path) -> String {
    let host_path = host_obsidian_path(abs_note_path);
    format!(
        "obsidian://open?path={}",
        percent_encode_uri_component(&host_path)
    )
}

/// Opens a resolved concept note in Obsidian, placing `vault=<name>` first, passing
/// `open path=<vault_rel_path>`, and falling back to `obsidian://open?path=...` ONLY for
/// idempotent navigation when the CLI binary is unavailable or disabled.
pub fn open_note_in_obsidian(
    profile: &ResolvedVaultProfile,
    term_or_path: &str,
    opts: &ObsidianRunnerOptions,
) -> Result<ObsidianBridgeOutcome, ObsidianBridgeError> {
    let (meta, matches) = with_snapshot(profile, false, |conn, _| {
        Ok(lookup_concept_ids_in_db(conn, term_or_path)?)
    })?;
    let snapshot_meta = Some(meta);
    if matches.is_empty() {
        return Err(ObsidianBridgeError::NoteNotFound {
            query: term_or_path.to_string(),
        });
    }
    if matches.len() > 1 {
        return Err(ObsidianBridgeError::AmbiguousNote {
            query: term_or_path.to_string(),
            candidates: matches,
        });
    }

    let rel_path = matches.into_iter().next().unwrap();
    let abs_note = profile.vault_root.join(&rel_path);
    let uri = build_obsidian_open_uri(&abs_note);
    let bound_vault = host_obsidian_path(&profile.vault_root);

    if opts.dry_run_uri {
        return Ok(ObsidianBridgeOutcome {
            state: ObsidianBridgeState::Succeeded,
            bound_vault_path: bound_vault,
            target_rel_path: Some(rel_path),
            used_uri_fallback: true,
            uri: Some(uri),
            exit_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
            snapshot_meta,
        });
    }

    let not_registered = || ObsidianBridgeError::VaultNotRegistered {
        path: bound_vault.clone(),
    };
    // A CogNexus vault can exist without being known to Obsidian. Dispatching a URI
    // would only acknowledge OS handoff and leave the user with a native error dialog.
    let mut target = vault_cli_name(&profile.vault_root);
    if opts.launch_uri_with_os
        && let Some(registry) = read_obsidian_registry(&obsidian_config_candidates())
    {
        let entry = registry
            .iter()
            .find(|entry| {
                entry.exists && canonical_vault_key(&entry.host_path) == profile.canonical_key
            })
            .ok_or_else(not_registered)?;
        if entry.name != target
            || registry
                .iter()
                .any(|other| other.id != entry.id && other.name.eq_ignore_ascii_case(&entry.name))
        {
            target = entry.id.clone();
        }
    }
    let args = [
        format!("vault={target}"),
        "open".to_string(),
        format!("path={rel_path}"),
    ];
    let mut cli_out =
        run_obsidian_command(bound_vault.clone(), Some(&profile.vault_root), &args, opts);
    // Obsidian.com also reports this on stdout with exit code 0 for stale registrations.
    if [&cli_out.stdout, &cli_out.stderr].iter().any(|out| {
        out.lines().any(|line| {
            line.trim()
                .trim_end_matches('.')
                .eq_ignore_ascii_case("Vault not found")
        })
    }) {
        return Err(not_registered());
    }
    cli_out.target_rel_path = Some(rel_path);
    cli_out.snapshot_meta = snapshot_meta;

    // URI fallback is strictly restricted to idempotent `open` when CLI is absent, disabled
    // (including localized non-English "CLI disabled" stderr classified as `ExecFailed`),
    // or failed to execute — never on `TimeoutOutcomeUnknown`.
    if opts.allow_uri_fallback
        && matches!(
            cli_out.state,
            ObsidianBridgeState::NotInstalled
                | ObsidianBridgeState::CliDisabled
                | ObsidianBridgeState::ExecFailed
        )
    {
        cli_out.uri = Some(uri.clone());
        cli_out.bound_vault_path = bound_vault;
        if opts.launch_uri_with_os {
            match try_launch_os_uri(&uri) {
                Ok(()) => {
                    cli_out.used_uri_fallback = true;
                }
                Err(launch_err) => {
                    cli_out.used_uri_fallback = false;
                    if !cli_out.stderr.is_empty() && !cli_out.stderr.ends_with('\n') {
                        cli_out.stderr.push('\n');
                    }
                    cli_out
                        .stderr
                        .push_str(&format!("URI fallback launch failed: {launch_err}"));
                }
            }
        } else {
            cli_out.used_uri_fallback = true;
        }
    } else if cli_out.uri.is_none() {
        cli_out.uri = Some(uri);
    }

    Ok(cli_out)
}

/// Returns true when the Obsidian CLI subcommand is inherently global and does not target a
/// single vault (e.g. `vaults`, `version`, `help`).
pub fn is_global_obsidian_command(args: &[String]) -> bool {
    matches!(
        args.iter()
            .find(|a| !a.starts_with("vault="))
            .map(String::as_str),
        Some("vaults" | "version" | "help")
    )
}

/// Executes an explicit vault-bound `Obsidian.com` CLI command (`cnx ob <args...>`), always
/// placing `vault=<vault_name>` FIRST and setting `current_dir` to `profile.vault_root`.
/// Never falls back to `obsidian://` URIs and never replays commands after `TimeoutOutcomeUnknown`.
pub fn exec_obsidian_cli(
    profile: &ResolvedVaultProfile,
    user_args: &[String],
    opts: &ObsidianRunnerOptions,
) -> Result<ObsidianBridgeOutcome, ObsidianBridgeError> {
    let bound_vault = host_obsidian_path(&profile.vault_root);
    let vault_name = vault_cli_name(&profile.vault_root);
    let expected_vault_arg = format!("vault={vault_name}");

    let mut remaining_args = Vec::with_capacity(user_args.len());
    for arg in user_args {
        if let Some(val) = arg.strip_prefix("vault=") {
            if val != vault_name
                && val != bound_vault
                && val != profile.vault_root.to_string_lossy()
            {
                return Err(ObsidianBridgeError::ConflictingVaultArg {
                    provided: val.to_string(),
                    expected: vault_name,
                });
            }
            continue;
        }
        remaining_args.push(arg.clone());
    }

    if opts.allow_uri_fallback && remaining_args.first().map(String::as_str) != Some("open") {
        let cmd = remaining_args
            .first()
            .cloned()
            .unwrap_or_else(|| "(empty)".to_string());
        return Err(ObsidianBridgeError::NonIdempotentUriFallback { command: cmd });
    }

    let mut final_args = Vec::with_capacity(remaining_args.len() + 1);
    final_args.push(expected_vault_arg);
    final_args.extend(remaining_args);

    Ok(run_obsidian_command(
        bound_vault,
        Some(profile.vault_root.as_path()),
        &final_args,
        opts,
    ))
}

/// Executes a vault-agnostic or user-targeted `Obsidian.com` CLI command (e.g. `cnx ob vaults`,
/// `cnx ob version`, or `cnx ob vault` invoked outside any configured vault). Any user-provided
/// `vault=<name>` argument is hoisted to position 0 as required by `Obsidian.com`.
pub fn exec_obsidian_cli_unbound(
    cwd: &Path,
    user_args: &[String],
    opts: &ObsidianRunnerOptions,
) -> Result<ObsidianBridgeOutcome, ObsidianBridgeError> {
    let mut explicit_vault_arg: Option<String> = None;
    let mut remaining_args = Vec::with_capacity(user_args.len());
    for arg in user_args {
        if let Some(val) = arg.strip_prefix("vault=") {
            if let Some(ref prev) = explicit_vault_arg
                && prev != val
            {
                return Err(ObsidianBridgeError::ConflictingVaultArg {
                    provided: val.to_string(),
                    expected: prev.clone(),
                });
            }
            explicit_vault_arg = Some(val.to_string());
            continue;
        }
        remaining_args.push(arg.clone());
    }

    if opts.allow_uri_fallback && remaining_args.first().map(String::as_str) != Some("open") {
        let cmd = remaining_args
            .first()
            .cloned()
            .unwrap_or_else(|| "(empty)".to_string());
        return Err(ObsidianBridgeError::NonIdempotentUriFallback { command: cmd });
    }

    let mut final_args =
        Vec::with_capacity(remaining_args.len() + usize::from(explicit_vault_arg.is_some()));
    if let Some(ref v) = explicit_vault_arg {
        final_args.push(format!("vault={v}"));
    }
    final_args.extend(remaining_args);

    let bound_vault = explicit_vault_arg.unwrap_or_default();
    Ok(run_obsidian_command(
        bound_vault,
        Some(cwd),
        &final_args,
        opts,
    ))
}

fn run_obsidian_command(
    bound_vault: String,
    cwd: Option<&Path>,
    final_args: &[String],
    opts: &ObsidianRunnerOptions,
) -> ObsidianBridgeOutcome {
    let make_outcome = |state: ObsidianBridgeState,
                        exit_code: Option<i32>,
                        stdout: String,
                        stderr: String| ObsidianBridgeOutcome {
        state,
        bound_vault_path: bound_vault.clone(),
        target_rel_path: None,
        used_uri_fallback: false,
        uri: None,
        exit_code,
        stdout,
        stderr,
        snapshot_meta: None,
    };

    let Some(bin_path) = resolve_obsidian_binary(opts) else {
        return make_outcome(
            ObsidianBridgeState::NotInstalled,
            None,
            String::new(),
            "Obsidian.com CLI redirector not found (set CNX_OBSIDIAN_BIN or enable Obsidian CLI)"
                .to_string(),
        );
    };

    let mut cmd = Command::new(&bin_path);
    cmd.args(final_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd
        && dir.is_dir()
    {
        cmd.current_dir(dir);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return make_outcome(
                ObsidianBridgeState::NotInstalled,
                None,
                String::new(),
                err.to_string(),
            );
        }
        Err(err) => {
            return make_outcome(
                ObsidianBridgeState::ExecFailed,
                None,
                String::new(),
                err.to_string(),
            );
        }
    };

    let stdout_rx = child.stdout.take().map(|mut out| {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            use std::io::Read;
            let mut buf = Vec::new();
            let _ = out.read_to_end(&mut buf);
            let _ = tx.send(buf);
        });
        rx
    });
    let stderr_rx = child.stderr.take().map(|mut err| {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            use std::io::Read;
            let mut buf = Vec::new();
            let _ = err.read_to_end(&mut buf);
            let _ = tx.send(buf);
        });
        rx
    });

    let finish_exited = |status: std::process::ExitStatus,
                         stdout_rx: Option<mpsc::Receiver<Vec<u8>>>,
                         stderr_rx: Option<mpsc::Receiver<Vec<u8>>>|
     -> ObsidianBridgeOutcome {
        // Bounded pipe drain prevents hanging if a detached GUI grandchild inherited stdio pipes.
        let pipe_grace = Duration::from_millis(200);
        let raw_out = stdout_rx
            .and_then(|rx| rx.recv_timeout(pipe_grace).ok())
            .unwrap_or_default();
        let raw_err = stderr_rx
            .and_then(|rx| rx.recv_timeout(pipe_grace).ok())
            .unwrap_or_default();
        let stdout = normalize_crlf(&String::from_utf8_lossy(&raw_out));
        let stderr = normalize_crlf(&String::from_utf8_lossy(&raw_err));
        let code = status.code();
        let state = classify_obsidian_process_output(status.success(), &stdout, &stderr);
        make_outcome(state, code, stdout, stderr)
    };

    let deadline = Instant::now() + opts.timeout;
    let mut poll_ms = 5u64;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return finish_exited(status, stdout_rx, stderr_rx);
            }
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    // Re-poll once immediately before killing so a scheduling delay between
                    // `try_wait()` and `Instant::now()` never misclassifies an exited child.
                    if let Ok(Some(status)) = child.try_wait() {
                        return finish_exited(status, stdout_rx, stderr_rx);
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    return make_outcome(
                        ObsidianBridgeState::TimeoutOutcomeUnknown,
                        None,
                        String::new(),
                        format!(
                            "timed out after {} ms waiting for Obsidian CLI response; command was not replayed",
                            opts.timeout.as_millis()
                        ),
                    );
                }
                let remaining = deadline.saturating_duration_since(now);
                thread::sleep(Duration::from_millis(poll_ms).min(remaining));
                poll_ms = (poll_ms * 2).min(50);
            }
            Err(err) => {
                return make_outcome(
                    ObsidianBridgeState::ExecFailed,
                    None,
                    String::new(),
                    err.to_string(),
                );
            }
        }
    }
}

pub fn classify_obsidian_process_output(
    success: bool,
    stdout: &str,
    stderr: &str,
) -> ObsidianBridgeState {
    let combined_lower = format!("{stdout}\n{stderr}").to_ascii_lowercase();
    if combined_lower.contains("cli is not enabled")
        || combined_lower.contains("command line interface is disabled")
        || combined_lower.contains("enable command line interface")
    {
        return ObsidianBridgeState::CliDisabled;
    }
    if success {
        if combined_lower.contains("starting obsidian")
            || combined_lower.contains("launching obsidian")
        {
            ObsidianBridgeState::Starting
        } else {
            ObsidianBridgeState::Succeeded
        }
    } else {
        ObsidianBridgeState::ExecFailed
    }
}

fn resolve_obsidian_binary(opts: &ObsidianRunnerOptions) -> Option<PathBuf> {
    if let Some(ref custom) = opts.binary_override {
        return custom.is_file().then(|| custom.clone());
    }
    CACHED_DEFAULT_OBSIDIAN_BIN
        .get_or_init(discover_default_obsidian_binary)
        .clone()
}

fn discover_default_obsidian_binary() -> Option<PathBuf> {
    if cfg!(target_os = "windows") {
        if let Some(local_app) = std::env::var_os("LOCALAPPDATA") {
            let cand = PathBuf::from(local_app)
                .join("Programs")
                .join("Obsidian")
                .join("Obsidian.com");
            if cand.is_file() {
                return Some(cand);
            }
        }
        let prog = PathBuf::from(r"C:\Program Files\Obsidian\Obsidian.com");
        if prog.is_file() {
            return Some(prog);
        }
        if let Some(path_var) = std::env::var_os("PATH") {
            let dirs: Vec<PathBuf> = std::env::split_paths(&path_var).collect();
            for candidate_name in ["Obsidian.com", "obsidian.cmd", "obsidian.bat"] {
                for dir in &dirs {
                    let cand = dir.join(candidate_name);
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
            }
        }
    } else if cfg!(target_os = "macos") {
        let mac_bin = PathBuf::from("/Applications/Obsidian.app/Contents/MacOS/obsidian");
        if mac_bin.is_file() {
            return Some(mac_bin);
        }
        if let Some(path_var) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let cand = dir.join("obsidian");
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    } else {
        if is_wsl_environment() {
            let wsl_prog = PathBuf::from("/mnt/c/Program Files/Obsidian/Obsidian.com");
            if wsl_prog.is_file() {
                return Some(wsl_prog);
            }
            if let Ok(entries) = std::fs::read_dir("/mnt/c/Users") {
                for e in entries.flatten() {
                    let cand = e
                        .path()
                        .join("AppData/Local/Programs/Obsidian/Obsidian.com");
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
            }
        }
        if let Some(path_var) = std::env::var_os("PATH") {
            let dirs: Vec<PathBuf> = std::env::split_paths(&path_var).collect();
            let names: &[&str] = if is_wsl_environment() {
                &["Obsidian.com", "obsidian.com", "obsidian"]
            } else {
                &["obsidian"]
            };
            for candidate_name in names {
                for dir in &dirs {
                    let cand = dir.join(candidate_name);
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
            }
        }
    }
    None
}

pub fn open_obsidian_vault_manager() -> Result<(), String> {
    try_launch_os_uri("obsidian://choose-vault")
}

fn try_launch_os_uri(uri: &str) -> Result<(), String> {
    if cfg!(target_os = "windows") {
        // Fast native Windows URI dispatch via `url.dll,FileProtocolHandler` (~15 ms vs ~500 ms PowerShell).
        if let Ok(status) = Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", uri])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            && status.success()
        {
            return Ok(());
        }
        let status = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!("Start-Process '{}'", uri.replace('\'', "''")),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| e.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("Start-Process exited with {status}"))
        }
    } else if cfg!(target_os = "macos") {
        let status = Command::new("open")
            .arg(uri)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| e.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("open exited with {status}"))
        }
    } else if is_wsl_environment() {
        if let Ok(status) = Command::new("wslview")
            .arg(uri)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            && status.success()
        {
            return Ok(());
        }
        for bin in ["/mnt/c/Windows/System32/rundll32.exe", "rundll32.exe"] {
            if let Ok(status) = Command::new(bin)
                .args(["url.dll,FileProtocolHandler", uri])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                && status.success()
            {
                return Ok(());
            }
        }
        let ps_path = [
            "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe",
            "powershell.exe",
        ];
        for bin in ps_path {
            if let Ok(status) = Command::new(bin)
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    &format!("Start-Process '{}'", uri.replace('\'', "''")),
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                && status.success()
            {
                return Ok(());
            }
        }
        Err("no working WSL URI launcher found (tried wslview, rundll32.exe, and Windows PowerShell Start-Process)".to_string())
    } else if std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
    {
        let status = Command::new("xdg-open")
            .arg(uri)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| e.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("xdg-open exited with {status}"))
        }
    } else {
        Err("no graphical desktop session available to open obsidian:// URI".to_string())
    }
}

fn normalize_crlf(s: &str) -> String {
    s.replace("\r\n", "\n")
}

fn percent_encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
