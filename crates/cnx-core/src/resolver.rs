use crate::normalize::fold_str;
use crate::ofm::{ParsedWikilinkTarget, SubpathKind, slugify_heading};
use crate::path_bridge::{normalize_vault_rel_path, resolve_relative_to_dir};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::convert::Infallible;
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteSymbol {
    pub rel_path: String,
    pub title: String,
    pub folded_title: String,
    pub is_corpus_only: bool,
    pub aliases: Vec<String>,
    pub folded_aliases: Vec<String>,
    pub heading_titles_folded: HashSet<String>,
    pub heading_slugs: HashSet<String>,
    pub block_ids: HashSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionKind {
    Resolved,
    BrokenFragment,
    Attachment,
    Ambiguous,
    OutOfScope,
    Missing,
}

impl ResolutionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Resolved => "resolved",
            Self::BrokenFragment => "broken_fragment",
            Self::Attachment => "attachment",
            Self::Ambiguous => "ambiguous",
            Self::OutOfScope => "out_of_scope",
            Self::Missing => "missing",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "resolved" => Some(Self::Resolved),
            "broken_fragment" => Some(Self::BrokenFragment),
            "attachment" => Some(Self::Attachment),
            "ambiguous" => Some(Self::Ambiguous),
            "out_of_scope" => Some(Self::OutOfScope),
            "missing" => Some(Self::Missing),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "resolution_kind", rename_all = "snake_case")]
pub enum LinkResolution {
    Resolved {
        target_id: String,
    },
    BrokenFragment {
        target_id: String,
        subpath_kind: SubpathKind,
        subpath: String,
    },
    Attachment {
        target_path: String,
    },
    Ambiguous {
        candidates: Vec<String>,
    },
    OutOfScope {
        shadow_path: String,
    },
    Missing {
        alias_hint_target: Option<String>,
    },
}

impl LinkResolution {
    pub const fn kind(&self) -> ResolutionKind {
        match self {
            Self::Resolved { .. } => ResolutionKind::Resolved,
            Self::BrokenFragment { .. } => ResolutionKind::BrokenFragment,
            Self::Attachment { .. } => ResolutionKind::Attachment,
            Self::Ambiguous { .. } => ResolutionKind::Ambiguous,
            Self::OutOfScope { .. } => ResolutionKind::OutOfScope,
            Self::Missing { .. } => ResolutionKind::Missing,
        }
    }
}

/// Shared lookup abstraction driving both in-memory `VaultSymbolTable` resolution and
/// incremental single-note SQLite link resolution (`SqliteSymbolLookup`).
pub trait SymbolLookup {
    type Error;

    fn verify_exact_rel_path(
        &self,
        rel_path: &str,
        parsed: &ParsedWikilinkTarget,
    ) -> Result<Option<LinkResolution>, Self::Error>;

    fn resolve_by_folded_rel_path(
        &self,
        folded_rel_path: &str,
        parsed: &ParsedWikilinkTarget,
    ) -> Result<Option<LinkResolution>, Self::Error>;

    fn find_notes_by_folded_basename(&self, folded_stem: &str) -> Result<Vec<String>, Self::Error>;

    fn find_shadows_by_folded_basename(
        &self,
        folded_stem: &str,
    ) -> Result<Vec<String>, Self::Error>;

    fn unique_alias_hint(&self, folded_stem: &str) -> Result<Option<String>, Self::Error>;
}

/// Single authoritative OFM wikilink/embed resolution algorithm shared across full vault
/// rebuilds and targeted incremental syncs.
pub fn resolve_wikilink_with<L: SymbolLookup>(
    lookup: &L,
    source_rel_path: &str,
    parsed: &ParsedWikilinkTarget,
) -> Result<LinkResolution, L::Error> {
    let raw_path: String = parsed.target_path.trim().replace('\\', "/").nfc().collect();

    if raw_path.is_empty() {
        if let Some(res) = lookup.verify_exact_rel_path(source_rel_path, parsed)? {
            return Ok(res);
        }
        return Ok(LinkResolution::Missing {
            alias_hint_target: None,
        });
    }

    if raw_path.contains('/') {
        let source_dir = parent_dir(source_rel_path);
        let candidates = if raw_path.starts_with("./") || raw_path.starts_with("../") {
            resolve_relative_to_dir(source_dir, &raw_path)
                .into_iter()
                .collect::<Vec<_>>()
        } else {
            let mut tries = Vec::new();
            if let Some(rooted) = normalize_vault_rel_path(raw_path.trim_start_matches('/')) {
                tries.push(rooted);
            }
            if !raw_path.starts_with('/')
                && let Some(rel) = resolve_relative_to_dir(source_dir, &raw_path)
                && !tries.contains(&rel)
            {
                tries.push(rel);
            }
            tries
        };

        for cand in candidates {
            let with_md = ensure_md_ext(&cand);
            if let Some(res) = lookup.verify_exact_rel_path(&with_md, parsed)? {
                return Ok(res);
            }
            if let Some(res) = lookup.resolve_by_folded_rel_path(&fold_str(&with_md), parsed)? {
                return Ok(res);
            }
        }

        let norm = normalize_vault_rel_path(raw_path.trim_start_matches('/')).unwrap_or(raw_path);
        if is_non_markdown_attachment_target(&norm) {
            return Ok(LinkResolution::Attachment { target_path: norm });
        }
        return Ok(LinkResolution::Missing {
            alias_hint_target: None,
        });
    }

    let stem = strip_md_ext(&raw_path);
    let folded_stem = fold_str(stem);
    let indexed_matches = lookup.find_notes_by_folded_basename(&folded_stem)?;
    let shadows = lookup.find_shadows_by_folded_basename(&folded_stem)?;

    if indexed_matches.is_empty() {
        if shadows.len() > 1 {
            return Ok(LinkResolution::Ambiguous {
                candidates: shadows
                    .into_iter()
                    .map(|sh| format!("shadow:{sh}"))
                    .collect(),
            });
        }
        if let Some(sh) = shadows.into_iter().next() {
            return Ok(LinkResolution::OutOfScope { shadow_path: sh });
        }
        if is_non_markdown_attachment_target(&raw_path) {
            return Ok(LinkResolution::Attachment {
                target_path: raw_path,
            });
        }
        let alias_hint = lookup.unique_alias_hint(&folded_stem)?;
        Ok(LinkResolution::Missing {
            alias_hint_target: alias_hint,
        })
    } else if indexed_matches.len() + shadows.len() > 1 {
        let mut all_candidates = indexed_matches;
        for sh in shadows {
            all_candidates.push(format!("shadow:{sh}"));
        }
        Ok(LinkResolution::Ambiguous {
            candidates: all_candidates,
        })
    } else if let Some(res) = lookup.verify_exact_rel_path(&indexed_matches[0], parsed)? {
        Ok(res)
    } else {
        Ok(LinkResolution::Missing {
            alias_hint_target: None,
        })
    }
}

/// Returns `true` when `raw_path` ends with a known non-Markdown Obsidian attachment format
/// (image, PDF, audio, video, Canvas, Bases, Excalidraw, archive, or office document),
/// avoiding false classification of dotted concept names such as `[[Node.js]]` or `[[v2.0]]`.
pub fn is_non_markdown_attachment_target(raw_path: &str) -> bool {
    let fname = raw_path.rsplit('/').next().unwrap_or(raw_path);
    let Some(dot_idx) = fname.rfind('.') else {
        return false;
    };
    if dot_idx == 0 || dot_idx + 1 >= fname.len() {
        return false;
    }
    let ext = fname[dot_idx + 1..].to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "svg"
            | "avif"
            | "bmp"
            | "ico"
            | "tif"
            | "tiff"
            | "heic"
            | "pdf"
            | "mp3"
            | "wav"
            | "ogg"
            | "oga"
            | "m4a"
            | "flac"
            | "aac"
            | "3gp"
            | "mp4"
            | "webm"
            | "mov"
            | "mkv"
            | "ogv"
            | "canvas"
            | "base"
            | "excalidraw"
            | "csv"
            | "tsv"
            | "zip"
            | "tar"
            | "gz"
            | "7z"
            | "epub"
            | "docx"
            | "pptx"
            | "xlsx"
    )
}

#[derive(Debug, Clone, Default)]
pub struct VaultSymbolTable {
    pub notes_by_rel_path: BTreeMap<String, NoteSymbol>,
    folded_rel_paths: HashMap<String, Vec<String>>,
    pub notes_by_folded_basename: HashMap<String, Vec<String>>,
    pub shadow_basenames: HashMap<String, Vec<String>>,
    notes_by_folded_alias: HashMap<String, Vec<String>>,
}

impl SymbolLookup for VaultSymbolTable {
    type Error = Infallible;

    fn verify_exact_rel_path(
        &self,
        rel_path: &str,
        parsed: &ParsedWikilinkTarget,
    ) -> Result<Option<LinkResolution>, Self::Error> {
        Ok(self
            .notes_by_rel_path
            .get(rel_path)
            .map(|sym| verify_subpath(sym, parsed)))
    }

    fn resolve_by_folded_rel_path(
        &self,
        folded_rel_path: &str,
        parsed: &ParsedWikilinkTarget,
    ) -> Result<Option<LinkResolution>, Self::Error> {
        let Some(folded_matches) = self.folded_rel_paths.get(folded_rel_path) else {
            return Ok(None);
        };
        if folded_matches.len() == 1 {
            Ok(Some(verify_subpath(
                &self.notes_by_rel_path[&folded_matches[0]],
                parsed,
            )))
        } else if folded_matches.len() > 1 {
            Ok(Some(LinkResolution::Ambiguous {
                candidates: folded_matches.clone(),
            }))
        } else {
            Ok(None)
        }
    }

    fn find_notes_by_folded_basename(&self, folded_stem: &str) -> Result<Vec<String>, Self::Error> {
        Ok(self
            .notes_by_folded_basename
            .get(folded_stem)
            .cloned()
            .unwrap_or_default())
    }

    fn find_shadows_by_folded_basename(
        &self,
        folded_stem: &str,
    ) -> Result<Vec<String>, Self::Error> {
        Ok(self
            .shadow_basenames
            .get(folded_stem)
            .cloned()
            .unwrap_or_default())
    }

    fn unique_alias_hint(&self, folded_stem: &str) -> Result<Option<String>, Self::Error> {
        Ok(self
            .notes_by_folded_alias
            .get(folded_stem)
            .and_then(|v| (v.len() == 1).then(|| v[0].clone())))
    }
}

impl VaultSymbolTable {
    pub fn build(
        notes: impl IntoIterator<Item = NoteSymbol>,
        shadow_rel_paths: impl IntoIterator<Item = String>,
    ) -> Self {
        let mut table = Self::default();
        for note in notes {
            let rel = note.rel_path.clone();
            table
                .folded_rel_paths
                .entry(fold_str(&rel))
                .or_default()
                .push(rel.clone());
            table
                .notes_by_folded_basename
                .entry(note.folded_title.clone())
                .or_default()
                .push(rel.clone());
            if !note.is_corpus_only {
                for folded_alias in &note.folded_aliases {
                    table
                        .notes_by_folded_alias
                        .entry(folded_alias.clone())
                        .or_default()
                        .push(rel.clone());
                }
            }
            table.notes_by_rel_path.insert(rel, note);
        }

        for list in table.folded_rel_paths.values_mut() {
            list.sort();
            list.dedup();
        }
        for list in table.notes_by_folded_basename.values_mut() {
            list.sort();
            list.dedup();
        }
        for list in table.notes_by_folded_alias.values_mut() {
            list.sort();
            list.dedup();
        }

        for shadow_path in shadow_rel_paths {
            let folded = fold_str(basename_stem(&shadow_path));
            table
                .shadow_basenames
                .entry(folded)
                .or_default()
                .push(shadow_path);
        }
        for list in table.shadow_basenames.values_mut() {
            list.sort();
            list.dedup();
        }

        table
    }

    pub fn case_or_nfc_path_collisions(&self) -> Vec<Vec<String>> {
        let mut out: Vec<Vec<String>> = self
            .folded_rel_paths
            .values()
            .filter(|v| v.len() > 1)
            .cloned()
            .collect();
        out.sort();
        out
    }

    pub fn resolve_wikilink(
        &self,
        source_rel_path: &str,
        parsed: &ParsedWikilinkTarget,
    ) -> LinkResolution {
        match resolve_wikilink_with(self, source_rel_path, parsed) {
            Ok(res) => res,
            Err(never) => match never {},
        }
    }
}

pub fn verify_subpath_sets(
    target_rel_path: &str,
    heading_titles_folded: &HashSet<String>,
    heading_slugs: &HashSet<String>,
    block_ids: &HashSet<String>,
    parsed: &ParsedWikilinkTarget,
) -> LinkResolution {
    match (&parsed.subpath_kind, &parsed.subpath) {
        (SubpathKind::None, _) => LinkResolution::Resolved {
            target_id: target_rel_path.to_string(),
        },
        (SubpathKind::Heading, Some(h)) => {
            let folded_h = fold_str(h);
            let slug_h = slugify_heading(h);
            if heading_titles_folded.contains(&folded_h)
                || (!slug_h.is_empty() && heading_slugs.contains(&slug_h))
            {
                LinkResolution::Resolved {
                    target_id: target_rel_path.to_string(),
                }
            } else {
                LinkResolution::BrokenFragment {
                    target_id: target_rel_path.to_string(),
                    subpath_kind: SubpathKind::Heading,
                    subpath: h.clone(),
                }
            }
        }
        (SubpathKind::Block, Some(b)) => {
            if block_ids.contains(b) {
                LinkResolution::Resolved {
                    target_id: target_rel_path.to_string(),
                }
            } else {
                LinkResolution::BrokenFragment {
                    target_id: target_rel_path.to_string(),
                    subpath_kind: SubpathKind::Block,
                    subpath: b.clone(),
                }
            }
        }
        (kind, None) => LinkResolution::BrokenFragment {
            target_id: target_rel_path.to_string(),
            subpath_kind: *kind,
            subpath: String::new(),
        },
    }
}

fn verify_subpath(target: &NoteSymbol, parsed: &ParsedWikilinkTarget) -> LinkResolution {
    verify_subpath_sets(
        &target.rel_path,
        &target.heading_titles_folded,
        &target.heading_slugs,
        &target.block_ids,
        parsed,
    )
}

pub fn basename_stem(rel_path: &str) -> &str {
    let fname = rel_path.rsplit('/').next().unwrap_or(rel_path);
    strip_md_ext(fname)
}

pub fn strip_md_ext(s: &str) -> &str {
    if s.len() > 3 && s.as_bytes()[s.len() - 3..].eq_ignore_ascii_case(b".md") {
        &s[..s.len() - 3]
    } else {
        s
    }
}

pub fn ensure_md_ext(s: &str) -> String {
    if s.len() >= 3 && s.as_bytes()[s.len() - 3..].eq_ignore_ascii_case(b".md") {
        s.to_string()
    } else {
        format!("{s}.md")
    }
}

/// Extracts the folded basename stem of a link target for backlink invalidation when a note
/// or shadow file with that basename is added, removed, or changes anchors.
pub fn extract_folded_link_basename(raw_target: &str) -> String {
    let base = raw_target.split('#').next().unwrap_or(raw_target).trim();
    let last_seg = base.replace('\\', "/");
    let stem = basename_stem(last_seg.trim_start_matches('/'));
    fold_str(stem)
}

/// Extracts the folded unresolved target identity preserving explicit directory prefixes
/// so `[[a/Foo]]` and `[[b/Foo]]` remain distinct in the unresolved backlog.
pub fn extract_folded_target_identity(source_rel_path: &str, raw_target: &str) -> String {
    let base: String = raw_target
        .split('#')
        .next()
        .unwrap_or(raw_target)
        .trim()
        .replace('\\', "/")
        .nfc()
        .collect();
    if base.is_empty() {
        return String::new();
    }
    if base.contains('/') {
        let resolved = if base.starts_with("./") || base.starts_with("../") {
            resolve_relative_to_dir(parent_dir(source_rel_path), &base).unwrap_or(base)
        } else {
            normalize_vault_rel_path(base.trim_start_matches('/')).unwrap_or(base)
        };
        fold_str(strip_md_ext(&resolved))
    } else {
        fold_str(strip_md_ext(&base))
    }
}

/// Normalizes a query string into the same folded target identity space as `extract_folded_target_identity`.
pub fn extract_folded_query_target(raw_query: &str) -> String {
    let base: String = raw_query
        .split('#')
        .next()
        .unwrap_or(raw_query)
        .trim()
        .replace('\\', "/")
        .nfc()
        .collect();
    if base.is_empty() {
        return String::new();
    }
    if base.contains('/') {
        let norm = normalize_vault_rel_path(base.trim_start_matches('/')).unwrap_or(base);
        fold_str(strip_md_ext(&norm))
    } else {
        fold_str(strip_md_ext(&base))
    }
}

fn parent_dir(rel_path: &str) -> &str {
    match rel_path.rfind('/') {
        Some(idx) => &rel_path[..idx],
        None => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_and_ensure_md_ext_never_panic_on_multibyte_boundaries() {
        for probe in ["中x", "概念A", "aé", "😀a", ".md", "中.md", "概念A.MD"] {
            let stripped = strip_md_ext(probe);
            let ensured = ensure_md_ext(probe);
            assert!(ensured.to_ascii_lowercase().ends_with(".md"));
            assert!(!stripped.is_empty() || probe.is_empty());
        }
        assert_eq!(strip_md_ext("概念A"), "概念A");
        assert_eq!(strip_md_ext("中x"), "中x");
        assert_eq!(strip_md_ext("概念A.md"), "概念A");
        assert_eq!(strip_md_ext(".md"), ".md");
    }

    #[test]
    fn target_identity_preserves_distinct_paths() {
        assert_ne!(
            extract_folded_target_identity("docs/Note.md", "a/Foo"),
            extract_folded_target_identity("docs/Note.md", "b/Foo")
        );
        assert_eq!(
            extract_folded_target_identity("docs/sub/Note.md", "../a/Foo.md#Sec"),
            "docs/a/foo"
        );
    }

    #[test]
    fn classifies_obsidian_attachments_without_hiding_dotted_concept_names() {
        let table = VaultSymbolTable::default();
        assert_eq!(
            table.resolve_wikilink(
                "docs/Note.md",
                &crate::ofm::parse_wikilink_target("assets/paper.pdf#page=3")
            ),
            LinkResolution::Attachment {
                target_path: "assets/paper.pdf".to_string(),
            }
        );
        assert_eq!(
            table.resolve_wikilink(
                "docs/Note.md",
                &crate::ofm::parse_wikilink_target("diagram.png")
            ),
            LinkResolution::Attachment {
                target_path: "diagram.png".to_string(),
            }
        );
        assert_eq!(
            table.resolve_wikilink(
                "docs/Note.md",
                &crate::ofm::parse_wikilink_target("Node.js")
            ),
            LinkResolution::Missing {
                alias_hint_target: None,
            }
        );
    }
}
