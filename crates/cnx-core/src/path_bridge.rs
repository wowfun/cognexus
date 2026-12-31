use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlatformOs {
    Linux,
    Windows,
    MacOs,
}

/// Semantic role aliases distinguishing the runtime host OS (`HostOs`) from a vault's
/// configured write-owning OS (`VaultOwnerOs`) at profile and gate call sites.
pub type HostOs = PlatformOs;
pub type VaultOwnerOs = PlatformOs;

impl PlatformOs {
    pub fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Linux
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Windows => "windows",
            Self::MacOs => "macos",
        }
    }
}

/// Normalizes a filesystem path string from Windows drive (`D:\Projects\foo`, `\\?\D:\...`),
/// Windows UNC (`\\nas\share\vault`, `\\?\UNC\nas\share\vault`), WSL (`/mnt/d/Projects/foo`),
/// or POSIX (`/home/user/foo`) into a canonical cross-OS vault key:
/// - `win-drive://d/Projects/foo` for Windows drive paths and WSL `/mnt/<drive>` mounts
/// - `win-unc://nas/share/vault` for Windows UNC network shares
/// - `linux-fs:///home/user/foo` for native POSIX paths
pub(crate) fn canonical_vault_key_from_str(raw_path: &str) -> String {
    let trimmed = raw_path.trim();

    if let Some(unc) = extract_windows_unc_tail(trimmed) {
        let unified = unc.replace('\\', "/");
        let collapsed = collapse_slashes_and_trim(&unified);
        let mut parts = collapsed.splitn(2, '/');
        let server = parts.next().unwrap_or("").to_ascii_lowercase();
        let rest = parts.next().unwrap_or("");
        let clean = if rest.is_empty() {
            server
        } else {
            format!("{server}/{}", rest.nfc().collect::<String>())
        };
        return format!("win-unc://{clean}");
    }

    let stripped = trimmed
        .strip_prefix(r"\\?\")
        .or_else(|| trimmed.strip_prefix(r"\\.\"))
        .unwrap_or(trimmed);

    let bytes = stripped.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest = stripped[2..].replace('\\', "/");
        let clean = collapse_slashes_and_trim(&rest).nfc().collect::<String>();
        return if clean.is_empty() {
            format!("win-drive://{drive}")
        } else {
            format!("win-drive://{drive}/{clean}")
        };
    }

    let normalized_slashes = stripped.replace('\\', "/");
    if let Some(after_mnt) = normalized_slashes.strip_prefix("/mnt/") {
        let mut parts = after_mnt.splitn(2, '/');
        if let Some(drive_seg) = parts.next()
            && drive_seg.len() == 1
            && drive_seg.as_bytes()[0].is_ascii_alphabetic()
        {
            let drive = (drive_seg.as_bytes()[0] as char).to_ascii_lowercase();
            let rest = parts.next().unwrap_or("");
            let clean = collapse_slashes_and_trim(rest).nfc().collect::<String>();
            return if clean.is_empty() {
                format!("win-drive://{drive}")
            } else {
                format!("win-drive://{drive}/{clean}")
            };
        }
    }

    let clean = collapse_slashes_and_trim(&normalized_slashes)
        .nfc()
        .collect::<String>();
    format!("linux-fs:///{clean}")
}

pub fn canonical_vault_key(path: &Path) -> String {
    canonical_vault_key_from_str(&path.to_string_lossy())
}

/// Formats a filesystem path for human and JSON output, stripping Windows extended-length
/// verbatim prefixes (`\\?\D:\...` -> `D:\...`, `\\?\UNC\server\share` -> `\\server\share`).
pub fn display_clean_path(path: &Path) -> String {
    display_clean_path_str(&path.to_string_lossy())
}

pub fn display_clean_path_str(raw: &str) -> String {
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.to_string()
    }
}

/// Returns `true` when running inside Windows Subsystem for Linux (WSL).
pub fn is_wsl_environment() -> bool {
    cfg!(target_os = "linux")
        && (std::env::var_os("WSL_DISTRO_NAME").is_some()
            || Path::new("/proc/sys/fs/binfmt_misc/WSLInterop").exists())
}

/// Converts a canonical POSIX/WSL `/mnt/<drive>/...` path (or Windows path) into a Windows
/// host path (`D:\...`) suitable for `Obsidian.com` and `obsidian://open?path=...` from WSL or Windows.
/// On native Linux (outside WSL), POSIX `/mnt/<letter>/...` mount paths are NOT rewritten as Windows drives.
pub fn to_windows_host_path(path: &Path) -> Option<String> {
    to_windows_host_path_inner(
        &path.to_string_lossy(),
        cfg!(target_os = "windows") || is_wsl_environment(),
    )
}

pub fn to_windows_host_path_from_str(raw_path: &str) -> Option<String> {
    to_windows_host_path_inner(raw_path, true)
}

fn to_windows_host_path_inner(raw_path: &str, translate_wsl_mounts: bool) -> Option<String> {
    let trimmed = raw_path.trim();
    if let Some(unc) = extract_windows_unc_tail(trimmed) {
        let clean = unc
            .replace('/', "\\")
            .split('\\')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\\");
        return (!clean.is_empty()).then(|| format!(r"\\{clean}"));
    }
    let stripped = trimmed
        .strip_prefix(r"\\?\")
        .or_else(|| trimmed.strip_prefix(r"\\.\"))
        .unwrap_or(trimmed);

    let bytes = stripped.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_uppercase();
        let rest = stripped[2..].replace('/', "\\");
        let clean = rest
            .split('\\')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\\");
        return Some(if clean.is_empty() {
            format!("{drive}:\\")
        } else {
            format!("{drive}:\\{clean}")
        });
    }

    if translate_wsl_mounts {
        let normalized = stripped.replace('\\', "/");
        if let Some(after_mnt) = normalized.strip_prefix("/mnt/") {
            let mut parts = after_mnt.splitn(2, '/');
            if let Some(drive_seg) = parts.next()
                && drive_seg.len() == 1
                && drive_seg.as_bytes()[0].is_ascii_alphabetic()
            {
                let drive = (drive_seg.as_bytes()[0] as char).to_ascii_uppercase();
                let rest = parts.next().unwrap_or("");
                let clean = collapse_slashes_and_trim(rest).replace('/', "\\");
                return Some(if clean.is_empty() {
                    format!("{drive}:\\")
                } else {
                    format!("{drive}:\\{clean}")
                });
            }
        }
    }

    None
}

/// Converts a Windows drive path (`D:\Projects\cognexus`, `\\?\D:\...`) or WSL UNC path
/// (`\\wsl$\<distro>\...`, `\\wsl.localhost\<distro>\...`) into a WSL mount path
/// (`/mnt/d/Projects/cognexus` or `/...`) when running on Linux/WSL.
pub fn from_windows_host_path_for_wsl(raw_path: &str) -> Option<PathBuf> {
    let trimmed = raw_path.trim();
    if let Some(unc) = extract_windows_unc_tail(trimmed) {
        let unified = unc.replace('\\', "/");
        let mut parts = unified.splitn(3, '/');
        let host = parts.next().unwrap_or("");
        let distro = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("");
        if (host.eq_ignore_ascii_case("wsl$") || host.eq_ignore_ascii_case("wsl.localhost"))
            && !distro.is_empty()
        {
            let current_distro = std::env::var("WSL_DISTRO_NAME").ok();
            if current_distro
                .as_deref()
                .is_some_and(|d| d.eq_ignore_ascii_case(distro))
            {
                let clean = collapse_slashes_and_trim(rest);
                return Some(if clean.is_empty() {
                    PathBuf::from("/")
                } else {
                    PathBuf::from(format!("/{clean}"))
                });
            }
        }
        return None;
    }

    let stripped = trimmed
        .strip_prefix(r"\\?\")
        .or_else(|| trimmed.strip_prefix(r"\\.\"))
        .unwrap_or(trimmed);
    let bytes = stripped.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest = stripped[2..].replace('\\', "/");
        let clean = collapse_slashes_and_trim(&rest);
        return Some(if clean.is_empty() {
            PathBuf::from(format!("/mnt/{drive}"))
        } else {
            PathBuf::from(format!("/mnt/{drive}/{clean}"))
        });
    }
    None
}

/// Derives the 16-hex-character (64-bit) cross-OS vault identifier.
/// The full `canonical_key` is additionally persisted and verified inside SQLite `meta`
/// so a hypothetical 64-bit prefix collision can never cause silent cross-vault contamination.
pub fn derive_vault_id(canonical_key: &str) -> String {
    let payload = format!("cnx-vault-v1:{canonical_key}");
    let hash = blake3::hash(payload.as_bytes());
    hash.to_hex()[..16].to_string()
}

/// Normalizes a relative path within a vault (`/` separators, resolves `.` and `..`) WITHOUT
/// altering the on-disk Unicode normalization (preserving NFD filenames for disk I/O while
/// `folded_rel_path` / `folded_title` handle NFC + case-folded lookup).
/// Returns `None` if the path attempts to traverse above the root (`..` underflow).
pub fn normalize_vault_rel_path(raw: &str) -> Option<String> {
    let unified = raw.trim().replace('\\', "/");
    let mut stack: Vec<&str> = Vec::new();
    for seg in unified.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            stack.pop()?;
        } else {
            stack.push(seg);
        }
    }
    Some(stack.join("/"))
}

/// Resolves a relative reference from `base_dir` without permitting escape above the vault root.
pub fn resolve_relative_to_dir(base_dir: &str, rel_target: &str) -> Option<String> {
    let combined = if base_dir.is_empty() || base_dir == "." {
        rel_target.to_string()
    } else {
        format!("{base_dir}/{rel_target}")
    };
    normalize_vault_rel_path(&combined)
}

fn extract_windows_unc_tail(trimmed: &str) -> Option<&str> {
    if trimmed.len() >= 8 && trimmed.as_bytes()[..8].eq_ignore_ascii_case(br"\\?\UNC\") {
        return Some(&trimmed[8..]);
    }
    if !trimmed.starts_with(r"\\?\")
        && !trimmed.starts_with(r"\\.\")
        && let Some(rest) = trimmed.strip_prefix(r"\\")
        && !rest.is_empty()
    {
        return Some(rest);
    }
    None
}

fn collapse_slashes_and_trim(input: &str) -> String {
    input
        .split('/')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wsl_windows_and_unc_derive_canonical_vault_ids() {
        let wsl = canonical_vault_key_from_str("/mnt/d/Projects/cognexus/");
        let win = canonical_vault_key_from_str(r"D:\Projects\cognexus");
        let win_verbatim = canonical_vault_key_from_str(r"\\?\d:\Projects\cognexus\");
        assert_eq!(wsl, "win-drive://d/Projects/cognexus");
        assert_eq!(wsl, win);
        assert_eq!(wsl, win_verbatim);
        assert_eq!(derive_vault_id(&wsl), derive_vault_id(&win));

        let unc_plain = canonical_vault_key_from_str(r"\\NAS\Share\vault\");
        let unc_verbatim = canonical_vault_key_from_str(r"\\?\UNC\nas\Share\vault");
        let unc_other = canonical_vault_key_from_str(r"\\?\UNC\other-nas\Share\vault");
        let local_unc_named = canonical_vault_key_from_str("/UNC/nas/Share/vault");
        assert_eq!(unc_plain, "win-unc://nas/Share/vault");
        assert_eq!(unc_plain, unc_verbatim);
        assert_ne!(unc_plain, unc_other);
        assert_ne!(unc_plain, local_unc_named);
        assert_eq!(
            to_windows_host_path_from_str(r"\\?\UNC\nas\Share\vault\docs\A.md").as_deref(),
            Some(r"\\nas\Share\vault\docs\A.md")
        );
    }

    #[test]
    fn normalize_rel_path_rejects_root_escape_and_preserves_nfd_disk_bytes() {
        assert_eq!(
            normalize_vault_rel_path("docs/a/../Term.md").as_deref(),
            Some("docs/Term.md")
        );
        assert_eq!(normalize_vault_rel_path("../outside.md"), None);
        assert_eq!(resolve_relative_to_dir("docs", "../../outside.md"), None);
        let nfd = "docs/Cafe\u{0301}.md";
        assert_eq!(normalize_vault_rel_path(nfd).as_deref(), Some(nfd));
        assert_eq!(
            to_windows_host_path_from_str("/mnt/d/Projects/cognexus/docs/Auto Link.md").as_deref(),
            Some(r"D:\Projects\cognexus\docs\Auto Link.md")
        );
        assert_eq!(
            from_windows_host_path_for_wsl(r"D:\Projects\cognexus"),
            Some(PathBuf::from("/mnt/d/Projects/cognexus"))
        );
        assert_eq!(
            from_windows_host_path_for_wsl(r"\\?\c:\Users\alice\Notes\"),
            Some(PathBuf::from("/mnt/c/Users/alice/Notes"))
        );
    }
}
