use crate::lexicon::{ConceptLexicon, LexiconPattern, is_word_like_non_cjk};
use crate::normalize::{NormalizedText, fold_str, is_identity_byte_mapping_safe};
use crate::ofm::is_span_overlapping;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImplicitMentionHit {
    pub segment_id: i64,
    pub target_id: String,
    pub utf8_start: usize,
    pub utf8_end: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchProposal {
    pub vault_id: String,
    pub source_rel_path: String,
    pub source_blake3: String,
    pub target_id: String,
    pub line: u32,
    pub utf8_start: usize,
    pub utf8_end: usize,
    pub expected_slice: String,
    pub replacement: String,
}

pub struct ProseSegmentSlice<'a> {
    pub segment_id: i64,
    pub utf8_start: usize,
    pub raw_text: &'a str,
}

/// Scans prose segments during `sync` to persist boundary-verified `ImplicitMentionHit` records.
/// Uses Aho-Corasick overlapping pattern scan + non-CJK word-boundary verification + deterministic
/// greedy leftmost-longest selection, matching upstream `jekyll-obsidian` `AutoLinker`.
/// Read-time `PatchProposal` generation derives proposals directly from persisted `implicit_mentions`
/// and `links` without re-scanning prose or rebuilding the lexicon.
pub fn extract_segment_implicit_mentions(
    source_rel_path: &str,
    segments: &[ProseSegmentSlice<'_>],
    protected_spans: &[(usize, usize)],
    lexicon: &ConceptLexicon,
) -> Vec<ImplicitMentionHit> {
    let Some(ac) = lexicon.automaton() else {
        return Vec::new();
    };

    struct Candidate<'a> {
        segment_id: i64,
        file_start: usize,
        file_end: usize,
        target_id: &'a str,
    }

    let mut implicit_mentions = Vec::new();

    for seg in segments {
        if seg.raw_text.is_empty() {
            continue;
        }
        let identity_safe = is_identity_byte_mapping_safe(seg.raw_text);
        let folded = if identity_safe {
            seg.raw_text.to_ascii_lowercase()
        } else {
            fold_str(seg.raw_text)
        };
        let mut lazy_norm: Option<NormalizedText> = None;
        let mut fallback_to_eager = false;
        let mut qualified: Vec<Candidate<'_>> = Vec::new();

        for mat in ac.find_overlapping_iter(&folded) {
            let pat = &lexicon.patterns[mat.pattern().as_usize()];
            if pat.target_id == source_rel_path {
                continue;
            }

            let f_start = mat.start();
            let f_end = mat.end();
            if !passes_boundary_alignment(&folded, f_start, f_end, pat) {
                continue;
            }

            let mapped_range = if identity_safe {
                let bytes = folded.as_bytes();
                let not_mid_crlf = |p: usize| {
                    !(p > 0 && p < bytes.len() && bytes[p - 1] == b'\r' && bytes[p] == b'\n')
                };
                (folded.is_char_boundary(f_start)
                    && folded.is_char_boundary(f_end)
                    && not_mid_crlf(f_start)
                    && not_mid_crlf(f_end))
                .then_some((f_start, f_end))
            } else {
                let norm = lazy_norm.get_or_insert_with(|| NormalizedText::new(seg.raw_text));
                if norm.folded != folded {
                    fallback_to_eager = true;
                    break;
                }
                norm.map_range(f_start, f_end)
            };
            let Some((rel_start, rel_end)) = mapped_range else {
                continue;
            };

            let file_start = seg.utf8_start + rel_start;
            let file_end = seg.utf8_start + rel_end;
            if is_span_overlapping(protected_spans, file_start, file_end) {
                continue;
            }

            qualified.push(Candidate {
                segment_id: seg.segment_id,
                file_start,
                file_end,
                target_id: pat.target_id.as_str(),
            });
        }

        if fallback_to_eager && let Some(ref norm) = lazy_norm {
            qualified.clear();
            for mat in ac.find_overlapping_iter(&norm.folded) {
                let pat = &lexicon.patterns[mat.pattern().as_usize()];
                if pat.target_id == source_rel_path {
                    continue;
                }
                let f_start = mat.start();
                let f_end = mat.end();
                if !passes_boundary_alignment(&norm.folded, f_start, f_end, pat) {
                    continue;
                }
                let Some((rel_start, rel_end)) = norm.map_range(f_start, f_end) else {
                    continue;
                };
                let file_start = seg.utf8_start + rel_start;
                let file_end = seg.utf8_start + rel_end;
                if is_span_overlapping(protected_spans, file_start, file_end) {
                    continue;
                }
                qualified.push(Candidate {
                    segment_id: seg.segment_id,
                    file_start,
                    file_end,
                    target_id: pat.target_id.as_str(),
                });
            }
        }

        if qualified.is_empty() {
            continue;
        }

        qualified.sort_by(|a, b| {
            a.file_start
                .cmp(&b.file_start)
                .then_with(|| (b.file_end - b.file_start).cmp(&(a.file_end - a.file_start)))
                .then_with(|| a.target_id.cmp(b.target_id))
        });

        let mut last_end = 0usize;
        for cand in qualified {
            if cand.file_start < last_end {
                continue;
            }
            implicit_mentions.push(ImplicitMentionHit {
                segment_id: cand.segment_id,
                target_id: cand.target_id.to_string(),
                utf8_start: cand.file_start,
                utf8_end: cand.file_end,
            });
            last_end = cand.file_end;
        }
    }

    implicit_mentions
}

fn passes_boundary_alignment(
    folded_doc: &str,
    f_start: usize,
    f_end: usize,
    pat: &LexiconPattern,
) -> bool {
    if pat.check_left_word_boundary
        && f_start > 0
        && let Some(prev) = folded_doc[..f_start].chars().next_back()
        && is_word_like_non_cjk(prev)
    {
        return false;
    }
    if pat.check_right_word_boundary
        && f_end < folded_doc.len()
        && let Some(next) = folded_doc[f_end..].chars().next()
        && is_word_like_non_cjk(next)
    {
        return false;
    }
    true
}
