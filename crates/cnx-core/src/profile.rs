use crate::path_bridge::{
    HostOs, VaultOwnerOs, canonical_vault_key, derive_vault_id, display_clean_path,
    from_windows_host_path_for_wsl, normalize_vault_rel_path,
};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use yaml_rust2::YamlLoader;

pub const SUPPORTED_MANIFEST_SCHEMA_VERSION: u32 = 1;
const XDG_APP_DIR_NAME: &str = "cognexus";
pub const VAULT_CONFIG_REL_PATH: &str = ".agents/config/cognexus/config.toml";
pub const ROOT_MANIFEST_REL_PATH: &str = ".cnx.toml";
pub const MANIFEST_REL_PATHS: [&str; 2] = [VAULT_CONFIG_REL_PATH, ROOT_MANIFEST_REL_PATH];

#[derive(Debug, thiserror::Error)]
pub enum ProfileError {
    #[error(
        "vault not found or not configured (pass --vault <path|name>, set CNX_VAULT, run `cnx init` in a vault directory, run `cnx active <vault>`, or open a vault in Obsidian)"
    )]
    VaultNotConfigured,
    #[error("vault config already exists at {path} (pass --force to overwrite)")]
    VaultAlreadyInitialized { path: PathBuf },
    #[error("cannot initialize vault at '{path}': target exists and is not a directory")]
    InvalidInitTarget { path: PathBuf },
    #[error(
        "ambiguous Obsidian vault name '{name}' matches multiple vaults: {} (pass the full path via --vault)",
        candidates.join(", ")
    )]
    AmbiguousVaultName {
        name: String,
        candidates: Vec<String>,
    },
    #[error(
        "cannot resolve {purpose}: set HOME (or USERPROFILE on Windows) or the corresponding XDG_*_HOME override to an absolute path"
    )]
    HomeDirUnavailable { purpose: &'static str },
    #[error("CNX_CACHE_DIR must be an absolute path, got '{path}'")]
    InvalidCacheDir { path: PathBuf },
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid vault manifest at {path}: {message}")]
    InvalidManifestFile { path: PathBuf, message: String },
    #[error("invalid TOML configuration in {path}: {message}")]
    InvalidToml { path: PathBuf, message: String },
    #[error(
        "unsupported vault config schema_version {found} in {path} (supported: {SUPPORTED_MANIFEST_SCHEMA_VERSION})"
    )]
    UnsupportedSchemaVersion { path: PathBuf, found: u32 },
    #[error("invalid glob pattern '{pattern}': {message}")]
    InvalidGlob { pattern: String, message: String },
    #[error("path '{path}' escapes vault or allowed scope roots")]
    ScopeEscape { path: String },
}

impl ProfileError {
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::VaultNotConfigured => "vault_not_configured",
            Self::VaultAlreadyInitialized { .. } => "vault_already_initialized",
            Self::InvalidInitTarget { .. } => "invalid_init_target",
            Self::AmbiguousVaultName { .. } => "ambiguous_vault_name",
            Self::HomeDirUnavailable { .. } => "home_dir_unavailable",
            Self::InvalidCacheDir { .. } => "invalid_cache_dir",
            Self::Io { .. } => "io_error",
            Self::InvalidManifestFile { .. } => "invalid_manifest_file",
            Self::InvalidToml { .. } => "invalid_manifest_toml",
            Self::UnsupportedSchemaVersion { .. } => "unsupported_manifest_schema",
            Self::InvalidGlob { .. } => "invalid_glob_pattern",
            Self::ScopeEscape { .. } => "scope_escape",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsidianVaultEntry {
    pub id: String,
    pub name: String,
    pub raw_path: String,
    pub host_path: PathBuf,
    pub exists: bool,
    pub open: bool,
    pub ts: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum VaultVisibility {
    #[default]
    Private,
    Public,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutolinkConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_two")]
    pub min_cjk_chars: usize,
    #[serde(default = "default_two")]
    pub min_ascii_chars: usize,
    #[serde(default)]
    pub ignore_terms: Vec<String>,
}

impl AutolinkConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn serialized_key(&self) -> String {
        let mut sorted_ignored: Vec<String> = self
            .ignore_terms
            .iter()
            .map(|t| crate::normalize::fold_str(t.trim()))
            .collect();
        sorted_ignored.sort();
        sorted_ignored.dedup();
        format!(
            "enabled={};cjk={};ascii={};ignore={}",
            self.enabled,
            self.min_cjk_chars,
            self.min_ascii_chars,
            sorted_ignored.join(",")
        )
    }
}

impl Default for AutolinkConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            min_cjk_chars: 2,
            min_ascii_chars: 2,
            ignore_terms: Vec::new(),
        }
    }
}

fn default_true() -> bool {
    true
}
fn default_two() -> usize {
    2
}
fn default_dot_roots() -> Vec<String> {
    vec![".".to_string()]
}
fn default_schema_version() -> u32 {
    SUPPORTED_MANIFEST_SCHEMA_VERSION
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VaultManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub visibility: Option<VaultVisibility>,
    pub write_owner: Option<VaultOwnerOs>,
    #[serde(default = "default_dot_roots")]
    pub index_roots: Vec<String>,
    #[serde(default = "default_dot_roots")]
    pub write_roots: Vec<String>,
    #[serde(default)]
    pub corpus_only_globs: Vec<String>,
    #[serde(default)]
    pub exclude_globs: Vec<String>,
    pub publish_config: Option<String>,
    #[serde(default)]
    pub autolink: AutolinkConfig,
}

impl Default for VaultManifest {
    fn default() -> Self {
        Self {
            schema_version: SUPPORTED_MANIFEST_SCHEMA_VERSION,
            visibility: None,
            write_owner: None,
            index_roots: default_dot_roots(),
            write_roots: default_dot_roots(),
            corpus_only_globs: Vec::new(),
            exclude_globs: Vec::new(),
            publish_config: None,
            autolink: AutolinkConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GlobalState {
    pub active_vault: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct InitVaultOptions {
    pub visibility: Option<VaultVisibility>,
    pub index_roots: Vec<String>,
    pub write_roots: Vec<String>,
    pub force: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitVaultOutcome {
    pub vault_root: String,
    pub vault_name: String,
    pub vault_id: String,
    pub config_path: String,
    pub visibility: VaultVisibility,
    pub index_roots: Vec<String>,
    pub write_roots: Vec<String>,
    pub overwritten: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProfileDiagnostic {
    pub severity: String,
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct ResolvedVaultProfile {
    pub vault_root: PathBuf,
    pub manifest_rel_path: Option<String>,
    pub canonical_key: String,
    pub vault_id: String,
    pub host_os: HostOs,
    /// Optional explicit OS write lock configured in `config.toml`. When `None` (default),
    /// atomic writes are allowed from any host OS (including WSL `/mnt/<drive>` workflows).
    pub write_owner: Option<VaultOwnerOs>,
    pub visibility: VaultVisibility,
    pub manifest_visibility: Option<VaultVisibility>,
    pub index_roots: Vec<String>,
    pub write_roots: Vec<String>,
    pub corpus_only_patterns: Vec<String>,
    corpus_only_matcher: GlobSet,
    pub exclude_patterns: Vec<String>,
    exclude_matcher: GlobSet,
    pub publish_config: Option<String>,
    pub cache_dir: PathBuf,
    pub autolink: AutolinkConfig,
}

impl ResolvedVaultProfile {
    pub fn discover(explicit_vault: Option<&Path>, cwd: &Path) -> Result<Self, ProfileError> {
        let env_vault = std::env::var("CNX_VAULT").ok();
        let state_path = global_state_path();
        Self::discover_internal(
            explicit_vault,
            env_vault.as_deref(),
            cwd,
            state_path.as_deref(),
            list_obsidian_vaults,
            false,
        )
    }

    /// Resolves the target vault for `cnx cap`:
    /// - If `--vault` or `CNX_VAULT` is explicitly set, uses that vault (path or Obsidian vault name).
    /// - If `cwd` is inside a **private** vault, captures directly into that local private vault.
    /// - If `cwd` is inside a **public** repository vault and `cnx active` points to a **private**
    ///   vault, reroutes to that private active vault (preventing accidental private writes into a
    ///   public repository without hijacking another local private vault).
    /// - When `cwd` is outside any vault, uses the vault selected via `cnx active`, falling back
    ///   to Obsidian's active registered vault from `obsidian.json` (still enforcing public write gates).
    pub fn discover_for_capture(
        explicit_vault: Option<&Path>,
        cwd: &Path,
    ) -> Result<Self, ProfileError> {
        Ok(Self::discover_for_capture_with_reroute(explicit_vault, cwd)?.0)
    }

    /// Resolves the capture vault in a single pass and reports whether capture was rerouted away
    /// from an ancestor public repository vault to the user's active private vault.
    pub fn discover_for_capture_with_reroute(
        explicit_vault: Option<&Path>,
        cwd: &Path,
    ) -> Result<(Self, bool), ProfileError> {
        let env_vault = std::env::var("CNX_VAULT").ok();
        let state_path = global_state_path();
        Self::discover_internal_with_reroute(
            explicit_vault,
            env_vault.as_deref(),
            cwd,
            state_path.as_deref(),
            list_obsidian_vaults,
            true,
        )
    }

    pub fn discover_with_env(
        explicit_vault: Option<&Path>,
        env_vault: Option<&str>,
        cwd: &Path,
        global_state_file: Option<&Path>,
    ) -> Result<Self, ProfileError> {
        Self::discover_internal(
            explicit_vault,
            env_vault,
            cwd,
            global_state_file,
            Vec::new,
            false,
        )
    }

    fn discover_internal(
        explicit_vault: Option<&Path>,
        env_vault: Option<&str>,
        cwd: &Path,
        global_state_file: Option<&Path>,
        load_registry: fn() -> Vec<ObsidianVaultEntry>,
        prefer_private_for_capture: bool,
    ) -> Result<Self, ProfileError> {
        Ok(Self::discover_internal_with_reroute(
            explicit_vault,
            env_vault,
            cwd,
            global_state_file,
            load_registry,
            prefer_private_for_capture,
        )?
        .0)
    }

    fn discover_internal_with_reroute(
        explicit_vault: Option<&Path>,
        env_vault: Option<&str>,
        cwd: &Path,
        global_state_file: Option<&Path>,
        load_registry: fn() -> Vec<ObsidianVaultEntry>,
        prefer_private_for_capture: bool,
    ) -> Result<(Self, bool), ProfileError> {
        let env_path = env_vault
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Path::new);
        if let Some(spec) = explicit_vault.or(env_path) {
            let resolved = resolve_vault_spec_path(spec, load_registry)?;
            return Ok((Self::from_vault_root(&resolved)?, false));
        }

        let local_vault = find_ancestor_vault(cwd)
            .map(Self::from_vault_root)
            .transpose()?;
        if let Some(ref local) = local_vault
            && (!prefer_private_for_capture || local.visibility == VaultVisibility::Private)
        {
            return Ok((local.clone(), false));
        }

        if let Some(active_vault) = read_active_vault_from_file(global_state_file)? {
            let resolved = resolve_vault_spec_path(Path::new(&active_vault), load_registry)?;
            let active_profile = Self::from_vault_root(&resolved)?;
            if !prefer_private_for_capture
                || local_vault.is_none()
                || active_profile.visibility == VaultVisibility::Private
            {
                let rerouted = prefer_private_for_capture
                    && local_vault.as_ref().is_some_and(|l| {
                        l.visibility == VaultVisibility::Public
                            && l.vault_id != active_profile.vault_id
                    });
                return Ok((active_profile, rerouted));
            }
        }

        if let Some(local) = local_vault {
            return Ok((local, false));
        }

        if let Some(entry) = load_registry().iter().find(|entry| entry.exists) {
            return Ok((Self::from_vault_root(&entry.host_path)?, false));
        }

        Err(ProfileError::VaultNotConfigured)
    }

    pub fn from_vault_root(root: &Path) -> Result<Self, ProfileError> {
        Self::from_vault_root_with_cache_override(root, None)
    }

    pub fn from_vault_root_with_cache_override(
        root: &Path,
        cache_base_override: Option<&Path>,
    ) -> Result<Self, ProfileError> {
        let vault_root = fs::canonicalize(root).map_err(|source| ProfileError::Io {
            path: root.to_path_buf(),
            source,
        })?;
        let (manifest_rel_path, manifest) = match find_vault_manifest(&vault_root)? {
            Some((rel, manifest_path)) => {
                let raw =
                    fs::read_to_string(&manifest_path).map_err(|source| ProfileError::Io {
                        path: manifest_path.clone(),
                        source,
                    })?;
                let parsed: VaultManifest =
                    toml::from_str(&raw).map_err(|e| ProfileError::InvalidToml {
                        path: manifest_path.clone(),
                        message: e.to_string(),
                    })?;
                if parsed.schema_version != SUPPORTED_MANIFEST_SCHEMA_VERSION {
                    return Err(ProfileError::UnsupportedSchemaVersion {
                        path: manifest_path,
                        found: parsed.schema_version,
                    });
                }
                (Some(rel.to_string()), parsed)
            }
            None => (None, VaultManifest::default()),
        };

        let canonical_key = canonical_vault_key(&vault_root);
        let vault_id = derive_vault_id(&canonical_key);
        let host_os = HostOs::current();
        let write_owner = manifest.write_owner;

        let default_publish_rel = manifest
            .publish_config
            .as_deref()
            .unwrap_or(".github/jekyll-obsidian.yml");
        let coupled_publish_cfg = normalize_vault_rel_path(default_publish_rel)
            .map(|rel| vault_root.join(rel))
            .is_some_and(|cfg_path| {
                cfg_path.is_file()
                    && (manifest.publish_config.is_some()
                        || !is_publish_cognexus_disabled(&cfg_path))
            });
        let visibility = match manifest.visibility {
            Some(v) => v,
            None if coupled_publish_cfg => VaultVisibility::Public,
            None => VaultVisibility::Private,
        };

        let index_roots = normalize_roots(&manifest.index_roots)?;
        let write_roots = normalize_roots(&manifest.write_roots)?;
        let corpus_only_matcher = compile_globset(&manifest.corpus_only_globs)?;
        let exclude_matcher = compile_globset(&manifest.exclude_globs)?;

        let base_cache = match cache_base_override {
            Some(p) => p.to_path_buf(),
            None => default_cache_base_dir()?,
        };
        let cache_dir = base_cache.join(&vault_id);

        Ok(Self {
            vault_root,
            manifest_rel_path,
            canonical_key,
            vault_id,
            host_os,
            write_owner,
            visibility,
            manifest_visibility: manifest.visibility,
            index_roots,
            write_roots,
            corpus_only_patterns: manifest.corpus_only_globs,
            corpus_only_matcher,
            exclude_patterns: manifest.exclude_globs,
            exclude_matcher,
            publish_config: manifest.publish_config,
            cache_dir,
            autolink: manifest.autolink,
        })
    }

    pub fn vault_name(&self) -> String {
        self.vault_root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.display_vault_root())
    }

    pub fn display_vault_root(&self) -> String {
        display_clean_path(&self.vault_root)
    }

    pub fn display_cache_dir(&self) -> String {
        display_clean_path(&self.cache_dir)
    }

    pub fn can_write_on_current_host(&self) -> bool {
        self.write_owner.is_none_or(|owner| owner == self.host_os)
    }

    pub fn is_within_index_roots(&self, vault_rel_path: &str) -> bool {
        is_within_roots(vault_rel_path, &self.index_roots)
    }

    pub fn is_within_write_roots(&self, vault_rel_path: &str) -> bool {
        is_within_roots(vault_rel_path, &self.write_roots)
    }

    /// Destination for a bare note title. An empty path denotes the vault root.
    pub fn default_note_folder(&self) -> &str {
        if self.is_within_write_roots("") {
            ""
        } else {
            self.write_roots.first().map_or("", String::as_str)
        }
    }

    pub fn is_corpus_only(&self, vault_rel_path: &str) -> bool {
        self.corpus_only_matcher.is_match(vault_rel_path)
    }

    pub fn is_excluded_by_glob(&self, vault_rel_path: &str) -> bool {
        self.exclude_matcher.is_match(vault_rel_path)
    }

    pub fn resolve_contained_target(
        &self,
        target_abs: &Path,
        roots: &[String],
    ) -> Result<String, ProfileError> {
        let canon = fs::canonicalize(target_abs).map_err(|source| ProfileError::Io {
            path: target_abs.to_path_buf(),
            source,
        })?;
        let Ok(rel_os) = canon.strip_prefix(&self.vault_root) else {
            return Err(ProfileError::ScopeEscape {
                path: target_abs.display().to_string(),
            });
        };
        let Some(norm_rel) = normalize_vault_rel_path(&rel_os.to_string_lossy()) else {
            return Err(ProfileError::ScopeEscape {
                path: target_abs.display().to_string(),
            });
        };
        if !is_within_roots(&norm_rel, roots) {
            return Err(ProfileError::ScopeEscape { path: norm_rel });
        }
        Ok(norm_rel)
    }

    pub fn active_manifest_label(&self) -> &str {
        self.manifest_rel_path
            .as_deref()
            .unwrap_or(VAULT_CONFIG_REL_PATH)
    }

    pub fn check_publish_consistency(&self) -> Vec<ProfileDiagnostic> {
        let mut out = Vec::new();
        let manifest_label = self.active_manifest_label();
        let rel_cfg = self
            .publish_config
            .as_deref()
            .unwrap_or(".github/jekyll-obsidian.yml");
        let Some(clean_rel) = normalize_vault_rel_path(rel_cfg) else {
            out.push(ProfileDiagnostic {
                severity: "error".to_string(),
                code: "invalid_publish_config_path".to_string(),
                message: format!("publish_config '{rel_cfg}' escapes vault root"),
            });
            return out;
        };
        let cfg_path = self.vault_root.join(&clean_rel);
        if !cfg_path.is_file() {
            if self.publish_config.is_some() {
                out.push(ProfileDiagnostic {
                    severity: "error".to_string(),
                    code: "missing_publish_config".to_string(),
                    message: format!("declared publish_config '{clean_rel}' does not exist"),
                });
            }
            return out;
        }

        match fs::read_to_string(&cfg_path) {
            Ok(raw_yaml) => match YamlLoader::load_from_str(&raw_yaml) {
                Ok(docs) => {
                    let cognexus_opt = docs.first().map(|d| &d["website"]["cognexus"]);
                    let mut coupled = true;
                    if let Some(val) = cognexus_opt
                        && !val.is_badvalue()
                        && !val.is_null()
                    {
                        match val.as_bool() {
                            Some(false) if self.publish_config.is_none() => {
                                coupled = false;
                            }
                            Some(_) => {}
                            None => {
                                out.push(ProfileDiagnostic {
                                    severity: "error".to_string(),
                                    code: "invalid_publish_cognexus_flag".to_string(),
                                    message: format!(
                                        "publish config '{clean_rel}' website.cognexus must be a boolean"
                                    ),
                                });
                            }
                        }
                    }

                    if coupled {
                        if self.manifest_visibility == Some(VaultVisibility::Private) {
                            out.push(ProfileDiagnostic {
                                severity: "error".to_string(),
                                code: "visibility_publish_mismatch".to_string(),
                                message: format!(
                                    "{manifest_label} declares visibility = \"private\" while publish config '{clean_rel}' exists"
                                ),
                            });
                        }

                        let source = docs
                            .first()
                            .and_then(|d| d["website"]["source"].as_str())
                            .unwrap_or(".");
                        match normalize_vault_rel_path(source) {
                            None => {
                                out.push(ProfileDiagnostic {
                                    severity: "error".to_string(),
                                    code: "publish_source_invalid".to_string(),
                                    message: format!(
                                        "publish config website.source '{source}' escapes vault root"
                                    ),
                                });
                            }
                            Some(norm_source) => {
                                let check_target =
                                    if norm_source == "." { "" } else { &norm_source };
                                let covered = if check_target.is_empty() {
                                    self.index_roots.iter().any(String::is_empty)
                                } else {
                                    is_within_roots(check_target, &self.index_roots)
                                };
                                if !covered {
                                    out.push(ProfileDiagnostic {
                                        severity: "error".to_string(),
                                        code: "publish_source_outside_index_roots".to_string(),
                                        message: format!(
                                            "publish config website.source '{source}' is not covered by {manifest_label} index_roots {:?}",
                                            self.index_roots
                                        ),
                                    });
                                }
                            }
                        }
                    }
                }
                Err(err) => {
                    if self.manifest_visibility == Some(VaultVisibility::Private) {
                        out.push(ProfileDiagnostic {
                            severity: "error".to_string(),
                            code: "visibility_publish_mismatch".to_string(),
                            message: format!(
                                "{manifest_label} declares visibility = \"private\" while publish config '{clean_rel}' exists"
                            ),
                        });
                    }
                    out.push(ProfileDiagnostic {
                        severity: "error".to_string(),
                        code: "invalid_publish_config_yaml".to_string(),
                        message: format!("failed to parse '{clean_rel}': {err}"),
                    });
                }
            },
            Err(err) => out.push(ProfileDiagnostic {
                severity: "error".to_string(),
                code: "publish_config_read_error".to_string(),
                message: format!("failed to read '{clean_rel}': {err}"),
            }),
        }
        out.extend(self.check_daily_notes_consistency());
        out
    }

    pub fn check_daily_notes_consistency(&self) -> Vec<ProfileDiagnostic> {
        let mut out = Vec::new();
        let cfg_path = self.vault_root.join(".obsidian").join("daily-notes.json");
        if !cfg_path.is_file() {
            return out;
        }
        let Ok(raw) = fs::read_to_string(&cfg_path) else {
            return out;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
            out.push(ProfileDiagnostic {
                severity: "warning".to_string(),
                code: "invalid_daily_notes_json".to_string(),
                message: "failed to parse .obsidian/daily-notes.json as JSON".to_string(),
            });
            return out;
        };
        let Some(obj) = val.as_object() else {
            return out;
        };

        if let Some(folder) = obj
            .get("folder")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            match normalize_vault_rel_path(folder) {
                None => out.push(ProfileDiagnostic {
                    severity: "warning".to_string(),
                    code: "daily_notes_folder_invalid".to_string(),
                    message: format!(
                        ".obsidian/daily-notes.json folder '{folder}' escapes vault root"
                    ),
                }),
                Some(norm_folder) => {
                    let probe = if norm_folder.is_empty() {
                        "2026-01-01.md".to_string()
                    } else {
                        format!("{norm_folder}/2026-01-01.md")
                    };
                    if !self.is_within_write_roots(&probe) {
                        out.push(ProfileDiagnostic {
                            severity: "warning".to_string(),
                            code: "daily_notes_folder_outside_write_roots".to_string(),
                            message: format!(
                                ".obsidian/daily-notes.json folder '{folder}' is outside configured write_roots {:?}",
                                self.write_roots
                            ),
                        });
                    }
                }
            }
        }

        if let Some(template) = obj
            .get("template")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            match normalize_vault_rel_path(template) {
                None => out.push(ProfileDiagnostic {
                    severity: "warning".to_string(),
                    code: "daily_notes_template_invalid".to_string(),
                    message: format!(
                        ".obsidian/daily-notes.json template '{template}' escapes vault root"
                    ),
                }),
                Some(norm_tpl) => {
                    let with_md = crate::resolver::ensure_md_ext(&norm_tpl);
                    let exists = self.vault_root.join(&with_md).is_file()
                        || self.vault_root.join(&norm_tpl).is_file();
                    if !exists {
                        out.push(ProfileDiagnostic {
                            severity: "warning".to_string(),
                            code: "daily_notes_template_missing".to_string(),
                            message: format!(
                                ".obsidian/daily-notes.json template '{template}' does not exist; `cnx cap` will fall back to the built-in daily template"
                            ),
                        });
                    }
                }
            }
        }

        out
    }
}

fn find_vault_manifest(vault_root: &Path) -> Result<Option<(&'static str, PathBuf)>, ProfileError> {
    for rel in MANIFEST_REL_PATHS {
        let candidate = vault_root.join(rel);
        let meta = match fs::symlink_metadata(&candidate) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            // A non-directory parent along `.agents/config/cognexus` means this candidate is absent.
            Err(err) if err.raw_os_error() == Some(20) => continue,
            Err(source) => {
                return Err(ProfileError::Io {
                    path: candidate,
                    source,
                });
            }
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(ProfileError::InvalidManifestFile {
                path: candidate,
                message: "expected a regular file (symlinks are not permitted)".to_string(),
            });
        }
        let canon = fs::canonicalize(&candidate).map_err(|source| ProfileError::Io {
            path: candidate.clone(),
            source,
        })?;
        if !canon.starts_with(vault_root) {
            return Err(ProfileError::ScopeEscape {
                path: rel.to_string(),
            });
        }
        return Ok(Some((rel, candidate)));
    }
    Ok(None)
}

fn is_publish_cognexus_disabled(cfg_path: &Path) -> bool {
    fs::read_to_string(cfg_path)
        .ok()
        .and_then(|raw| YamlLoader::load_from_str(&raw).ok())
        .and_then(|docs| {
            docs.first()
                .and_then(|d| d["website"]["cognexus"].as_bool())
        })
        == Some(false)
}

fn find_ancestor_vault(cwd: &Path) -> Option<&Path> {
    let mut cursor = Some(cwd);
    while let Some(dir) = cursor {
        if MANIFEST_REL_PATHS
            .iter()
            .any(|rel| fs::symlink_metadata(dir.join(rel)).is_ok())
        {
            return Some(dir);
        }
        cursor = dir.parent();
    }
    None
}

fn read_active_vault_from_file(
    global_state_file: Option<&Path>,
) -> Result<Option<String>, ProfileError> {
    let Some(state_path) = global_state_file else {
        return Ok(None);
    };
    let raw = match fs::read_to_string(state_path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ProfileError::Io {
                path: state_path.to_path_buf(),
                source,
            });
        }
    };
    let state: GlobalState = toml::from_str(&raw).map_err(|e| ProfileError::InvalidToml {
        path: state_path.to_path_buf(),
        message: e.to_string(),
    })?;
    Ok(state.active_vault.filter(|s| !s.trim().is_empty()))
}

fn compile_globset(patterns: &[String]) -> Result<GlobSet, ProfileError> {
    let mut glob_builder = GlobSetBuilder::new();
    for pat in patterns {
        let normalized_pat = pat.replace('\\', "/");
        let clean_pat = normalized_pat.strip_prefix("./").unwrap_or(&normalized_pat);
        let glob = GlobBuilder::new(clean_pat)
            .literal_separator(true)
            .build()
            .map_err(|e| ProfileError::InvalidGlob {
                pattern: pat.clone(),
                message: e.to_string(),
            })?;
        glob_builder.add(glob);
    }
    glob_builder.build().map_err(|e| ProfileError::InvalidGlob {
        pattern: "<globset>".to_string(),
        message: e.to_string(),
    })
}

fn normalize_roots(roots: &[String]) -> Result<Vec<String>, ProfileError> {
    let mut out = Vec::with_capacity(roots.len());
    for r in roots {
        let norm = normalize_vault_rel_path(r)
            .ok_or_else(|| ProfileError::ScopeEscape { path: r.clone() })?;
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    Ok(out)
}

pub(crate) fn is_within_roots(vault_rel_path: &str, roots: &[String]) -> bool {
    for root in roots {
        if root.is_empty() || vault_rel_path == root {
            return true;
        }
        if let Some(rest) = vault_rel_path.strip_prefix(root)
            && rest.starts_with('/')
        {
            return true;
        }
    }
    false
}

fn parse_absolute_env_dir(raw: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let val = raw.filter(|v| !v.is_empty())?;
    let path = PathBuf::from(val);
    path.is_absolute().then_some(path)
}

fn resolve_home_dir(
    primary: Option<&std::ffi::OsStr>,
    secondary: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    parse_absolute_env_dir(primary).or_else(|| parse_absolute_env_dir(secondary))
}

fn resolve_xdg_app_dir(
    xdg_env: Option<&std::ffi::OsStr>,
    home_dir: Option<&Path>,
    default_rel_segments: &[&str],
) -> Option<PathBuf> {
    if let Some(base) = parse_absolute_env_dir(xdg_env) {
        return Some(base.join(XDG_APP_DIR_NAME));
    }
    let mut fallback = home_dir?.to_path_buf();
    for seg in default_rel_segments {
        fallback.push(seg);
    }
    fallback.push(XDG_APP_DIR_NAME);
    Some(fallback)
}

fn resolve_cache_base_dir(
    cnx_cache_override: Option<&std::ffi::OsStr>,
    xdg_cache_env: Option<&std::ffi::OsStr>,
    home_dir: Option<&Path>,
) -> Result<PathBuf, ProfileError> {
    if let Some(raw) = cnx_cache_override.filter(|v| !v.is_empty()) {
        let path = PathBuf::from(raw);
        if !path.is_absolute() {
            return Err(ProfileError::InvalidCacheDir { path });
        }
        return Ok(path);
    }
    resolve_xdg_app_dir(xdg_cache_env, home_dir, &[".cache"]).ok_or(
        ProfileError::HomeDirUnavailable {
            purpose: "XDG cache directory",
        },
    )
}

pub fn user_home_dir() -> Option<PathBuf> {
    let (primary, secondary) = if cfg!(target_os = "windows") {
        (std::env::var_os("USERPROFILE"), std::env::var_os("HOME"))
    } else {
        (std::env::var_os("HOME"), std::env::var_os("USERPROFILE"))
    };
    resolve_home_dir(primary.as_deref(), secondary.as_deref())
}

pub fn default_cache_base_dir() -> Result<PathBuf, ProfileError> {
    let home = user_home_dir();
    resolve_cache_base_dir(
        std::env::var_os("CNX_CACHE_DIR").as_deref(),
        std::env::var_os("XDG_CACHE_HOME").as_deref(),
        home.as_deref(),
    )
}

pub fn global_config_dir() -> Option<PathBuf> {
    let home = user_home_dir();
    resolve_xdg_app_dir(
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        home.as_deref(),
        &[".config"],
    )
}

pub fn global_state_dir() -> Option<PathBuf> {
    let home = user_home_dir();
    resolve_xdg_app_dir(
        std::env::var_os("XDG_STATE_HOME").as_deref(),
        home.as_deref(),
        &[".local", "state"],
    )
}

pub fn global_state_path() -> Option<PathBuf> {
    global_state_dir().map(|dir| dir.join("state.toml"))
}

/// Returns candidate paths to Obsidian's `obsidian.json` vault registry on the current OS
/// (including Windows host registries visible from WSL). Setting `CNX_OBSIDIAN_CONFIG=""`
/// disables Obsidian registry auto-discovery cleanly for hermetic tests.
pub fn obsidian_config_candidates() -> Vec<PathBuf> {
    if let Some(override_val) = std::env::var_os("CNX_OBSIDIAN_CONFIG") {
        if override_val.is_empty() {
            return Vec::new();
        }
        return vec![PathBuf::from(override_val)];
    }

    let mut out = Vec::new();
    if cfg!(target_os = "windows") {
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            out.push(
                PathBuf::from(appdata)
                    .join("obsidian")
                    .join("obsidian.json"),
            );
        }
    } else if cfg!(target_os = "macos") {
        if let Some(home) = user_home_dir() {
            out.push(
                home.join("Library")
                    .join("Application Support")
                    .join("obsidian")
                    .join("obsidian.json"),
            );
        }
    } else {
        if let Some(xdg) = parse_absolute_env_dir(std::env::var_os("XDG_CONFIG_HOME").as_deref()) {
            out.push(xdg.join("obsidian").join("obsidian.json"));
        } else if let Some(home) = user_home_dir() {
            out.push(home.join(".config").join("obsidian").join("obsidian.json"));
        }

        let is_wsl = std::env::var_os("WSL_DISTRO_NAME").is_some()
            || Path::new("/proc/sys/fs/binfmt_misc/WSLInterop").exists();
        if is_wsl && let Ok(entries) = fs::read_dir("/mnt/c/Users") {
            let mut user_paths: Vec<PathBuf> = entries
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name();
                    let name_str = name.to_string_lossy();
                    if matches!(
                        name_str.to_ascii_lowercase().as_str(),
                        "all users" | "default" | "default user" | "public"
                    ) {
                        return None;
                    }
                    let cand = e.path().join("AppData/Roaming/obsidian/obsidian.json");
                    cand.is_file().then_some(cand)
                })
                .collect();
            user_paths.sort();
            out.extend(user_paths);
        }
    }
    out
}

pub fn list_obsidian_vaults() -> Vec<ObsidianVaultEntry> {
    list_obsidian_vaults_from_paths(&obsidian_config_candidates())
}

pub fn list_obsidian_vaults_from_paths(config_paths: &[PathBuf]) -> Vec<ObsidianVaultEntry> {
    read_obsidian_registry(config_paths).unwrap_or_default()
}

/// An unreadable or disabled registry cannot tell us whether Obsidian knows a folder.
pub(crate) fn read_obsidian_registry(config_paths: &[PathBuf]) -> Option<Vec<ObsidianVaultEntry>> {
    let mut found_registry = false;
    let mut dedup: BTreeMap<String, ObsidianVaultEntry> = BTreeMap::new();
    for cfg_path in config_paths {
        let Ok(raw) = fs::read_to_string(cfg_path) else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let Some(vaults_obj) = parsed.get("vaults").and_then(|v| v.as_object()) else {
            continue;
        };
        found_registry = true;
        for (id, meta) in vaults_obj {
            let Some(raw_path) = meta.get("path").and_then(|v| v.as_str()) else {
                continue;
            };
            let trimmed = raw_path.trim();
            if trimmed.is_empty() {
                continue;
            }
            let host_path = map_obsidian_vault_path_to_host(trimmed);
            let exists = host_path.is_dir();
            let canonical_path = if exists {
                fs::canonicalize(&host_path).unwrap_or_else(|_| host_path.clone())
            } else {
                host_path.clone()
            };
            let key = canonical_vault_key(&canonical_path);
            let name = extract_vault_display_name(trimmed, &canonical_path, id);
            let open = meta.get("open").and_then(|v| v.as_bool()).unwrap_or(false);
            let ts = meta.get("ts").and_then(|v| v.as_u64()).unwrap_or(0);
            let candidate = ObsidianVaultEntry {
                id: id.clone(),
                name,
                raw_path: trimmed.to_string(),
                host_path: canonical_path,
                exists,
                open,
                ts,
            };
            match dedup.get(&key) {
                Some(prev)
                    if (prev.exists, prev.open, prev.ts)
                        >= (candidate.exists, candidate.open, candidate.ts) => {}
                _ => {
                    dedup.insert(key, candidate);
                }
            }
        }
    }

    let mut list: Vec<ObsidianVaultEntry> = dedup.into_values().collect();
    list.sort_by(|a, b| {
        b.exists
            .cmp(&a.exists)
            .then_with(|| b.open.cmp(&a.open))
            .then_with(|| b.ts.cmp(&a.ts))
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
    found_registry.then_some(list)
}

#[derive(Debug, Serialize)]
pub struct VaultListItem {
    pub name: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub obsidian_id: Option<String>,
    pub open: bool,
    pub active: bool,
    pub source: &'static str,
}

/// Known vaults in Obsidian order, including unregistered configured and saved roots.
/// The CLI and Float each supply their own resolution of the default vault.
pub fn list_available_vaults(active: Option<&ResolvedVaultProfile>) -> Vec<VaultListItem> {
    let registered = list_obsidian_vaults();
    let saved = global_state_path()
        .and_then(|state_path| {
            read_active_vault_from_file(Some(&state_path))
                .ok()
                .flatten()
        })
        .and_then(|raw| resolve_vault_spec_path(Path::new(&raw), || &registered).ok())
        .and_then(|path| ResolvedVaultProfile::from_vault_root(&path).ok());
    let mut seen = BTreeSet::new();
    let mut items = Vec::new();
    for entry in registered.into_iter().filter(|entry| entry.exists) {
        let key = canonical_vault_key(&entry.host_path);
        let is_active = active.is_some_and(|p| p.canonical_key == key);
        if seen.insert(key) {
            items.push(VaultListItem {
                name: entry.name,
                path: display_clean_path(&entry.host_path),
                obsidian_id: Some(entry.id),
                open: entry.open,
                active: is_active,
                source: "obsidian",
            });
        }
    }
    for (profile, source) in [(active, "configured"), (saved.as_ref(), "active")] {
        if let Some(profile) = profile
            && seen.insert(profile.canonical_key.clone())
        {
            items.push(VaultListItem {
                name: profile.vault_name(),
                path: profile.display_vault_root(),
                obsidian_id: None,
                open: false,
                active: active.is_some_and(|p| p.canonical_key == profile.canonical_key),
                source,
            });
        }
    }
    items
}

pub fn read_active_vault() -> Result<Option<PathBuf>, ProfileError> {
    let Some(state_path) = global_state_path() else {
        return Ok(None);
    };
    let Some(raw) = read_active_vault_from_file(Some(&state_path))? else {
        return Ok(None);
    };
    let resolved = resolve_vault_spec_path(Path::new(&raw), list_obsidian_vaults)?;
    Ok(Some(resolved))
}

/// Persists the default active vault used when running `cnx` outside any vault workspace.
/// Accepts a directory path (relative to `cwd` or absolute) or a registered Obsidian vault name/ID.
pub fn set_active_vault(
    vault_spec: &str,
    cwd: &Path,
) -> Result<ResolvedVaultProfile, ProfileError> {
    let state_path = global_state_path().ok_or(ProfileError::HomeDirUnavailable {
        purpose: "XDG state directory",
    })?;
    let trimmed = vault_spec.trim();
    let candidate = Path::new(trimmed);
    let resolved_path = if candidate.is_dir() {
        candidate.to_path_buf()
    } else if !candidate.is_absolute() && cwd.join(candidate).is_dir() {
        cwd.join(candidate)
    } else {
        resolve_vault_spec_path(candidate, list_obsidian_vaults)?
    };
    let profile = ResolvedVaultProfile::from_vault_root(&resolved_path)?;
    let state = GlobalState {
        active_vault: Some(profile.display_vault_root()),
    };
    let serialized = toml::to_string_pretty(&state).map_err(|e| ProfileError::InvalidToml {
        path: state_path.clone(),
        message: e.to_string(),
    })?;
    if let Some(parent) = state_path.parent() {
        fs::create_dir_all(parent).map_err(|source| ProfileError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    crate::store::atomic_write_bytes(&state_path, "active", serialized.as_bytes()).map_err(
        |err| match err {
            crate::store::StoreError::Io { path, source } => ProfileError::Io { path, source },
            other => ProfileError::Io {
                path: state_path.clone(),
                source: std::io::Error::other(other.to_string()),
            },
        },
    )?;
    Ok(profile)
}

/// Clears the persisted active default vault managed by `cnx active`.
pub fn clear_active_vault() -> Result<bool, ProfileError> {
    let state_path = global_state_path().ok_or(ProfileError::HomeDirUnavailable {
        purpose: "XDG state directory",
    })?;
    // The entire state is one optional selection. Unlink and set's atomic
    // replacement each publish it in a single operation, without a check/use gap.
    match fs::remove_file(&state_path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(ProfileError::Io {
            path: state_path,
            source,
        }),
    }
}

/// Initializes `target_dir` as a CogNexus vault by creating `.agents/config/cognexus/config.toml`
/// atomically (refusing to overwrite an existing config unless `opts.force` is true).
pub fn init_vault(
    target_dir: &Path,
    opts: &InitVaultOptions,
) -> Result<(ResolvedVaultProfile, InitVaultOutcome), ProfileError> {
    if target_dir.exists() && !target_dir.is_dir() {
        return Err(ProfileError::InvalidInitTarget {
            path: target_dir.to_path_buf(),
        });
    }
    if !target_dir.exists() {
        fs::create_dir_all(target_dir).map_err(|source| ProfileError::Io {
            path: target_dir.to_path_buf(),
            source,
        })?;
    }
    let vault_root = fs::canonicalize(target_dir).map_err(|source| ProfileError::Io {
        path: target_dir.to_path_buf(),
        source,
    })?;
    let mut existing_manifest_path: Option<PathBuf> = None;
    for rel in MANIFEST_REL_PATHS {
        let candidate = vault_root.join(rel);
        if fs::symlink_metadata(&candidate).is_ok() {
            if !opts.force {
                return Err(ProfileError::VaultAlreadyInitialized { path: candidate });
            }
            if existing_manifest_path.is_none() {
                existing_manifest_path = Some(candidate);
            }
        }
    }
    let existed = existing_manifest_path.is_some();
    let config_abs =
        existing_manifest_path.unwrap_or_else(|| vault_root.join(VAULT_CONFIG_REL_PATH));
    let preserved_existing: Option<VaultManifest> = if existed {
        find_vault_manifest(&vault_root)?
            .and_then(|(_, path)| fs::read_to_string(path).ok())
            .and_then(|raw| toml::from_str::<VaultManifest>(&raw).ok())
    } else {
        None
    };

    let publish_rel = preserved_existing
        .as_ref()
        .and_then(|m| m.publish_config.as_deref())
        .unwrap_or(".github/jekyll-obsidian.yml");
    let publish_cfg = normalize_vault_rel_path(publish_rel)
        .map(|rel| vault_root.join(rel))
        .unwrap_or_else(|| vault_root.join(".github/jekyll-obsidian.yml"));
    let (coupled_publish, detected_publish_source) = if publish_cfg.is_file() {
        let parsed_doc = fs::read_to_string(&publish_cfg)
            .ok()
            .and_then(|raw| YamlLoader::load_from_str(&raw).ok())
            .and_then(|docs| docs.into_iter().next());
        let disabled = parsed_doc
            .as_ref()
            .is_some_and(|doc| doc["website"]["cognexus"].as_bool() == Some(false));
        let coupled = !disabled
            || preserved_existing
                .as_ref()
                .is_some_and(|m| m.publish_config.is_some());
        let src = if coupled {
            parsed_doc
                .as_ref()
                .and_then(|d| d["website"]["source"].as_str())
                .and_then(normalize_vault_rel_path)
                .map(|norm| {
                    if norm.is_empty() {
                        ".".to_string()
                    } else {
                        norm
                    }
                })
        } else {
            None
        };
        (coupled, src)
    } else {
        (false, None)
    };

    let visibility = opts
        .visibility
        .or_else(|| preserved_existing.as_ref().and_then(|m| m.visibility))
        .unwrap_or(if coupled_publish {
            VaultVisibility::Public
        } else {
            VaultVisibility::Private
        });

    let raw_index_roots = if !opts.index_roots.is_empty() {
        opts.index_roots.clone()
    } else if let Some(ref existing) = preserved_existing {
        existing.index_roots.clone()
    } else if let Some(ref src) = detected_publish_source {
        vec![src.clone()]
    } else {
        vec![".".to_string()]
    };
    let raw_write_roots = if !opts.write_roots.is_empty() {
        opts.write_roots.clone()
    } else if opts.index_roots.is_empty()
        && let Some(ref existing) = preserved_existing
    {
        existing.write_roots.clone()
    } else {
        raw_index_roots.clone()
    };

    let norm_index = normalize_roots(&raw_index_roots)?;
    let norm_write = normalize_roots(&raw_write_roots)?;
    let display_roots = |roots: &[String]| -> Vec<String> {
        roots
            .iter()
            .map(|r| {
                if r.is_empty() {
                    ".".to_string()
                } else {
                    r.clone()
                }
            })
            .collect()
    };
    let manifest_index_roots = display_roots(&norm_index);
    let manifest_write_roots = display_roots(&norm_write);

    #[derive(Serialize)]
    struct SerializedVaultManifest<'a> {
        schema_version: u32,
        visibility: VaultVisibility,
        #[serde(skip_serializing_if = "Option::is_none")]
        write_owner: Option<VaultOwnerOs>,
        index_roots: &'a [String],
        write_roots: &'a [String],
        #[serde(skip_serializing_if = "<[String]>::is_empty")]
        corpus_only_globs: &'a [String],
        #[serde(skip_serializing_if = "<[String]>::is_empty")]
        exclude_globs: &'a [String],
        #[serde(skip_serializing_if = "Option::is_none")]
        publish_config: Option<&'a str>,
        #[serde(skip_serializing_if = "AutolinkConfig::is_default")]
        autolink: &'a AutolinkConfig,
    }

    let default_autolink = AutolinkConfig::default();
    let empty_globs: &[String] = &[];
    let toml_body = toml::to_string_pretty(&SerializedVaultManifest {
        schema_version: SUPPORTED_MANIFEST_SCHEMA_VERSION,
        visibility,
        write_owner: preserved_existing.as_ref().and_then(|m| m.write_owner),
        index_roots: &manifest_index_roots,
        write_roots: &manifest_write_roots,
        corpus_only_globs: preserved_existing
            .as_ref()
            .map_or(empty_globs, |m| m.corpus_only_globs.as_slice()),
        exclude_globs: preserved_existing
            .as_ref()
            .map_or(empty_globs, |m| m.exclude_globs.as_slice()),
        publish_config: preserved_existing
            .as_ref()
            .and_then(|m| m.publish_config.as_deref()),
        autolink: preserved_existing
            .as_ref()
            .map_or(&default_autolink, |m| &m.autolink),
    })
    .map_err(|e| ProfileError::InvalidToml {
        path: config_abs.clone(),
        message: e.to_string(),
    })?;

    if let Some(parent) = config_abs.parent() {
        fs::create_dir_all(parent).map_err(|source| ProfileError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    crate::store::atomic_write_bytes(&config_abs, "init", toml_body.as_bytes()).map_err(|err| {
        match err {
            crate::store::StoreError::Io { path, source } => ProfileError::Io { path, source },
            other => ProfileError::Io {
                path: config_abs.clone(),
                source: std::io::Error::other(other.to_string()),
            },
        }
    })?;

    let profile = ResolvedVaultProfile::from_vault_root(&vault_root)?;
    let outcome = InitVaultOutcome {
        vault_root: profile.display_vault_root(),
        vault_name: profile.vault_name(),
        vault_id: profile.vault_id.clone(),
        config_path: display_clean_path(&config_abs),
        visibility: profile.visibility,
        index_roots: manifest_index_roots,
        write_roots: manifest_write_roots,
        overwritten: existed,
    };
    Ok((profile, outcome))
}

fn map_obsidian_vault_path_to_host(raw_path: &str) -> PathBuf {
    if cfg!(target_os = "windows") || cfg!(target_os = "macos") {
        return PathBuf::from(raw_path);
    }
    let direct = PathBuf::from(raw_path);
    if direct.is_dir() {
        return direct;
    }
    from_windows_host_path_for_wsl(raw_path).unwrap_or(direct)
}

fn extract_vault_display_name(raw_path: &str, host_path: &Path, fallback_id: &str) -> String {
    raw_path
        .split(['/', '\\'])
        .rfind(|seg| !seg.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            host_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| fallback_id.to_string())
}

// Directory paths and WSL translations do not need a registry scan.
fn resolve_vault_spec_path<R: AsRef<[ObsidianVaultEntry]>>(
    spec: &Path,
    load_registry: impl FnOnce() -> R,
) -> Result<PathBuf, ProfileError> {
    if spec.is_dir() {
        return Ok(spec.to_path_buf());
    }
    let spec_str = spec.to_string_lossy();
    let trimmed = spec_str.trim();
    if !cfg!(target_os = "windows")
        && let Some(wsl_path) = from_windows_host_path_for_wsl(trimmed)
        && wsl_path.is_dir()
    {
        return Ok(wsl_path);
    }
    if !trimmed.is_empty() && !trimmed.contains(['/', '\\']) {
        let registered = load_registry();
        let obsidian_vaults = registered.as_ref();
        if let Some(by_id) = obsidian_vaults.iter().find(|v| v.exists && v.id == trimmed) {
            return Ok(by_id.host_path.clone());
        }
        let exact_matches: Vec<&ObsidianVaultEntry> = obsidian_vaults
            .iter()
            .filter(|v| v.exists && v.name == trimmed)
            .collect();
        if exact_matches.len() == 1 {
            return Ok(exact_matches[0].host_path.clone());
        }
        if exact_matches.len() > 1 {
            return Err(ProfileError::AmbiguousVaultName {
                name: trimmed.to_string(),
                candidates: exact_matches
                    .iter()
                    .map(|v| display_clean_path(&v.host_path))
                    .collect(),
            });
        }
        let ci_matches: Vec<&ObsidianVaultEntry> = obsidian_vaults
            .iter()
            .filter(|v| v.exists && v.name.eq_ignore_ascii_case(trimmed))
            .collect();
        if ci_matches.len() == 1 {
            return Ok(ci_matches[0].host_path.clone());
        }
        if ci_matches.len() > 1 {
            return Err(ProfileError::AmbiguousVaultName {
                name: trimmed.to_string(),
                candidates: ci_matches
                    .iter()
                    .map(|v| display_clean_path(&v.host_path))
                    .collect(),
            });
        }
    }
    Ok(spec.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[cfg(windows)]
    fn sample_abs_paths() -> (&'static str, &'static str, &'static str) {
        (r"C:\Users\alice", r"D:\xdg-root", r"E:\cnx-cache")
    }

    #[cfg(not(windows))]
    fn sample_abs_paths() -> (&'static str, &'static str, &'static str) {
        ("/home/alice", "/srv/xdg-root", "/var/cache/cnx-override")
    }

    #[test]
    fn xdg_and_home_resolution_rejects_relative_paths_and_fails_closed_without_tmp_fallback() {
        let (home_raw, xdg_raw, _) = sample_abs_paths();
        let home = Path::new(home_raw);
        let custom_xdg = Path::new(xdg_raw);

        assert_eq!(
            resolve_home_dir(Some(OsStr::new(home_raw)), Some(OsStr::new(xdg_raw))),
            Some(home.to_path_buf())
        );
        assert_eq!(
            resolve_home_dir(Some(OsStr::new("relative/home")), Some(OsStr::new(xdg_raw))),
            Some(custom_xdg.to_path_buf())
        );
        assert_eq!(
            resolve_home_dir(Some(OsStr::new("")), Some(OsStr::new("."))),
            None
        );
        assert_eq!(resolve_home_dir(None, None), None);

        for invalid in [
            None,
            Some(OsStr::new("")),
            Some(OsStr::new("relative/xdg")),
            Some(OsStr::new("./local")),
        ] {
            assert_eq!(
                resolve_xdg_app_dir(invalid, Some(home), &[".local", "state"]),
                Some(home.join(".local").join("state").join("cognexus"))
            );
            assert_eq!(resolve_xdg_app_dir(invalid, None, &[".config"]), None);
        }

        #[cfg(windows)]
        for win_rel in [OsStr::new("C:state"), OsStr::new(r"\state")] {
            assert_eq!(parse_absolute_env_dir(Some(win_rel)), None);
            assert_eq!(
                resolve_xdg_app_dir(Some(win_rel), Some(home), &[".local", "state"]),
                Some(home.join(".local").join("state").join("cognexus"))
            );
        }

        // An explicit absolute XDG_*_HOME works even when HOME / USERPROFILE is unavailable.
        assert_eq!(
            resolve_xdg_app_dir(Some(OsStr::new(xdg_raw)), None, &[".local", "state"]),
            Some(custom_xdg.join("cognexus"))
        );
    }

    #[test]
    fn cache_base_dir_prioritizes_cnx_cache_dir_then_xdg_cache_home_then_home_cache() {
        let (home_raw, xdg_raw, explicit_raw) = sample_abs_paths();
        let home = Path::new(home_raw);
        let xdg_cache = Path::new(xdg_raw);
        let explicit_cache = Path::new(explicit_raw);

        assert_eq!(
            resolve_cache_base_dir(
                Some(OsStr::new(explicit_raw)),
                Some(OsStr::new(xdg_raw)),
                Some(home),
            )
            .unwrap(),
            explicit_cache
        );
        assert_eq!(
            resolve_cache_base_dir(
                Some(OsStr::new("relative/cache")),
                Some(OsStr::new(xdg_raw)),
                Some(home),
            )
            .unwrap_err()
            .error_code(),
            "invalid_cache_dir"
        );
        assert_eq!(
            resolve_cache_base_dir(Some(OsStr::new("")), Some(OsStr::new(xdg_raw)), None).unwrap(),
            xdg_cache.join("cognexus")
        );
        assert_eq!(
            resolve_cache_base_dir(None, None, Some(home)).unwrap(),
            home.join(".cache").join("cognexus")
        );
        assert_eq!(
            resolve_cache_base_dir(None, Some(OsStr::new("relative-cache")), Some(home)).unwrap(),
            home.join(".cache").join("cognexus")
        );
        assert_eq!(
            resolve_cache_base_dir(None, None, None)
                .unwrap_err()
                .error_code(),
            "home_dir_unavailable"
        );
    }
}
