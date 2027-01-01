use cnx_core::obsidian::{
    ObsidianBridgeError, ObsidianBridgeState, ObsidianRunnerOptions, open_note_in_obsidian,
    open_obsidian_vault_manager,
};
use cnx_core::profile::{
    MANIFEST_REL_PATHS, ProfileError, ResolvedVaultProfile, VaultListItem, VaultVisibility,
    global_config_dir, global_state_path, list_available_vaults, read_active_vault,
    set_active_vault,
};
use cnx_core::query::{
    SwitcherNoteItem, SwitcherNotePreview, query_switcher_notes, query_switcher_preview,
};
use cnx_core::store::{SnapshotMeta, StoreError, atomic_write_bytes, now_epoch_ms};
use cnx_core::sync::{SyncOptions, sync_vault};
use cnx_core::write_tx::{
    CaptureInput, NewNoteInput, NoteChange, WriteError, WriteGateFlags, WriteNoteOutcome,
    append_capture, change_note, create_note, list_note_folders,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, RunEvent, Runtime, State, WindowEvent};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

pub const MAIN_WINDOW_LABEL: &str = "main";
pub const EVENT_WINDOW_SHOWN: &str = "cnx://window-shown";
pub const EVENT_OPEN_SETTINGS: &str = "cnx://open-settings";
pub const TRAY_ID: &str = "cnx-float-tray";
pub const TRAY_MENU_SHOW_ID: &str = "tray_show";
pub const TRAY_MENU_HIDE_ID: &str = "tray_hide";
pub const TRAY_MENU_SETTINGS_ID: &str = "tray_settings";
pub const TRAY_MENU_QUIT_ID: &str = "tray_quit";
pub const SHORTCUT_TOGGLE_WINDOW: &str = "toggle_window";
pub const SHORTCUT_CREATE_NOTE: &str = "create_note";
pub const SHORTCUT_QUICK_CAPTURE: &str = "quick_capture";
pub const SHORTCUT_OPEN_SETTINGS: &str = "open_settings";
pub const WEB_SEARCH_GOOGLE_ID: &str = "google";
pub const WEB_SEARCH_WIKIPEDIA_ID: &str = "wikipedia";
pub const WEB_SEARCH_GOOGLE_URL: &str = "https://www.google.com/search?q=%s";
pub const WEB_SEARCH_WIKIPEDIA_URL: &str = "https://en.wikipedia.org/wiki/Special:Search?search=%s";
pub const SWITCHER_MIN_WIDTH: f64 = 420.0;
pub const SWITCHER_MIN_HEIGHT: f64 = 56.0;
pub const SWITCHER_MAX_HEIGHT: f64 = 560.0;

pub fn clamp_switcher_window_height(height: f64) -> f64 {
    if !height.is_finite() {
        return SWITCHER_MIN_HEIGHT;
    }
    height
        .ceil()
        .clamp(SWITCHER_MIN_HEIGHT, SWITCHER_MAX_HEIGHT)
}

static CONFIG_PERSIST_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize)]
pub struct IpcError {
    pub code: String,
    pub message: String,
}

impl IpcError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for IpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl From<ProfileError> for IpcError {
    fn from(err: ProfileError) -> Self {
        Self::new(err.error_code(), err.to_string())
    }
}

impl From<StoreError> for IpcError {
    fn from(err: StoreError) -> Self {
        Self::new(err.error_code(), err.to_string())
    }
}

impl From<WriteError> for IpcError {
    fn from(err: WriteError) -> Self {
        Self::new(err.error_code(), err.to_string())
    }
}

impl From<ObsidianBridgeError> for IpcError {
    fn from(err: ObsidianBridgeError) -> Self {
        Self::new(err.error_code(), err.to_string())
    }
}

pub fn default_shortcut_bindings() -> BTreeMap<String, Option<String>> {
    BTreeMap::from([
        (
            SHORTCUT_TOGGLE_WINDOW.to_string(),
            Some("Alt+Space".to_string()),
        ),
        (
            SHORTCUT_CREATE_NOTE.to_string(),
            Some("Shift+Enter".to_string()),
        ),
        (
            SHORTCUT_QUICK_CAPTURE.to_string(),
            Some("Ctrl+Enter".to_string()),
        ),
        (
            SHORTCUT_OPEN_SETTINGS.to_string(),
            Some("Ctrl+,".to_string()),
        ),
    ])
}

pub fn normalize_shortcut_bindings(
    raw: &BTreeMap<String, Option<String>>,
) -> BTreeMap<String, Option<String>> {
    let mut merged = default_shortcut_bindings();
    for key in [
        SHORTCUT_TOGGLE_WINDOW,
        SHORTCUT_CREATE_NOTE,
        SHORTCUT_QUICK_CAPTURE,
        SHORTCUT_OPEN_SETTINGS,
    ] {
        if let Some(val) = raw.get(key) {
            let cleaned = val
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            merged.insert(key.to_string(), cleaned);
        }
    }
    merged
}

pub fn to_global_shortcut_accelerator(binding: &str) -> Result<String, IpcError> {
    let trimmed = binding.trim();
    if trimmed.is_empty() {
        return Err(IpcError::new(
            "invalid_shortcut",
            "Shortcut binding cannot be empty.",
        ));
    }

    let mut raw_tokens: Vec<String> = Vec::new();
    let mut start = 0;
    let bytes = trimmed.as_bytes();
    for (idx, &ch) in bytes.iter().enumerate() {
        if ch == b'+' {
            if idx > start {
                raw_tokens.push(trimmed[start..idx].trim().to_string());
            } else {
                raw_tokens.push("+".to_string());
            }
            start = idx + 1;
        }
    }
    if start < trimmed.len() {
        raw_tokens.push(trimmed[start..].trim().to_string());
    }

    let mut modifiers: Vec<&'static str> = Vec::new();
    let mut key_token: Option<String> = None;

    for token in raw_tokens.into_iter().filter(|t| !t.is_empty()) {
        match token.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => {
                if !modifiers.contains(&"Control") {
                    modifiers.push("Control");
                }
            }
            "alt" | "option" => {
                if !modifiers.contains(&"Alt") {
                    modifiers.push("Alt");
                }
            }
            "shift" => {
                if !modifiers.contains(&"Shift") {
                    modifiers.push("Shift");
                }
            }
            "meta" | "cmd" | "command" | "super" | "win" => {
                if !modifiers.contains(&"Super") {
                    modifiers.push("Super");
                }
            }
            "cmdorctrl" | "commandorcontrol" | "mod" => {
                #[cfg(target_os = "macos")]
                let m = "Super";
                #[cfg(not(target_os = "macos"))]
                let m = "Control";
                if !modifiers.contains(&m) {
                    modifiers.push(m);
                }
            }
            _ => {
                if key_token.is_some() {
                    return Err(IpcError::new(
                        "invalid_shortcut",
                        format!("Unsupported multi-key shortcut '{binding}'."),
                    ));
                }
                key_token = Some(token);
            }
        }
    }

    let key = key_token.ok_or_else(|| {
        IpcError::new(
            "invalid_shortcut",
            format!("Shortcut '{binding}' is missing a primary key."),
        )
    })?;

    let mapped_key = match key.as_str() {
        "," => "Comma".to_string(),
        "." => "Period".to_string(),
        "/" => "Slash".to_string(),
        ";" => "Semicolon".to_string(),
        "'" => "Quote".to_string(),
        "[" => "BracketLeft".to_string(),
        "]" => "BracketRight".to_string(),
        "\\" => "Backslash".to_string(),
        "-" => "Minus".to_string(),
        "=" | "+" => "Equal".to_string(),
        "`" => "Backquote".to_string(),
        other => match other.to_ascii_lowercase().as_str() {
            "space" => "Space".to_string(),
            "enter" | "return" => "Enter".to_string(),
            "tab" => "Tab".to_string(),
            "escape" | "esc" => "Escape".to_string(),
            "backspace" => "Backspace".to_string(),
            "delete" | "del" => "Delete".to_string(),
            "insert" | "ins" => "Insert".to_string(),
            "home" => "Home".to_string(),
            "end" => "End".to_string(),
            "pageup" => "PageUp".to_string(),
            "pagedown" => "PageDown".to_string(),
            "arrowup" | "up" => "ArrowUp".to_string(),
            "arrowdown" | "down" => "ArrowDown".to_string(),
            "arrowleft" | "left" => "ArrowLeft".to_string(),
            "arrowright" | "right" => "ArrowRight".to_string(),
            "comma" => "Comma".to_string(),
            "period" => "Period".to_string(),
            "slash" => "Slash".to_string(),
            "semicolon" => "Semicolon".to_string(),
            "quote" => "Quote".to_string(),
            "bracketleft" => "BracketLeft".to_string(),
            "bracketright" => "BracketRight".to_string(),
            "backslash" => "Backslash".to_string(),
            "minus" => "Minus".to_string(),
            "equal" | "plus" => "Equal".to_string(),
            "backquote" => "Backquote".to_string(),
            s if s.len() == 1 && s.as_bytes()[0].is_ascii_alphabetic() => {
                format!("Key{}", s.to_ascii_uppercase())
            }
            s if s.len() == 1 && s.as_bytes()[0].is_ascii_digit() => {
                format!("Digit{s}")
            }
            s if s.starts_with('f')
                && s[1..]
                    .parse::<u8>()
                    .is_ok_and(|num| (1..=24).contains(&num)) =>
            {
                s.to_ascii_uppercase()
            }
            _ => {
                return Err(IpcError::new(
                    "invalid_shortcut",
                    format!("Unsupported key '{other}' in shortcut '{binding}'."),
                ));
            }
        },
    };

    // Modifier order and spelling do not distinguish OS shortcuts.
    modifiers.sort_unstable();
    let mut parts: Vec<String> = modifiers.into_iter().map(str::to_string).collect();
    parts.push(mapped_key);
    Ok(parts.join("+"))
}

pub fn parse_global_shortcut(binding: &str) -> Result<Shortcut, IpcError> {
    let accel = to_global_shortcut_accelerator(binding)?;
    accel.parse::<Shortcut>().map_err(|err| {
        IpcError::new(
            "invalid_shortcut",
            format!("Invalid global shortcut '{binding}': {err}"),
        )
    })
}

pub fn validate_shortcut_bindings(
    shortcuts: &BTreeMap<String, Option<String>>,
) -> Result<BTreeMap<String, Option<String>>, IpcError> {
    let normalized = normalize_shortcut_bindings(shortcuts);
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    for (id, binding_opt) in &normalized {
        if let Some(binding) = binding_opt {
            let accel = to_global_shortcut_accelerator(binding)?;
            if id == SHORTCUT_TOGGLE_WINDOW {
                let _ = parse_global_shortcut(binding)?;
            }
            if let Some(existing) = seen.insert(accel, id.clone()) {
                return Err(IpcError::new(
                    "shortcut_conflict",
                    format!("Shortcut '{binding}' is already assigned to '{existing}'."),
                ));
            }
        }
    }
    Ok(normalized)
}

fn default_pinned() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WebSearchSource {
    pub id: String,
    pub name: String,
    pub url_template: String,
    #[serde(default)]
    pub builtin: bool,
}

pub fn default_web_search_sources() -> Vec<WebSearchSource> {
    vec![
        WebSearchSource {
            id: WEB_SEARCH_GOOGLE_ID.to_string(),
            name: "Google".to_string(),
            url_template: WEB_SEARCH_GOOGLE_URL.to_string(),
            builtin: true,
        },
        WebSearchSource {
            id: WEB_SEARCH_WIKIPEDIA_ID.to_string(),
            name: "Wikipedia".to_string(),
            url_template: WEB_SEARCH_WIKIPEDIA_URL.to_string(),
            builtin: true,
        },
    ]
}

fn default_web_search_selected_id() -> String {
    WEB_SEARCH_GOOGLE_ID.to_string()
}

pub fn validate_web_search_template(raw_template: &str) -> Result<String, IpcError> {
    let trimmed = raw_template.trim();
    if trimmed.is_empty() {
        return Err(IpcError::new(
            "invalid_web_search_url",
            "Enter a search URL template containing %s.",
        ));
    }
    if trimmed.len() > 1024 {
        return Err(IpcError::new(
            "invalid_web_search_url",
            "Search URL template must be 1024 characters or fewer.",
        ));
    }
    if trimmed.bytes().any(|b| b <= 0x20 || b == 0x7F) {
        return Err(IpcError::new(
            "invalid_web_search_url",
            "Search URL template cannot contain spaces or control characters.",
        ));
    }
    let (scheme, rest) = if let Some(r) = trimmed
        .get(..8)
        .filter(|p| p.eq_ignore_ascii_case("https://"))
        .map(|_| &trimmed[8..])
    {
        ("https://", r)
    } else if let Some(r) = trimmed
        .get(..7)
        .filter(|p| p.eq_ignore_ascii_case("http://"))
        .map(|_| &trimmed[7..])
    {
        ("http://", r)
    } else {
        return Err(IpcError::new(
            "invalid_web_search_url",
            "Search URL template must start with https:// or http://.",
        ));
    };

    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if !is_valid_fixed_http_authority(authority) {
        return Err(IpcError::new(
            "invalid_web_search_url",
            "Search URL template must include a fixed host domain before %s.",
        ));
    }
    if !rest[authority_end..].contains("%s") {
        return Err(IpcError::new(
            "invalid_web_search_url",
            "Include %s in the URL path or query where the search term belongs.",
        ));
    }
    Ok(format!("{scheme}{rest}"))
}

fn is_valid_fixed_http_authority(authority: &str) -> bool {
    if authority.is_empty()
        || authority.starts_with([':', '@'])
        || authority.contains('@')
        || authority.contains("%s")
    {
        return false;
    }
    let (host, port_opt) = if let Some(rest_after_bracket) = authority.strip_prefix('[') {
        let Some(close_idx) = rest_after_bracket.find(']') else {
            return false;
        };
        let ipv6 = &rest_after_bracket[..close_idx];
        if ipv6.is_empty() || !ipv6.bytes().all(|b| b.is_ascii_hexdigit() || b == b':') {
            return false;
        }
        let after = &rest_after_bracket[close_idx + 1..];
        let port = if after.is_empty() {
            None
        } else if let Some(p) = after.strip_prefix(':') {
            Some(p)
        } else {
            return false;
        };
        (&authority[..=close_idx + 1], port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        if h.contains(':') {
            return false;
        }
        (h, Some(p))
    } else {
        (authority, None)
    };

    if let Some(port_str) = port_opt
        && (port_str.is_empty() || port_str.parse::<u16>().is_err() || port_str == "0")
    {
        return false;
    }
    host.starts_with('[')
        || (!host.is_empty()
            && !host.starts_with('.')
            && !host.ends_with('.')
            && !host.contains("..")
            && !host.bytes().any(|b| {
                matches!(
                    b,
                    b'/' | b'\\' | b'?' | b'#' | b'[' | b']' | b'<' | b'>' | b'"' | b'\''
                )
            }))
}

fn validate_web_search_name(raw_name: &str) -> Result<String, IpcError> {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() {
        return Err(IpcError::new(
            "invalid_web_search_name",
            "Enter a name for the search source.",
        ));
    }
    if trimmed.chars().count() > 48 {
        return Err(IpcError::new(
            "invalid_web_search_name",
            "Search source name must be 48 characters or fewer.",
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(IpcError::new(
            "invalid_web_search_name",
            "Search source name cannot contain control characters.",
        ));
    }
    Ok(trimmed.to_string())
}

fn sanitize_source_id(raw_id: &str, fallback_idx: usize) -> String {
    let clean: String = raw_id
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(48)
        .collect();
    if clean.is_empty() {
        format!("custom-{fallback_idx}")
    } else {
        clean.to_ascii_lowercase()
    }
}

pub fn validate_and_normalize_web_search_sources(
    submitted: &[WebSearchSource],
) -> Result<Vec<WebSearchSource>, IpcError> {
    if submitted.len() > 32 {
        return Err(IpcError::new(
            "too_many_web_search_sources",
            "Keep at most 32 web search sources.",
        ));
    }

    let mut out = default_web_search_sources();
    let mut seen_ids: BTreeMap<String, usize> = BTreeMap::new();
    seen_ids.insert(WEB_SEARCH_GOOGLE_ID.to_string(), 0);
    seen_ids.insert(WEB_SEARCH_WIKIPEDIA_ID.to_string(), 1);

    for (idx, item) in submitted.iter().enumerate() {
        let name = validate_web_search_name(&item.name)?;
        let url_template = validate_web_search_template(&item.url_template)?;
        let id = sanitize_source_id(&item.id, idx + 1);
        if let Some(&builtin_pos) = seen_ids.get(&id).filter(|&&pos| {
            pos < 2 && (id == WEB_SEARCH_GOOGLE_ID || id == WEB_SEARCH_WIKIPEDIA_ID)
        }) {
            out[builtin_pos].name = name;
            out[builtin_pos].url_template = url_template;
            out[builtin_pos].builtin = true;
            continue;
        }
        let mut unique_id = id.clone();
        let mut suffix = 2usize;
        while seen_ids.contains_key(&unique_id) {
            unique_id = format!("{id}-{suffix}");
            suffix += 1;
        }
        seen_ids.insert(unique_id.clone(), out.len());
        out.push(WebSearchSource {
            id: unique_id,
            name,
            url_template,
            builtin: false,
        });
    }
    Ok(out)
}

fn normalize_persisted_web_search(
    raw_sources: &[WebSearchSource],
    raw_selected_id: &str,
) -> (Vec<WebSearchSource>, String) {
    let mut out = default_web_search_sources();
    let mut seen_ids: BTreeMap<String, usize> = BTreeMap::new();
    seen_ids.insert(WEB_SEARCH_GOOGLE_ID.to_string(), 0);
    seen_ids.insert(WEB_SEARCH_WIKIPEDIA_ID.to_string(), 1);

    for (idx, item) in raw_sources.iter().take(32).enumerate() {
        let (Ok(name), Ok(url_template)) = (
            validate_web_search_name(&item.name),
            validate_web_search_template(&item.url_template),
        ) else {
            continue;
        };
        let id = sanitize_source_id(&item.id, idx + 1);
        if let Some(&builtin_pos) = seen_ids.get(&id).filter(|&&pos| {
            pos < 2 && (id == WEB_SEARCH_GOOGLE_ID || id == WEB_SEARCH_WIKIPEDIA_ID)
        }) {
            out[builtin_pos].name = name;
            out[builtin_pos].url_template = url_template;
            out[builtin_pos].builtin = true;
            continue;
        }
        let mut unique_id = id.clone();
        let mut suffix = 2usize;
        while seen_ids.contains_key(&unique_id) {
            unique_id = format!("{id}-{suffix}");
            suffix += 1;
        }
        seen_ids.insert(unique_id.clone(), out.len());
        out.push(WebSearchSource {
            id: unique_id,
            name,
            url_template,
            builtin: false,
        });
    }

    let trimmed_sel = raw_selected_id.trim();
    let selected = if out.iter().any(|s| s.id == trimmed_sel) {
        trimmed_sel.to_string()
    } else {
        WEB_SEARCH_GOOGLE_ID.to_string()
    };
    (out, selected)
}

fn percent_encode_query_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() * 2);
    for &b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn build_web_search_url(url_template: &str, raw_query: &str) -> Result<String, IpcError> {
    let validated_tpl = validate_web_search_template(url_template)?;
    let query = raw_query.trim();
    if query.is_empty() {
        return Err(IpcError::new(
            "empty_web_search_query",
            "Enter a search term first.",
        ));
    }
    let encoded = percent_encode_query_component(query);
    let url = validated_tpl.replace("%s", &encoded);
    if !(url.starts_with("https://") || url.starts_with("http://"))
        || url.bytes().any(|b| b <= 0x20 || b == 0x7F)
    {
        return Err(IpcError::new(
            "invalid_web_search_url",
            "Constructed search URL is invalid.",
        ));
    }
    Ok(url)
}

pub fn select_preferred_browser_candidate<I, P>(candidates: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = P>,
    P: Into<PathBuf>,
{
    candidates
        .into_iter()
        .map(Into::into)
        .find(|path| path.is_file())
}

fn spawn_detached(program: &Path, args: &[&str]) -> Result<(), String> {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn find_binaries_on_path(names: &[&str]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(path_var) = std::env::var_os("PATH") {
        let dirs: Vec<PathBuf> = std::env::split_paths(&path_var).collect();
        for name in names {
            for dir in &dirs {
                out.push(dir.join(name));
            }
        }
    }
    out
}

fn launch_url_preferring_chrome(url: &str) -> Result<(), IpcError> {
    if !(url.starts_with("https://") || url.starts_with("http://"))
        || url.bytes().any(|b| b <= 0x20 || b == 0x7F)
    {
        return Err(IpcError::new(
            "invalid_web_search_url",
            "Refusing to open non-HTTP(S) URL.",
        ));
    }

    if let Some(override_bin) = std::env::var_os("CNX_BROWSER_BIN").filter(|v| !v.is_empty()) {
        let custom = PathBuf::from(override_bin);
        if custom.is_file() && spawn_detached(&custom, &[url]).is_ok() {
            return Ok(());
        }
    }

    #[cfg(target_os = "windows")]
    {
        let mut candidates = Vec::new();
        for env_key in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(base) = std::env::var_os(env_key).filter(|v| !v.is_empty()) {
                candidates.push(
                    PathBuf::from(base)
                        .join("Google")
                        .join("Chrome")
                        .join("Application")
                        .join("chrome.exe"),
                );
            }
        }
        candidates.push(PathBuf::from(
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        ));
        candidates.push(PathBuf::from(
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        ));
        candidates.extend(find_binaries_on_path(&["chrome.exe"]));

        if let Some(chrome) = select_preferred_browser_candidate(candidates)
            && spawn_detached(&chrome, &[url]).is_ok()
        {
            return Ok(());
        }
        if spawn_detached(
            Path::new("rundll32.exe"),
            &["url.dll,FileProtocolHandler", url],
        )
        .is_ok()
        {
            return Ok(());
        }
        let escaped = url.replace('\'', "''");
        spawn_detached(
            Path::new("powershell.exe"),
            &[
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!("Start-Process '{escaped}'"),
            ],
        )
        .map_err(|msg| IpcError::new("browser_launch_failed", msg))
    }

    #[cfg(target_os = "macos")]
    {
        let mut mac_bundles = vec![PathBuf::from("/Applications/Google Chrome.app")];
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            mac_bundles.push(
                PathBuf::from(home)
                    .join("Applications")
                    .join("Google Chrome.app"),
            );
        }
        for bundle in mac_bundles {
            if bundle.join("Contents/MacOS/Google Chrome").is_file()
                && let Some(bundle_str) = bundle.to_str()
                && spawn_detached(Path::new("open"), &["-a", bundle_str, url]).is_ok()
            {
                return Ok(());
            }
        }
        spawn_detached(Path::new("open"), &[url])
            .map_err(|msg| IpcError::new("browser_launch_failed", msg))
    }

    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        let has_linux_gui =
            std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some();
        if has_linux_gui {
            let mut linux_candidates =
                find_binaries_on_path(&["google-chrome-stable", "google-chrome", "chrome"]);
            linux_candidates.push(PathBuf::from("/opt/google/chrome/google-chrome"));
            if let Some(chrome) = select_preferred_browser_candidate(linux_candidates)
                && spawn_detached(&chrome, &[url]).is_ok()
            {
                return Ok(());
            }
        }

        if cnx_core::path_bridge::is_wsl_environment() {
            let mut wsl_chrome = vec![
                PathBuf::from("/mnt/c/Program Files/Google/Chrome/Application/chrome.exe"),
                PathBuf::from("/mnt/c/Program Files (x86)/Google/Chrome/Application/chrome.exe"),
            ];
            if let Ok(entries) = fs::read_dir("/mnt/c/Users") {
                let mut user_paths: Vec<PathBuf> = entries
                    .flatten()
                    .filter_map(|e| {
                        let name = e.file_name();
                        let lower = name.to_string_lossy().to_ascii_lowercase();
                        if matches!(
                            lower.as_str(),
                            "all users" | "default" | "default user" | "public"
                        ) {
                            return None;
                        }
                        Some(
                            e.path()
                                .join("AppData/Local/Google/Chrome/Application/chrome.exe"),
                        )
                    })
                    .collect();
                user_paths.sort();
                wsl_chrome.extend(user_paths);
            }
            if let Some(chrome) = select_preferred_browser_candidate(wsl_chrome)
                && spawn_detached(&chrome, &[url]).is_ok()
            {
                return Ok(());
            }
            if let Some(wslview) =
                select_preferred_browser_candidate(find_binaries_on_path(&["wslview"]))
                && spawn_detached(&wslview, &[url]).is_ok()
            {
                return Ok(());
            }
            for bin in ["/mnt/c/Windows/System32/rundll32.exe", "rundll32.exe"] {
                if spawn_detached(Path::new(bin), &["url.dll,FileProtocolHandler", url]).is_ok() {
                    return Ok(());
                }
            }
        }

        if has_linux_gui {
            return spawn_detached(Path::new("xdg-open"), &[url])
                .map_err(|msg| IpcError::new("browser_launch_failed", msg));
        }

        Err(IpcError::new(
            "browser_launch_failed",
            "No graphical desktop browser found to open web search.",
        ))
    }
}

fn default_float_schema_version() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FloatPersistedConfig {
    #[serde(default = "default_float_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_pinned")]
    pub pinned: bool,
    #[serde(default = "default_shortcut_bindings")]
    pub shortcuts: BTreeMap<String, Option<String>>,
    #[serde(default = "default_web_search_sources")]
    pub web_search_sources: Vec<WebSearchSource>,
    #[serde(default = "default_web_search_selected_id")]
    pub web_search_selected_id: String,
}

impl Default for FloatPersistedConfig {
    fn default() -> Self {
        Self {
            schema_version: default_float_schema_version(),
            pinned: true,
            shortcuts: default_shortcut_bindings(),
            web_search_sources: default_web_search_sources(),
            web_search_selected_id: default_web_search_selected_id(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileSig {
    is_symlink: bool,
    len: u64,
    modified: Option<SystemTime>,
    content_blake3: Option<[u8; 32]>,
}

fn read_file_sig(path: &Path) -> Option<FileSig> {
    let meta = fs::symlink_metadata(path).ok()?;
    let is_symlink = meta.file_type().is_symlink();
    let len = meta.len();
    let content_blake3 = (!is_symlink && meta.is_file() && len <= 262_144)
        .then(|| {
            fs::read(path)
                .ok()
                .map(|bytes| cnx_core::store::hash_bytes_blake3(&bytes))
        })
        .flatten();
    Some(FileSig {
        is_symlink,
        len,
        modified: meta.modified().ok(),
        content_blake3,
    })
}

fn read_manifest_sigs(vault_root: &Path) -> [Option<FileSig>; 2] {
    MANIFEST_REL_PATHS.map(|rel| read_file_sig(&vault_root.join(rel)))
}

struct CachedProfileEntry {
    override_path: Option<String>,
    env_vault: Option<String>,
    state_sig: Option<FileSig>,
    config_sigs: [Option<FileSig>; 2],
    profile: ResolvedVaultProfile,
}

struct FloatStateInner {
    inner: Mutex<FloatPersistedConfig>,
    config_writer: Mutex<()>,
    cached_profile: Mutex<Option<CachedProfileEntry>>,
    config_file: Option<PathBuf>,
    tray_active: AtomicBool,
    global_shortcut_active: AtomicBool,
}

#[derive(Clone)]
pub struct FloatState(Arc<FloatStateInner>);

impl FloatState {
    fn load() -> Self {
        match global_config_dir() {
            Some(dir) => Self::load_from_path(dir.join("float.json")),
            None => Self::from_parts(FloatPersistedConfig::default(), None),
        }
    }

    fn load_from_path(config_file: PathBuf) -> Self {
        let persisted = match fs::read_to_string(&config_file) {
            Ok(raw) => match serde_json::from_str::<FloatPersistedConfig>(&raw) {
                Ok(mut cfg) => {
                    cfg.schema_version = default_float_schema_version();
                    cfg.shortcuts = normalize_shortcut_bindings(&cfg.shortcuts);
                    let (sources, selected_id) = normalize_persisted_web_search(
                        &cfg.web_search_sources,
                        &cfg.web_search_selected_id,
                    );
                    cfg.web_search_sources = sources;
                    cfg.web_search_selected_id = selected_id;
                    cfg
                }
                Err(err) => {
                    let backup_path = config_file.with_extension("json.corrupt.bak");
                    let _ = fs::write(&backup_path, raw.as_bytes());
                    eprintln!(
                        "warning: failed to parse {} ({err}); backed up to {} and falling back to defaults in memory",
                        config_file.display(),
                        backup_path.display()
                    );
                    FloatPersistedConfig::default()
                }
            },
            Err(_) => FloatPersistedConfig::default(),
        };
        Self::from_parts(persisted, Some(config_file))
    }

    fn from_parts(persisted: FloatPersistedConfig, config_file: Option<PathBuf>) -> Self {
        Self(Arc::new(FloatStateInner {
            inner: Mutex::new(persisted),
            config_writer: Mutex::new(()),
            cached_profile: Mutex::new(None),
            config_file,
            tray_active: AtomicBool::new(false),
            global_shortcut_active: AtomicBool::new(false),
        }))
    }

    fn set_tray_active(&self, active: bool) {
        self.0.tray_active.store(active, Ordering::Release);
    }

    fn set_global_shortcut_active(&self, active: bool) {
        self.0
            .global_shortcut_active
            .store(active, Ordering::Release);
    }

    fn can_keep_hidden_resident(&self) -> bool {
        self.0.tray_active.load(Ordering::Acquire)
            || self.0.global_shortcut_active.load(Ordering::Acquire)
    }

    fn is_tray_active(&self) -> bool {
        self.0.tray_active.load(Ordering::Acquire)
    }

    fn snapshot_config(&self) -> FloatPersistedConfig {
        self.0
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn resolve_cached_profile(
        &self,
        vault_path: Option<&str>,
    ) -> Result<ResolvedVaultProfile, IpcError> {
        let effective = vault_path
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_owned);
        let env_vault = std::env::var("CNX_VAULT")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let state_sig = global_state_path().as_deref().and_then(read_file_sig);
        {
            let guard = self
                .0
                .cached_profile
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(ref entry) = *guard
                && entry.override_path == effective
                && entry.env_vault == env_vault
                && entry.state_sig == state_sig
            {
                let config_sigs = read_manifest_sigs(&entry.profile.vault_root);
                if entry.config_sigs == config_sigs {
                    return Ok(entry.profile.clone());
                }
            }
        }
        let resolved = resolve_profile(effective.as_deref())?;
        let config_sigs = read_manifest_sigs(&resolved.vault_root);
        {
            let mut guard = self
                .0
                .cached_profile
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *guard = Some(CachedProfileEntry {
                override_path: effective,
                env_vault,
                state_sig,
                config_sigs,
                profile: resolved.clone(),
            });
        }
        Ok(resolved)
    }

    fn displayed_profile(&self, vault_path: &str) -> Result<ResolvedVaultProfile, IpcError> {
        let profile = self.resolve_cached_profile(None)?;
        if profile.display_vault_root() != vault_path {
            return Err(IpcError::new("vault_changed", "Refresh the active vault."));
        }
        Ok(profile)
    }

    fn activate_vault(&self, path: &str) -> Result<VaultSummary, IpcError> {
        let root = Path::new(path);
        if !root.is_absolute() || !root.is_dir() {
            return Err(IpcError::new(
                "invalid_vault_path",
                "Choose an existing vault folder.",
            ));
        }
        let profile = set_active_vault(path, root)?;
        *self
            .0
            .cached_profile
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        Ok(VaultSummary::from_profile(&profile))
    }

    // Serialize complete preference transactions, but keep snapshot reads
    // available to main-thread callbacks while a native operation is pending.
    fn update_config(
        &self,
        edit: impl FnOnce(&mut FloatPersistedConfig),
        apply: impl FnOnce(&FloatPersistedConfig, &FloatPersistedConfig) -> Result<(), IpcError>,
    ) -> Result<FloatPersistedConfig, IpcError> {
        let _writer = self
            .0
            .config_writer
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let previous = self.snapshot_config();
        let mut next = previous.clone();
        edit(&mut next);
        if next == previous {
            return Ok(previous);
        }
        self.persist(&next)?;
        if let Err(error) = apply(&previous, &next) {
            self.persist(&previous).map_err(|rollback| {
                IpcError::new(
                    "config_rollback_failed",
                    format!("{error}. Could not restore preferences: {rollback}"),
                )
            })?;
            return Err(error);
        }
        *self.0.inner.lock().unwrap_or_else(PoisonError::into_inner) = next.clone();
        Ok(next)
    }

    fn persist(&self, cfg: &FloatPersistedConfig) -> Result<(), IpcError> {
        let Some(ref config_file) = self.0.config_file else {
            return Err(IpcError::from(ProfileError::HomeDirUnavailable {
                purpose: "XDG config directory",
            }));
        };
        let bytes = serde_json::to_vec_pretty(cfg)
            .map_err(|e| IpcError::new("config_serialize_error", e.to_string()))?;
        let seq = CONFIG_PERSIST_SEQ.fetch_add(1, Ordering::Relaxed);
        let tx_id = format!("{}-{:x}-{seq:x}", now_epoch_ms(), std::process::id());
        atomic_write_bytes(config_file, &tx_id, &bytes).map_err(IpcError::from)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct VaultSummary {
    pub vault_root: String,
    pub default_note_folder: String,
    pub vault_name: String,
    pub vault_id: String,
    pub visibility: VaultVisibility,
    pub host_os: String,
    pub write_owner: Option<String>,
    pub can_write_directly: bool,
}

impl VaultSummary {
    pub fn from_profile(profile: &ResolvedVaultProfile) -> Self {
        Self {
            vault_root: profile.display_vault_root(),
            default_note_folder: profile.default_note_folder().to_owned(),
            vault_name: profile.vault_name(),
            vault_id: profile.vault_id.clone(),
            visibility: profile.visibility,
            host_os: profile.host_os.as_str().to_string(),
            write_owner: profile.write_owner.map(|o| o.as_str().to_string()),
            can_write_directly: profile.can_write_on_current_host(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ListNotesResponse {
    pub unchanged: bool,
    pub meta: SnapshotMeta,
    pub vault: VaultSummary,
    pub notes: Vec<SwitcherNoteItem>,
    pub categories: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct NewNoteMetadata {
    pub aliases: Vec<String>,
    pub description: Option<String>,
    pub categories: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OpenNoteResponse {
    pub target_rel_path: Option<String>,
    pub state: ObsidianBridgeState,
    pub used_uri_fallback: bool,
    pub ok: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CreateNoteResponse {
    pub rel_path: String,
    pub vault: VaultSummary,
    pub written_index_pending: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct AppendCaptureResponse {
    pub vault: VaultSummary,
    pub target_rel_path: String,
    pub bytes_appended: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncVaultResponse {
    pub meta: SnapshotMeta,
    pub vault: VaultSummary,
    pub added_notes: usize,
    pub updated_notes: usize,
    pub removed_notes: usize,
}

fn resolve_profile(vault_path: Option<&str>) -> Result<ResolvedVaultProfile, IpcError> {
    let explicit = vault_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Path::new);
    if explicit.is_some() {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        return Ok(ResolvedVaultProfile::discover(explicit, &cwd)?);
    }
    // Float follows the shared selection. Environment and launch directory are
    // discovery fallbacks only when there is no usable global active vault.
    if let Ok(Some(active_root)) = read_active_vault()
        && active_root.is_dir()
        && let Ok(profile) = ResolvedVaultProfile::from_vault_root(&active_root)
    {
        return Ok(profile);
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    Ok(ResolvedVaultProfile::discover(None, &cwd)?)
}

pub fn handle_append_capture(
    profile: &ResolvedVaultProfile,
    text: &str,
    target_rel_path: Option<&str>,
    allow_public_write: bool,
    allow_foreign_fs_write: bool,
) -> Result<AppendCaptureResponse, IpcError> {
    let target = target_rel_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let outcome = append_capture(
        profile,
        &CaptureInput {
            text: text.to_string(),
            target_file: target,
            gates: WriteGateFlags::new(allow_public_write, allow_foreign_fs_write),
        },
    )?;

    Ok(AppendCaptureResponse {
        vault: VaultSummary::from_profile(profile),
        target_rel_path: outcome.rel_path,
        bytes_appended: outcome.bytes_appended,
    })
}

pub fn handle_sync_vault(profile: &ResolvedVaultProfile) -> Result<SyncVaultResponse, IpcError> {
    let outcome = sync_vault(profile, SyncOptions::default())?;
    Ok(SyncVaultResponse {
        meta: outcome.meta,
        vault: VaultSummary::from_profile(profile),
        added_notes: outcome.added_notes,
        updated_notes: outcome.updated_notes,
        removed_notes: outcome.removed_notes,
    })
}

pub fn handle_list_notes(
    profile: &ResolvedVaultProfile,
    force_sync: bool,
    known: Option<&SnapshotMeta>,
) -> Result<ListNotesResponse, IpcError> {
    let (meta, data) = query_switcher_notes(profile, force_sync, known)?;
    let unchanged = data.is_none();
    let (notes, categories) = data.map(|d| (d.notes, d.categories)).unwrap_or_default();
    Ok(ListNotesResponse {
        meta,
        unchanged,
        vault: VaultSummary::from_profile(profile),
        notes,
        categories,
    })
}

pub fn handle_open_note(
    profile: &ResolvedVaultProfile,
    target: &str,
) -> Result<OpenNoteResponse, IpcError> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err(IpcError::new(
            "invalid_argument",
            "note target cannot be empty",
        ));
    }
    let outcome = open_note_in_obsidian(profile, trimmed, &ObsidianRunnerOptions::default())?;
    let ok = matches!(
        outcome.state,
        ObsidianBridgeState::Succeeded | ObsidianBridgeState::Starting
    ) || outcome.used_uri_fallback;
    let message = if ok {
        outcome
            .target_rel_path
            .clone()
            .unwrap_or_else(|| trimmed.to_string())
    } else if !outcome.stderr.trim().is_empty() {
        outcome.stderr.trim().to_string()
    } else {
        format!("Obsidian could not open '{trimmed}' ({:?})", outcome.state)
    };
    Ok(OpenNoteResponse {
        target_rel_path: outcome.target_rel_path,
        state: outcome.state,
        used_uri_fallback: outcome.used_uri_fallback,
        ok,
        message,
    })
}

pub fn handle_create_note(
    profile: &ResolvedVaultProfile,
    title_or_path: &str,
    metadata: NewNoteMetadata,
    allow_public_write: bool,
) -> Result<CreateNoteResponse, IpcError> {
    let trimmed = title_or_path.trim();
    if trimmed.is_empty() {
        return Err(IpcError::new(
            "invalid_argument",
            "note title or path cannot be empty",
        ));
    }
    let outcome = create_note(
        profile,
        &NewNoteInput {
            title_or_path: trimmed.to_string(),
            aliases: metadata.aliases,
            description: metadata.description,
            categories: metadata.categories,
            body: None,
            gates: WriteGateFlags::new(allow_public_write, false),
        },
        false,
    )?;
    Ok(CreateNoteResponse {
        rel_path: outcome.rel_path,
        vault: VaultSummary::from_profile(profile),
        written_index_pending: outcome.written_index_pending,
    })
}

fn spawn_runtime_err(err: tauri::Error) -> IpcError {
    IpcError::new("runtime_error", err.to_string())
}

#[tauri::command]
fn cnx_get_app_state(state: State<'_, FloatState>) -> FloatPersistedConfig {
    state.snapshot_config()
}

#[tauri::command]
async fn cnx_list_vaults(state: State<'_, FloatState>) -> Result<Vec<VaultListItem>, IpcError> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let active = st.resolve_cached_profile(None).ok();
        list_available_vaults(active.as_ref())
    })
    .await
    .map_err(spawn_runtime_err)
}

#[tauri::command]
async fn cnx_set_active_vault(
    state: State<'_, FloatState>,
    vault_path: String,
) -> Result<VaultSummary, IpcError> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || st.activate_vault(&vault_path))
        .await
        .map_err(spawn_runtime_err)?
}

#[tauri::command]
async fn cnx_open_vault_manager() -> Result<(), IpcError> {
    tauri::async_runtime::spawn_blocking(open_obsidian_vault_manager)
        .await
        .map_err(spawn_runtime_err)?
        .map_err(|message| IpcError::new("vault_manager_error", message))
}

#[tauri::command]
async fn cnx_append_capture(
    state: State<'_, FloatState>,
    vault_path: Option<String>,
    text: String,
    target_rel_path: Option<String>,
    allow_public_write: bool,
    allow_foreign_fs_write: Option<bool>,
) -> Result<AppendCaptureResponse, IpcError> {
    // Pin directly to the active vault displayed in the float window rather than silently
    // rerouting behind the user's back when a vault is already open.
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let profile = st.resolve_cached_profile(vault_path.as_deref())?;
        handle_append_capture(
            &profile,
            &text,
            target_rel_path.as_deref(),
            allow_public_write,
            allow_foreign_fs_write.unwrap_or(false),
        )
    })
    .await
    .map_err(spawn_runtime_err)?
}

#[tauri::command]
async fn cnx_sync_vault(
    state: State<'_, FloatState>,
    vault_path: Option<String>,
) -> Result<SyncVaultResponse, IpcError> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let profile = st.resolve_cached_profile(vault_path.as_deref())?;
        handle_sync_vault(&profile)
    })
    .await
    .map_err(spawn_runtime_err)?
}

#[tauri::command]
async fn cnx_list_notes(
    state: State<'_, FloatState>,
    sync: Option<bool>,
    known: Option<SnapshotMeta>,
) -> Result<ListNotesResponse, IpcError> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let profile = st.resolve_cached_profile(None)?;
        handle_list_notes(&profile, sync.unwrap_or(false), known.as_ref())
    })
    .await
    .map_err(spawn_runtime_err)?
}

#[tauri::command]
async fn cnx_list_note_folders(
    state: State<'_, FloatState>,
    vault_path: String,
) -> Result<Vec<String>, IpcError> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let profile = st.displayed_profile(&vault_path)?;
        Ok(list_note_folders(&profile)?)
    })
    .await
    .map_err(spawn_runtime_err)?
}

#[tauri::command]
async fn cnx_change_note(
    state: State<'_, FloatState>,
    vault_path: String,
    target: String,
    expected_hash: String,
    change: NoteChange,
    allow_public_write: bool,
) -> Result<WriteNoteOutcome, IpcError> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let profile = st.displayed_profile(&vault_path)?;
        let gates = WriteGateFlags {
            allow_public_write,
            ..Default::default()
        };
        Ok(change_note(
            &profile,
            &target,
            &expected_hash,
            &change,
            &gates,
        )?)
    })
    .await
    .map_err(spawn_runtime_err)?
}

#[tauri::command]
async fn cnx_preview_note(
    state: State<'_, FloatState>,
    vault_path: String,
    target: String,
) -> Result<SwitcherNotePreview, IpcError> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let profile = st.displayed_profile(&vault_path)?;
        Ok(query_switcher_preview(&profile, &target)?)
    })
    .await
    .map_err(spawn_runtime_err)?
}

#[tauri::command]
async fn cnx_open_note(
    state: State<'_, FloatState>,
    vault_path: Option<String>,
    target: String,
) -> Result<OpenNoteResponse, IpcError> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let profile = st.resolve_cached_profile(vault_path.as_deref())?;
        handle_open_note(&profile, &target)
    })
    .await
    .map_err(spawn_runtime_err)?
}

#[tauri::command]
async fn cnx_create_note(
    state: State<'_, FloatState>,
    vault_path: Option<String>,
    title_or_path: String,
    metadata: Option<NewNoteMetadata>,
    allow_public_write: Option<bool>,
) -> Result<CreateNoteResponse, IpcError> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let profile = st.resolve_cached_profile(vault_path.as_deref())?;
        handle_create_note(
            &profile,
            &title_or_path,
            metadata.unwrap_or_default(),
            allow_public_write.unwrap_or(false),
        )
    })
    .await
    .map_err(spawn_runtime_err)?
}

#[tauri::command]
fn cnx_set_window_height(window: tauri::Window, height: f64) -> Result<(), IpcError> {
    let clamped = clamp_switcher_window_height(height);
    let scale = window.scale_factor().unwrap_or(1.0).max(0.5);
    let current = window
        .inner_size()
        .map_err(|e| IpcError::new("window_error", e.to_string()))?;
    let target_h_phys = (clamped * scale).round().max(1.0) as u32;
    if current.height.abs_diff(target_h_phys) <= 1 {
        return Ok(());
    }
    let min_w_phys = (SWITCHER_MIN_WIDTH * scale).round().max(1.0) as u32;
    let target_w_phys = current.width.max(min_w_phys);
    window
        .set_size(tauri::Size::Physical(tauri::PhysicalSize::new(
            target_w_phys,
            target_h_phys,
        )))
        .map_err(|e| IpcError::new("window_error", e.to_string()))?;
    Ok(())
}

#[tauri::command]
fn cnx_hide_window(window: tauri::Window) -> Result<(), IpcError> {
    window
        .hide()
        .map_err(|e| IpcError::new("window_error", e.to_string()))
}

#[tauri::command]
fn cnx_start_dragging(window: tauri::Window) -> Result<(), IpcError> {
    window
        .start_dragging()
        .map_err(|e| IpcError::new("window_error", e.to_string()))
}

#[tauri::command]
async fn cnx_update_shortcuts(
    app: AppHandle,
    state: State<'_, FloatState>,
    shortcuts: BTreeMap<String, Option<String>>,
) -> Result<FloatPersistedConfig, IpcError> {
    let validated = validate_shortcut_bindings(&shortcuts)?;
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.update_config(
            |cfg| cfg.shortcuts = validated,
            |previous, next| {
                let old = previous
                    .shortcuts
                    .get(SHORTCUT_TOGGLE_WINDOW)
                    .and_then(Option::as_deref);
                let new = next
                    .shortcuts
                    .get(SHORTCUT_TOGGLE_WINDOW)
                    .and_then(Option::as_deref);
                if old == new {
                    return Ok(());
                }
                let gs = app.global_shortcut();
                let old_key = old
                    .filter(|_| st.0.global_shortcut_active.load(Ordering::Acquire))
                    .map(parse_global_shortcut)
                    .transpose()?;
                let new_key = new.map(parse_global_shortcut).transpose()?;
                if old_key == new_key {
                    return Ok(());
                }
                // Reserve the replacement first. A conflict leaves the old shortcut live.
                if let Some(key) = new_key {
                    gs.register(key).map_err(|err| {
                        IpcError::new(
                            "shortcut_registration_failed",
                            format!("Could not register the global shortcut: {err}"),
                        )
                    })?;
                }
                if let Some(key) = old_key
                    && let Err(err) = gs.unregister(key)
                {
                    if let Some(replacement) = new_key {
                        gs.unregister(replacement).map_err(|rollback| {
                            IpcError::new(
                                "shortcut_rollback_failed",
                                format!("{err}. Could not remove replacement: {rollback}"),
                            )
                        })?;
                    }
                    return Err(IpcError::new(
                        "shortcut_registration_failed",
                        err.to_string(),
                    ));
                }
                st.set_global_shortcut_active(new_key.is_some());
                Ok(())
            },
        )
    })
    .await
    .map_err(spawn_runtime_err)?
}

#[tauri::command]
async fn cnx_reset_shortcuts(
    app: AppHandle,
    state: State<'_, FloatState>,
) -> Result<FloatPersistedConfig, IpcError> {
    cnx_update_shortcuts(app, state, default_shortcut_bindings()).await
}

#[tauri::command]
async fn cnx_set_always_on_top(
    state: State<'_, FloatState>,
    window: tauri::Window,
    pinned: bool,
) -> Result<bool, IpcError> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.update_config(
            |cfg| cfg.pinned = pinned,
            |_, _| {
                window
                    .set_always_on_top(pinned)
                    .map_err(|e| IpcError::new("window_error", e.to_string()))
            },
        )
    })
    .await
    .map_err(spawn_runtime_err)??;
    Ok(pinned)
}

#[tauri::command]
async fn cnx_select_web_search(
    state: State<'_, FloatState>,
    source_id: String,
) -> Result<FloatPersistedConfig, IpcError> {
    let trimmed = source_id.trim().to_string();
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let current = st.snapshot_config();
        if !current.web_search_sources.iter().any(|s| s.id == trimmed) {
            return Err(IpcError::new(
                "unknown_web_search_source",
                format!("Unknown web search source '{trimmed}'."),
            ));
        }
        st.update_config(
            |cfg| {
                if cfg.web_search_sources.iter().any(|s| s.id == trimmed) {
                    cfg.web_search_selected_id = trimmed;
                }
            },
            |_, _| Ok(()),
        )
    })
    .await
    .map_err(spawn_runtime_err)?
}

#[tauri::command]
async fn cnx_update_web_search_sources(
    state: State<'_, FloatState>,
    sources: Vec<WebSearchSource>,
    selected_id: Option<String>,
) -> Result<FloatPersistedConfig, IpcError> {
    let normalized = validate_and_normalize_web_search_sources(&sources)?;
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.update_config(
            |cfg| {
                let candidate = selected_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&cfg.web_search_selected_id);
                let next_sel = if normalized.iter().any(|s| s.id == candidate) {
                    candidate.to_string()
                } else {
                    WEB_SEARCH_GOOGLE_ID.to_string()
                };
                cfg.web_search_sources = normalized;
                cfg.web_search_selected_id = next_sel;
            },
            |_, _| Ok(()),
        )
    })
    .await
    .map_err(spawn_runtime_err)?
}

#[tauri::command]
async fn cnx_open_web_search(
    state: State<'_, FloatState>,
    source_id: String,
    query: String,
) -> Result<String, IpcError> {
    let trimmed_id = source_id.trim().to_string();
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = st.snapshot_config();
        let source = cfg
            .web_search_sources
            .iter()
            .find(|s| s.id == trimmed_id)
            .ok_or_else(|| {
                IpcError::new(
                    "unknown_web_search_source",
                    format!("Unknown web search source '{trimmed_id}'."),
                )
            })?;
        let url = build_web_search_url(&source.url_template, &query)?;
        launch_url_preferring_chrome(&url)?;
        Ok(url)
    })
    .await
    .map_err(spawn_runtime_err)?
}

pub fn is_allowed_app_navigation(scheme: &str, host: Option<&str>, path: &str) -> bool {
    let is_root_doc = path.is_empty() || path == "/" || path == "/index.html";
    if !is_root_doc {
        return false;
    }
    match scheme {
        "tauri" => true,
        "http" | "https" => matches!(host, Some("tauri.localhost")),
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMenuAction {
    ShowWindow,
    HideWindow,
    OpenSettings,
    QuitApp,
}

pub fn resolve_tray_menu_action(menu_id: &str) -> Option<TrayMenuAction> {
    match menu_id {
        TRAY_MENU_SHOW_ID => Some(TrayMenuAction::ShowWindow),
        TRAY_MENU_HIDE_ID => Some(TrayMenuAction::HideWindow),
        TRAY_MENU_SETTINGS_ID => Some(TrayMenuAction::OpenSettings),
        TRAY_MENU_QUIT_ID => Some(TrayMenuAction::QuitApp),
        _ => None,
    }
}

pub fn is_rect_visible_on_any_monitor(
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    monitors: &[(i32, i32, u32, u32)],
) -> bool {
    if monitors.is_empty() {
        return true;
    }
    let x1 = i64::from(x);
    let y1 = i64::from(y);
    let x2 = x1 + i64::from(w);
    let y2 = y1 + i64::from(h);
    let min_w = i64::from(w.min(48));
    let min_h = i64::from(h.min(48));
    monitors.iter().any(|&(mx, my, mw, mh)| {
        let mx1 = i64::from(mx);
        let my1 = i64::from(my);
        let mx2 = mx1 + i64::from(mw);
        let my2 = my1 + i64::from(mh);
        let overlap_w = (x2.min(mx2) - x1.max(mx1)).max(0);
        let overlap_h = (y2.min(my2) - y1.max(my1)).max(0);
        overlap_w >= min_w && overlap_h >= min_h
    })
}

fn ensure_window_on_visible_monitor<R: Runtime>(win: &tauri::WebviewWindow<R>) {
    let Ok(monitors) = win.available_monitors() else {
        return;
    };
    if monitors.is_empty() {
        return;
    }
    let (Ok(pos), Ok(size)) = (win.outer_position(), win.outer_size()) else {
        return;
    };
    let rects: Vec<(i32, i32, u32, u32)> = monitors
        .iter()
        .map(|m| {
            let mp = m.position();
            let ms = m.size();
            (mp.x, mp.y, ms.width, ms.height)
        })
        .collect();
    if !is_rect_visible_on_any_monitor(pos.x, pos.y, size.width, size.height, &rects) {
        let _ = win.center();
    }
}

fn show_and_focus_main_window<R: Runtime>(app: &AppHandle<R>, open_settings: bool) {
    if let Some(win) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        let _ = win.unminimize();
        ensure_window_on_visible_monitor(&win);
        let _ = win.show();
        let _ = win.set_focus();
        let event_name = if open_settings {
            EVENT_OPEN_SETTINGS
        } else {
            EVENT_WINDOW_SHOWN
        };
        let _ = win.emit(event_name, ());
    }
}

fn hide_main_window<R: Runtime>(app: &AppHandle<R>) {
    if let Some(win) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        let _ = win.hide();
    }
}

fn toggle_main_window<R: Runtime>(app: &AppHandle<R>) {
    if let Some(win) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        let is_visible = win.is_visible().unwrap_or(false);
        let is_minimized = win.is_minimized().unwrap_or(false);
        if is_visible && !is_minimized {
            let _ = win.hide();
        } else {
            show_and_focus_main_window(app, false);
        }
    }
}

fn setup_system_tray<R: Runtime>(app: &tauri::App<R>) -> tauri::Result<()> {
    let show_item = MenuItem::with_id(
        app,
        TRAY_MENU_SHOW_ID,
        "Show CogNexus Float",
        true,
        None::<&str>,
    )?;
    let hide_item = MenuItem::with_id(app, TRAY_MENU_HIDE_ID, "Hide Window", true, None::<&str>)?;
    let settings_item =
        MenuItem::with_id(app, TRAY_MENU_SETTINGS_ID, "Settings…", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, TRAY_MENU_QUIT_ID, "Quit", true, None::<&str>)?;
    let tray_menu = Menu::with_items(
        app,
        &[
            &show_item,
            &hide_item,
            &settings_item,
            &separator,
            &quit_item,
        ],
    )?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("CogNexus Float")
        .menu(&tray_menu)
        .show_menu_on_left_click(false)
        .on_menu_event(
            |app_handle, event| match resolve_tray_menu_action(event.id().as_ref()) {
                Some(TrayMenuAction::ShowWindow) => show_and_focus_main_window(app_handle, false),
                Some(TrayMenuAction::HideWindow) => hide_main_window(app_handle),
                Some(TrayMenuAction::OpenSettings) => show_and_focus_main_window(app_handle, true),
                Some(TrayMenuAction::QuitApp) => app_handle.exit(0),
                None => {}
            },
        )
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_and_focus_main_window(tray.app_handle(), false);
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    builder.build(app)?;
    Ok(())
}

pub fn run() {
    let state = FloatState::load();
    let initial_cfg = state.snapshot_config();
    let initial_pinned = initial_cfg.pinned;
    let initial_global_shortcut = initial_cfg
        .shortcuts
        .get(SHORTCUT_TOGGLE_WINDOW)
        .cloned()
        .flatten();

    let nav_guard_plugin = tauri::plugin::Builder::<tauri::Wry, ()>::new("navigation-guard")
        .on_navigation(|_webview, url| {
            is_allowed_app_navigation(url.scheme(), url.host_str(), url.path())
        })
        .build();

    let global_shortcut_plugin = tauri_plugin_global_shortcut::Builder::new()
        .with_handler(|app, _shortcut, event| {
            if event.state() == ShortcutState::Pressed {
                toggle_main_window(app);
            }
        })
        .build();

    let built = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_and_focus_main_window(app, false);
        }))
        .plugin(global_shortcut_plugin)
        .manage(state)
        .plugin(nav_guard_plugin)
        .setup(move |app| {
            let st = app.state::<FloatState>();
            if let Some(win) = app.get_webview_window(MAIN_WINDOW_LABEL) {
                let _ = win.set_always_on_top(initial_pinned);
            }
            if let Some(ref binding) = initial_global_shortcut {
                match parse_global_shortcut(binding) {
                    Ok(shortcut) => match app.global_shortcut().register(shortcut) {
                        Ok(()) => st.set_global_shortcut_active(true),
                        Err(err) => {
                            eprintln!(
                                "warning: failed to register global shortcut '{binding}': {err}"
                            );
                        }
                    },
                    Err(err) => {
                        eprintln!("warning: invalid persisted global shortcut '{binding}': {err}");
                    }
                }
            }
            match setup_system_tray(app) {
                Ok(()) => st.set_tray_active(true),
                Err(err) => {
                    eprintln!(
                        "warning: system tray unavailable ({err}); closing the window will exit unless a global toggle shortcut is active"
                    );
                }
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != MAIN_WINDOW_LABEL {
                return;
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                let st = window.app_handle().state::<FloatState>();
                if st.can_keep_hidden_resident() {
                    // Keep CogNexus Float resident when reachable via tray or global shortcut.
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            cnx_get_app_state,
            cnx_list_vaults,
            cnx_set_active_vault,
            cnx_open_vault_manager,
            cnx_list_notes,
            cnx_list_note_folders,
            cnx_preview_note,
            cnx_change_note,
            cnx_open_note,
            cnx_create_note,
            cnx_append_capture,
            cnx_sync_vault,
            cnx_update_shortcuts,
            cnx_reset_shortcuts,
            cnx_set_always_on_top,
            cnx_select_web_search,
            cnx_update_web_search_sources,
            cnx_open_web_search,
            cnx_set_window_height,
            cnx_hide_window,
            cnx_start_dragging
        ])
        .build(tauri::generate_context!());

    match built {
        Ok(app) => {
            app.run(|app_handle, event| match event {
                RunEvent::ExitRequested { api, code, .. } if code.is_none() => {
                    let st = app_handle.state::<FloatState>();
                    if st.is_tray_active() {
                        api.prevent_exit();
                    }
                }
                #[cfg(target_os = "macos")]
                RunEvent::Reopen { .. } => {
                    show_and_focus_main_window(app_handle, false);
                }
                _ => {}
            });
        }
        Err(err) => {
            eprintln!("error: failed to launch CogNexus Float: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn navigation_guard_blocks_external_and_note_subpath_navigations() {
        assert!(is_allowed_app_navigation("tauri", Some("localhost"), "/"));
        assert!(is_allowed_app_navigation(
            "http",
            Some("tauri.localhost"),
            "/index.html"
        ));
        assert!(!is_allowed_app_navigation(
            "http",
            Some("tauri.localhost"),
            "/note/docs/CogNexus.md"
        ));
        assert!(!is_allowed_app_navigation(
            "https",
            Some("evil.example"),
            "/"
        ));
    }

    fn setup_test_profile() -> (TempDir, TempDir, PathBuf, ResolvedVaultProfile) {
        let tmp = TempDir::new().unwrap();
        let cache = TempDir::new().unwrap();
        let vault_dir = tmp.path().join("vault");
        fs::create_dir_all(vault_dir.join(".agents/config/cognexus")).unwrap();
        fs::create_dir_all(vault_dir.join("docs")).unwrap();

        fs::write(
            vault_dir.join(".agents/config/cognexus/config.toml"),
            "schema_version = 1\nvisibility = \"public\"\nindex_roots = [\"docs\"]\nwrite_roots = [\"docs\"]\n",
        )
        .unwrap();
        fs::write(
            vault_dir.join("docs/Auto Link.md"),
            "---\naliases:\n  - Virtual Link\ndescription: Deterministic linker.\n---\nBody.\n",
        )
        .unwrap();
        fs::write(
            vault_dir.join("docs/Caller.md"),
            "---\ndescription: Caller note.\n---\n<script>alert(1)</script>\n\nMentions Virtual Link in prose.\n",
        )
        .unwrap();

        let profile = ResolvedVaultProfile::from_vault_root_with_cache_override(
            &vault_dir,
            Some(cache.path()),
        )
        .unwrap();
        (tmp, cache, vault_dir, profile)
    }

    #[test]
    fn unchanged_switcher_skips_rows_only_for_the_same_committed_vault() {
        let (_tmp, _cache, root, profile) = setup_test_profile();
        let first = handle_list_notes(&profile, false, None).unwrap();
        assert!(!first.unchanged && !first.notes.is_empty());
        let same = handle_list_notes(&profile, false, Some(&first.meta)).unwrap();
        assert!(same.unchanged && same.notes.is_empty() && same.categories.is_empty());
        let mut other = first.meta.clone();
        other.vault_id.push_str("-other");
        assert!(
            !handle_list_notes(&profile, false, Some(&other))
                .unwrap()
                .unchanged
        );
        // A touch changes the sort order even if there are no content edits.
        let oldest = first.notes.last().unwrap();
        let file = fs::File::options()
            .write(true)
            .open(root.join(&oldest.id))
            .unwrap();
        file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60))
            .unwrap();
        drop(file);
        let touched = handle_list_notes(&profile, true, Some(&first.meta)).unwrap();
        assert!(!touched.unchanged);
        assert_eq!(touched.notes[0].id, oldest.id);
        fs::write(root.join("docs/Changed.md"), "A new note").unwrap();
        let changed = handle_list_notes(&profile, true, Some(&touched.meta)).unwrap();
        assert!(!changed.unchanged);
        assert_eq!(changed.notes.len(), first.notes.len() + 1);
    }

    #[test]
    fn float_note_changes_refresh_the_index_and_keep_deleted_content_recoverable() {
        let (_tmp, _cache, root, profile) = setup_test_profile();
        fs::create_dir(root.join("docs/Archive")).unwrap();
        let list = handle_list_notes(&profile, true, None).unwrap();
        let note = list
            .notes
            .iter()
            .find(|n| n.id == "docs/Auto Link.md")
            .unwrap();
        let original = fs::read(root.join(&note.id)).unwrap();
        let gates = WriteGateFlags {
            allow_public_write: true,
            ..Default::default()
        };
        let apply = |target: &str, change| {
            let result = change_note(&profile, target, &note.file_blake3, &change, &gates).unwrap();
            assert!(!result.written_index_pending);
            result.rel_path
        };
        let renamed = apply(&note.id, NoteChange::Rename { name: "New".into() });
        let moved = apply(
            &renamed,
            NoteChange::Move {
                folder: "docs/Archive".into(),
            },
        );
        assert_eq!(moved, "docs/Archive/New.md");
        let trash = apply(&moved, NoteChange::Delete);
        assert_eq!(trash, ".trash/New.md");
        assert_eq!(fs::read(root.join(trash)).unwrap(), original);
        assert_eq!(
            handle_list_notes(&profile, false, None)
                .unwrap()
                .notes
                .len(),
            1
        );
    }

    #[test]
    fn capture_enforces_public_write_gates_and_sync_vault_works() {
        let (_tmp, _cache, _vault_dir, profile) = setup_test_profile();
        let sync_res = handle_sync_vault(&profile).unwrap();
        assert_eq!(sync_res.added_notes, 2);

        let refused =
            handle_append_capture(&profile, "Quick capture line", None, false, false).unwrap_err();
        assert_eq!(refused.code, "public_vault_write_refused");

        let cap_res =
            handle_append_capture(&profile, "Quick capture line", None, true, false).unwrap();
        assert!(cap_res.bytes_appended >= "Quick capture line".len());
    }

    #[test]
    fn monitor_visibility_check_detects_unplugged_offscreen_windows() {
        let monitors = [(0, 0, 1920, 1080)];
        assert!(is_rect_visible_on_any_monitor(
            100, 100, 620, 320, &monitors
        ));
        assert!(!is_rect_visible_on_any_monitor(
            2400, 100, 620, 320, &monitors
        ));
        assert!(!is_rect_visible_on_any_monitor(
            -900, 100, 620, 320, &monitors
        ));
        // Empty monitor list gracefully assumes visible rather than mis-centering.
        assert!(is_rect_visible_on_any_monitor(2400, 100, 620, 320, &[]));
    }

    #[test]
    fn preference_failures_keep_disk_memory_and_native_state_in_sync() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("float.json");
        let state = FloatState::load_from_path(path.clone());
        let before = state.snapshot_config();
        fs::create_dir(&path).unwrap();
        assert!(
            state
                .update_config(
                    |cfg| cfg.pinned = false,
                    |_, _| panic!("failed writes must not change the window")
                )
                .is_err()
        );
        assert_eq!(state.snapshot_config(), before);
        fs::remove_dir(&path).unwrap();
        let error = state
            .update_config(
                |cfg| cfg.shortcuts.clear(),
                |_, _| Err(IpcError::new("shortcut_registration_failed", "in use")),
            )
            .unwrap_err();
        assert_eq!(error.code, "shortcut_registration_failed");
        assert_eq!(state.snapshot_config(), before);
        let saved: FloatPersistedConfig = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(saved, before);
    }

    #[test]
    fn concurrent_preference_edits_merge_after_native_completion() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("float.json");
        let state = FloatState::load_from_path(path.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                state
                    .update_config(
                        |cfg| cfg.pinned = false,
                        |_, _| {
                            tx.send(()).unwrap();
                            std::thread::sleep(std::time::Duration::from_millis(30));
                            Ok(())
                        },
                    )
                    .unwrap();
            });
            rx.recv().unwrap();
            state
                .update_config(
                    |cfg| {
                        cfg.shortcuts.insert(SHORTCUT_QUICK_CAPTURE.into(), None);
                    },
                    |prev, _| {
                        assert!(!prev.pinned);
                        Ok(())
                    },
                )
                .unwrap();
        });
        let saved = FloatState::load_from_path(path).snapshot_config();
        assert!(!saved.pinned);
        assert_eq!(saved.shortcuts[SHORTCUT_QUICK_CAPTURE], None);
        assert_eq!(state.snapshot_config(), saved);
    }

    #[test]
    fn legacy_float_override_is_ignored_and_dropped_when_saving_preferences() {
        let tmp = TempDir::new().unwrap();
        let cfg_file = tmp.path().join("float.json");
        fs::write(&cfg_file, r#"{"pinned":true,"vault_path":"old-override"}"#).unwrap();
        let state = FloatState::load_from_path(cfg_file.clone());
        assert!(state.snapshot_config().pinned);
        assert!(state.activate_vault("").is_err());
        state
            .update_config(|cfg| cfg.pinned = false, |_, _| Ok(()))
            .unwrap();
        assert!(
            !fs::read_to_string(&cfg_file)
                .unwrap()
                .contains("vault_path")
        );
        let reloaded = FloatState::load_from_path(cfg_file);
        assert!(!reloaded.snapshot_config().pinned);
    }

    #[test]
    fn main_window_starts_without_a_taskbar_button() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let main = config["app"]["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|window| window["label"] == MAIN_WINDOW_LABEL)
            .unwrap();
        assert_eq!(main["skipTaskbar"], true);
    }

    #[test]
    fn required_cross_platform_window_icons_exist_and_are_valid() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let png = fs::read(manifest_dir.join("icons/icon.png")).expect("icons/icon.png missing");
        assert!(png.len() > 26 && &png[..8] == b"\x89PNG\r\n\x1a\n");
        // IHDR color type at offset 25 must be 6 (RGBA) for Tauri CachedIcon::new_png.
        assert_eq!(png[25], 6, "icons/icon.png must be RGBA");

        let ico = fs::read(manifest_dir.join("icons/icon.ico")).expect("icons/icon.ico missing");
        assert!(ico.len() >= 22);
        // ICONDIR header: reserved=0, type=1 (icon), count>=1
        assert_eq!(&ico[0..4], &[0, 0, 1, 0]);
        let count = u16::from_le_bytes([ico[4], ico[5]]);
        assert!(count >= 1, "icons/icon.ico must contain at least one icon");
    }

    #[test]
    fn tray_menu_action_mapping_covers_show_hide_and_quit() {
        assert_eq!(
            resolve_tray_menu_action(TRAY_MENU_SHOW_ID),
            Some(TrayMenuAction::ShowWindow)
        );
        assert_eq!(
            resolve_tray_menu_action(TRAY_MENU_HIDE_ID),
            Some(TrayMenuAction::HideWindow)
        );
        assert_eq!(
            resolve_tray_menu_action(TRAY_MENU_SETTINGS_ID),
            Some(TrayMenuAction::OpenSettings)
        );
        assert_eq!(
            resolve_tray_menu_action(TRAY_MENU_QUIT_ID),
            Some(TrayMenuAction::QuitApp)
        );
        assert_eq!(resolve_tray_menu_action("unknown_item"), None);
    }

    #[test]
    fn shortcuts_parse_validate_detect_conflicts_and_persist() {
        assert_eq!(
            to_global_shortcut_accelerator("Alt+Space").unwrap(),
            "Alt+Space"
        );
        assert_eq!(
            to_global_shortcut_accelerator("Ctrl+,").unwrap(),
            "Control+Comma"
        );
        assert_eq!(
            to_global_shortcut_accelerator("Ctrl+Shift+K").unwrap(),
            "Control+Shift+KeyK"
        );
        assert!(parse_global_shortcut("Alt+Space").is_ok());
        assert!(parse_global_shortcut("Ctrl+Shift+K").is_ok());
        assert!(parse_global_shortcut("Ctrl+,").is_ok());
        assert!(parse_global_shortcut("Ctrl+").is_err());

        let mut dup = default_shortcut_bindings();
        dup.insert(
            SHORTCUT_OPEN_SETTINGS.to_string(),
            Some("Alt+Space".to_string()),
        );
        let conflict = validate_shortcut_bindings(&dup).unwrap_err();
        assert_eq!(conflict.code, "shortcut_conflict");
        dup.insert(SHORTCUT_OPEN_SETTINGS.into(), Some("Ctrl+Shift+K".into()));
        dup.insert(
            SHORTCUT_TOGGLE_WINDOW.into(),
            Some("Shift+Control+K".into()),
        );
        assert_eq!(
            validate_shortcut_bindings(&dup).unwrap_err().code,
            "shortcut_conflict"
        );

        let (tmp, _cache, _vault_dir, _profile) = setup_test_profile();
        let cfg_file = tmp.path().join("float.json");
        // Legacy float.json without shortcuts field still loads defaults cleanly.
        fs::write(&cfg_file, r#"{"vault_path":null,"pinned":true}"#).unwrap();
        let state = FloatState::load_from_path(cfg_file.clone());
        assert_eq!(
            state
                .snapshot_config()
                .shortcuts
                .get(SHORTCUT_TOGGLE_WINDOW),
            Some(&Some("Alt+Space".to_string()))
        );

        let mut updated = default_shortcut_bindings();
        updated.insert(
            SHORTCUT_TOGGLE_WINDOW.to_string(),
            Some("Ctrl+Shift+Space".to_string()),
        );
        updated.insert(SHORTCUT_QUICK_CAPTURE.to_string(), None);
        state
            .update_config(|cfg| cfg.shortcuts = updated, |_, _| Ok(()))
            .unwrap();

        let reloaded = FloatState::load_from_path(cfg_file);
        assert_eq!(
            reloaded
                .snapshot_config()
                .shortcuts
                .get(SHORTCUT_TOGGLE_WINDOW),
            Some(&Some("Ctrl+Shift+Space".to_string()))
        );
        assert_eq!(
            reloaded
                .snapshot_config()
                .shortcuts
                .get(SHORTCUT_QUICK_CAPTURE),
            Some(&None)
        );
    }

    #[test]
    fn switcher_list_notes_create_note_and_height_clamping_work() {
        assert_eq!(clamp_switcher_window_height(f64::NAN), SWITCHER_MIN_HEIGHT);
        assert_eq!(clamp_switcher_window_height(20.0), SWITCHER_MIN_HEIGHT);
        assert_eq!(clamp_switcher_window_height(184.2), 185.0);
        assert_eq!(clamp_switcher_window_height(999.0), SWITCHER_MAX_HEIGHT);

        let (_tmp, _cache, _vault_dir, profile) = setup_test_profile();
        let listed = handle_list_notes(&profile, true, None).unwrap();
        assert_eq!(listed.notes.len(), 2);
        let auto = listed
            .notes
            .iter()
            .find(|n| n.id == "docs/Auto Link.md")
            .unwrap();
        assert_eq!(auto.display_path, "docs/Auto Link");
        assert_eq!(auto.aliases, vec!["Virtual Link".to_string()]);
        assert_eq!(listed.vault.default_note_folder, "docs");
        assert_eq!(list_note_folders(&profile).unwrap(), ["docs"]);
        let preview = query_switcher_preview(&profile, &auto.id).unwrap();
        assert_eq!(
            preview.frontmatter.as_deref(),
            Some("---\naliases:\n  - Virtual Link\ndescription: Deterministic linker.\n---")
        );
        assert_eq!(preview.excerpt, "Body.");
        let missing = query_switcher_preview(&profile, "../Auto Link.md").unwrap();
        assert!(missing.frontmatter.is_none() && missing.excerpt.is_empty());

        let refused =
            handle_create_note(&profile, "New Concept", NewNoteMetadata::default(), false)
                .unwrap_err();
        assert_eq!(refused.code, "public_vault_write_refused");

        let metadata = NewNoteMetadata {
            aliases: vec!["Alternate".into(), "别名".into()],
            description: Some("One, two".into()),
            categories: vec!["Auto Link".into(), "[[Tools]]".into()],
        };
        let created = handle_create_note(&profile, "New Concept", metadata, true).unwrap();
        assert_eq!(created.rel_path, "docs/New Concept.md");
        let text = fs::read_to_string(profile.vault_root.join(&created.rel_path)).unwrap();
        assert!(text.contains("description: \"One, two\""));
        assert!(text.contains("categories:\n  - \"[[Auto Link]]\"\n  - \"[[Tools]]\""));

        let relisted = handle_list_notes(&profile, false, None).unwrap();
        assert_eq!(relisted.notes.len(), 3);
        assert_eq!(relisted.categories, ["Auto Link", "Tools"]);
        let note = relisted
            .notes
            .iter()
            .find(|n| n.id == created.rel_path)
            .unwrap();
        assert_eq!(note.aliases, ["Alternate", "别名"]);
    }

    #[test]
    fn web_search_templates_validate_encode_persist_and_prefer_chrome_candidates() {
        let google_url =
            build_web_search_url(WEB_SEARCH_GOOGLE_URL, "  C++ & C# 知识图谱  ").unwrap();
        assert_eq!(
            google_url,
            "https://www.google.com/search?q=C%2B%2B%20%26%20C%23%20%E7%9F%A5%E8%AF%86%E5%9B%BE%E8%B0%B1"
        );
        let wiki_url = build_web_search_url(WEB_SEARCH_WIKIPEDIA_URL, "Auto Link").unwrap();
        assert_eq!(
            wiki_url,
            "https://en.wikipedia.org/wiki/Special:Search?search=Auto%20Link"
        );

        assert_eq!(
            build_web_search_url(WEB_SEARCH_GOOGLE_URL, "   ")
                .unwrap_err()
                .code,
            "empty_web_search_query"
        );
        for bad in [
            "javascript:alert(%s)",
            "file:///etc/passwd?q=%s",
            "https://www.google.com/search?q=fixed",
            "https://%s.evil.test/",
            "https:///missing-host?q=%s",
            "https://example.test:abc/search?q=%s",
            "https://.leading-dot.test/search?q=%s",
            "https://bad..host.test/search?q=%s",
            "https://example.test/search?q=%s --no-sandbox",
        ] {
            assert_eq!(
                validate_web_search_template(bad).unwrap_err().code,
                "invalid_web_search_url",
                "expected {bad:?} to be rejected"
            );
        }

        let dir = TempDir::new().unwrap();
        let cfg_path = dir.path().join("float.json");
        let state = FloatState::load_from_path(cfg_path.clone());
        let initial = state.snapshot_config();
        assert_eq!(initial.web_search_selected_id, WEB_SEARCH_GOOGLE_ID);
        assert_eq!(initial.web_search_sources.len(), 2);
        assert_eq!(initial.web_search_sources[0].id, WEB_SEARCH_GOOGLE_ID);
        assert_eq!(initial.web_search_sources[1].id, WEB_SEARCH_WIKIPEDIA_ID);

        let submitted = vec![WebSearchSource {
            id: "mdn".to_string(),
            name: "MDN".to_string(),
            url_template: "https://developer.mozilla.org/en-US/search?q=%s".to_string(),
            builtin: false,
        }];
        let normalized = validate_and_normalize_web_search_sources(&submitted).unwrap();
        assert_eq!(normalized.len(), 3);
        assert!(normalized[0].builtin && normalized[1].builtin && !normalized[2].builtin);

        state
            .update_config(
                |cfg| {
                    cfg.web_search_sources = normalized.clone();
                    cfg.web_search_selected_id = "mdn".to_string();
                },
                |_, _| Ok(()),
            )
            .unwrap();
        let reloaded = FloatState::load_from_path(cfg_path).snapshot_config();
        assert_eq!(reloaded.web_search_selected_id, "mdn");
        assert_eq!(reloaded.web_search_sources.len(), 3);

        // Chrome-first candidate resolver picks the first existing binary file in priority order.
        let missing = dir.path().join("missing-chrome");
        let chrome_bin = dir.path().join("chrome");
        let fallback_bin = dir.path().join("fallback");
        fs::write(&chrome_bin, b"stub").unwrap();
        fs::write(&fallback_bin, b"stub").unwrap();
        assert_eq!(
            select_preferred_browser_candidate([&missing, &chrome_bin, &fallback_bin]),
            Some(chrome_bin)
        );
    }

    #[test]
    fn corrupt_float_json_is_backed_up_and_file_sig_detects_same_length_edits() {
        let dir = TempDir::new().unwrap();
        let cfg_path = dir.path().join("float.json");
        let corrupt_raw = "{ broken json: [1, 2";
        fs::write(&cfg_path, corrupt_raw).unwrap();

        let state = FloatState::load_from_path(cfg_path.clone());
        assert_eq!(state.snapshot_config().schema_version, 1);
        let bak_path = cfg_path.with_extension("json.corrupt.bak");
        assert_eq!(fs::read_to_string(&bak_path).unwrap(), corrupt_raw);

        // Same-length sub-millisecond edits change `FileSig` via `content_blake3`.
        let manifest_path = dir.path().join(".cnx.toml");
        fs::write(&manifest_path, "visibility = \"public \"\n").unwrap();
        let sig_a = read_file_sig(&manifest_path).unwrap();
        fs::write(&manifest_path, "visibility = \"private\"\n").unwrap();
        let sig_b = read_file_sig(&manifest_path).unwrap();
        assert_eq!(sig_a.len, sig_b.len);
        assert_ne!(sig_a, sig_b);
    }

    #[test]
    fn float_state_without_config_dir_loads_defaults_and_fails_closed_on_persist() {
        let state = FloatState::from_parts(FloatPersistedConfig::default(), None);
        assert!(state.snapshot_config().pinned);
        let err = state
            .update_config(|cfg| cfg.pinned = false, |_, _| Ok(()))
            .unwrap_err();
        assert_eq!(err.code, "home_dir_unavailable");
        assert!(state.snapshot_config().pinned);
    }
}
