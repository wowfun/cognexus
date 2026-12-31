use unicode_normalization::{IsNormalized, UnicodeNormalization, is_nfc_quick};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug, Clone)]
enum BoundaryMapping {
    /// Fast zero-allocation mapping used whenever every character in `raw` is a standalone
    /// 1:1 byte-length-preserving grapheme cluster (ASCII without CR, precomposed CJK).
    Identity,
    /// Full byte-level cluster boundary table for text containing combining marks, decomposed
    /// accents, multi-character case/compatibility folds (`ß -> ss`, `ǅ -> dž`, `և -> եւ`,
    /// `ᾈ -> ἀι`, `İ -> i\u{0307}`), fullwidth ASCII, CR, or emoji sequences.
    ClusterTable(Vec<Option<u32>>),
}

#[derive(Debug, Clone)]
pub struct NormalizedText {
    pub folded: String,
    mapping: BoundaryMapping,
}

impl NormalizedText {
    pub fn new(raw: &str) -> Self {
        if is_identity_byte_mapping_safe(raw) {
            return Self {
                folded: raw.to_ascii_lowercase(),
                mapping: BoundaryMapping::Identity,
            };
        }

        let mut folded = String::with_capacity(raw.len());
        let mut boundary_map = Vec::with_capacity(raw.len() + 1);
        let mut scratch = String::with_capacity(16);

        for (raw_start, cluster) in raw.grapheme_indices(true) {
            let folded_start = folded.len();
            fold_str_into(cluster, &mut folded, &mut scratch);
            let folded_len = folded.len() - folded_start;
            let raw_offset = u32::try_from(raw_start).expect("segment exceeds 4 GiB");
            if folded_len > 0 {
                boundary_map.push(Some(raw_offset));
                boundary_map.resize(boundary_map.len() + folded_len - 1, None);
            }
        }

        let raw_end = u32::try_from(raw.len()).expect("segment exceeds 4 GiB");
        boundary_map.push(Some(raw_end));

        debug_assert_eq!(boundary_map.len(), folded.len() + 1);
        Self {
            folded,
            mapping: BoundaryMapping::ClusterTable(boundary_map),
        }
    }

    /// Maps a byte range `[folded_start..folded_end]` in `self.folded` back to the exact
    /// 0-based UTF-8 byte range in the original string, returning `None` if either endpoint
    /// splits an original grapheme cluster.
    pub fn map_range(&self, folded_start: usize, folded_end: usize) -> Option<(usize, usize)> {
        if folded_start > folded_end || folded_end > self.folded.len() {
            return None;
        }
        match &self.mapping {
            BoundaryMapping::Identity => {
                let bytes = self.folded.as_bytes();
                let not_mid_crlf = |p: usize| {
                    !(p > 0 && p < bytes.len() && bytes[p - 1] == b'\r' && bytes[p] == b'\n')
                };
                (self.folded.is_char_boundary(folded_start)
                    && self.folded.is_char_boundary(folded_end)
                    && not_mid_crlf(folded_start)
                    && not_mid_crlf(folded_end))
                .then_some((folded_start, folded_end))
            }
            BoundaryMapping::ClusterTable(table) => {
                let raw_start = (*table.get(folded_start)?)? as usize;
                let raw_end = (*table.get(folded_end)?)? as usize;
                (raw_start <= raw_end).then_some((raw_start, raw_end))
            }
        }
    }

    pub fn find_folded_needle(&self, folded_needle: &str) -> Vec<(usize, usize)> {
        if folded_needle.is_empty() {
            return Vec::new();
        }
        let mut hits = Vec::new();
        let mut search_from = 0usize;
        while search_from <= self.folded.len() {
            let Some(rel_pos) = self.folded[search_from..].find(folded_needle) else {
                break;
            };
            let f_start = search_from + rel_pos;
            let f_end = f_start + folded_needle.len();
            if let Some(raw_range) = self.map_range(f_start, f_end) {
                hits.push(raw_range);
                search_from = f_end;
            } else {
                let next_step = self.folded[f_start..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
                search_from = f_start + next_step;
            }
        }
        hits
    }
}

/// Returns `true` when every character in `s` is guaranteed to be a standalone grapheme
/// cluster whose folded NFC form preserves exact UTF-8 byte offsets via simple ASCII lowercasing.
pub fn is_identity_byte_mapping_safe(s: &str) -> bool {
    if s.is_ascii() {
        return true;
    }
    s.chars().all(|ch| {
        if ch.is_ascii() {
            true
        } else {
            // Caseless, NFC-inert standalone 3-byte UTF-8 characters:
            // CJK punctuation (excluding U+302A..302F combining marks) and CJK Unified Ideographs.
            // Fullwidth ASCII (U+FF01..U+FF5E) folds to 1-byte halfwidth ASCII via `ClusterTable`.
            matches!(ch as u32, 0x3000..=0x3029 | 0x3400..=0x4DBF | 0x4E00..=0x9FFF)
        }
    })
}

/// Normalizes a string for case- and composition-insensitive matching:
/// folds fullwidth ASCII (`U+FF01..=U+FF5E`) to halfwidth, expands Unicode multi-character
/// case-folding / ligature / titlecase-digraph / Greek-iota-subscript / Armenian-ligature
/// forms, applies Unicode `char::to_lowercase()`, and canonicalizes to NFC.
pub fn fold_str(input: &str) -> String {
    if is_identity_byte_mapping_safe(input) {
        return input.to_ascii_lowercase();
    }
    let mut buf = String::with_capacity(input.len());
    for ch in input.chars() {
        push_case_fold(ch, &mut buf);
    }
    if is_nfc_quick(buf.chars()) == IsNormalized::Yes {
        buf
    } else {
        buf.nfc().collect()
    }
}

/// Streams case-folding + NFC canonicalization of `input` directly into `out`, reusing `scratch`
/// to avoid per-grapheme heap allocations inside `NormalizedText::new`.
fn fold_str_into(input: &str, out: &mut String, scratch: &mut String) {
    if input.is_ascii() {
        for b in input.bytes() {
            out.push(b.to_ascii_lowercase() as char);
        }
        return;
    }
    scratch.clear();
    for ch in input.chars() {
        push_case_fold(ch, scratch);
    }
    if is_nfc_quick(scratch.chars()) == IsNormalized::Yes {
        out.push_str(scratch);
    } else {
        out.extend(scratch.nfc());
    }
}

fn push_case_fold(ch: char, out: &mut String) {
    match ch {
        // German sharp s & Latin typographic / Slavic digraph ligatures
        'ß' | 'ẞ' => out.push_str("ss"),
        'ﬁ' => out.push_str("fi"),
        'ﬂ' => out.push_str("fl"),
        'ﬀ' => out.push_str("ff"),
        'ﬃ' => out.push_str("ffi"),
        'ﬄ' => out.push_str("ffl"),
        'ﬅ' | 'ﬆ' => out.push_str("st"),
        'Ǆ' | 'ǅ' | 'ǆ' => out.push_str("dž"),
        'Ǉ' | 'ǈ' | 'ǉ' => out.push_str("lj"),
        'Ǌ' | 'ǋ' | 'ǌ' => out.push_str("nj"),
        'Ǳ' | 'ǲ' | 'ǳ' => out.push_str("dz"),
        'ŉ' => out.push_str("\u{02bc}n"),
        'ǰ' => out.push_str("j\u{030c}"),
        'ẖ' => out.push_str("h\u{0331}"),
        'ẗ' => out.push_str("t\u{0308}"),
        'ẘ' => out.push_str("w\u{030a}"),
        'ẙ' => out.push_str("y\u{030a}"),
        'ẚ' => out.push_str("a\u{02be}"),
        // Armenian ligatures (Unicode CaseFolding.txt full mappings)
        'և' => out.push_str("եւ"),
        '\u{FB13}' => out.push_str("մն"),
        '\u{FB14}' => out.push_str("մե"),
        '\u{FB15}' => out.push_str("մի"),
        '\u{FB16}' => out.push_str("վն"),
        '\u{FB17}' => out.push_str("մխ"),
        // Greek contextual/symbol variants & iota-subscript / prosgegrammeni full folds
        'ς' => out.push('σ'),
        'µ' => out.push('μ'),
        'ϐ' => out.push('β'),
        'ϑ' | 'ϴ' => out.push('θ'),
        'ϕ' => out.push('φ'),
        'ϖ' => out.push('π'),
        'ϰ' => out.push('κ'),
        'ϱ' => out.push('ρ'),
        'ϵ' => out.push('ε'),
        '\u{1F80}'..='\u{1F8F}' => {
            let base = char::from_u32(0x1F00 + ((ch as u32) & 0x07)).unwrap();
            out.push(base);
            out.push('ι');
        }
        '\u{1F90}'..='\u{1F9F}' => {
            let base = char::from_u32(0x1F20 + ((ch as u32) & 0x07)).unwrap();
            out.push(base);
            out.push('ι');
        }
        '\u{1FA0}'..='\u{1FAF}' => {
            let base = char::from_u32(0x1F60 + ((ch as u32) & 0x07)).unwrap();
            out.push(base);
            out.push('ι');
        }
        'ᾲ' => out.push_str("ὰι"),
        'ᾳ' | 'ᾼ' => out.push_str("αι"),
        'ᾴ' => out.push_str("άι"),
        'ᾷ' => out.push_str("ᾶι"),
        'ῂ' => out.push_str("ὴι"),
        'ῃ' | 'ῌ' => out.push_str("ηι"),
        'ῄ' => out.push_str("ήι"),
        'ῇ' => out.push_str("ῆι"),
        'ῲ' => out.push_str("ὼι"),
        'ῳ' | 'ῼ' => out.push_str("ωι"),
        'ῴ' => out.push_str("ώι"),
        'ῷ' => out.push_str("ῶι"),
        // Fullwidth ASCII -> halfwidth lowercase ASCII
        '\u{FF01}'..='\u{FF5E}' => {
            let ascii = ((ch as u32) - 0xFEE0) as u8 as char;
            out.push(ascii.to_ascii_lowercase());
        }
        _ => {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_identity_path_and_cluster_table_agree() {
        let ascii_cjk = "Hello 自动补链 World 123";
        assert!(is_identity_byte_mapping_safe(ascii_cjk));
        let norm = NormalizedText::new(ascii_cjk);
        let hits = norm.find_folded_needle(&fold_str("自动补链"));
        assert_eq!(hits, vec![(6, 18)]);
        assert_eq!(&ascii_cjk[6..18], "自动补链");
    }

    #[test]
    fn maps_decomposed_sharp_s_turkish_i_reordered_marks_and_crlf() {
        let raw = "Line1\r\nDecomposed Cafe\u{0301} meets STRASSENBAHN in İSTANBUL with Pho\u{0309}\u{031b}.\r\n";
        assert!(!is_identity_byte_mapping_safe(raw));
        let norm = NormalizedText::new(raw);

        let cafe_hits = norm.find_folded_needle(&fold_str("Café"));
        assert_eq!(cafe_hits.len(), 1);
        assert_eq!(&raw[cafe_hits[0].0..cafe_hits[0].1], "Cafe\u{0301}");

        let strasse_hits = norm.find_folded_needle(&fold_str("Straßenbahn"));
        assert_eq!(strasse_hits.len(), 1);
        assert_eq!(&raw[strasse_hits[0].0..strasse_hits[0].1], "STRASSENBAHN");

        let istanbul_hits = norm.find_folded_needle(&fold_str("İstanbul"));
        assert_eq!(istanbul_hits.len(), 1);
        assert_eq!(&raw[istanbul_hits[0].0..istanbul_hits[0].1], "İSTANBUL");

        let pho_hits = norm.find_folded_needle(&fold_str("Phở"));
        assert_eq!(pho_hits.len(), 1);
        assert_eq!(&raw[pho_hits[0].0..pho_hits[0].1], "Pho\u{0309}\u{031b}");
    }

    #[test]
    fn folds_digraph_armenian_and_greek_ypogegrammeni_with_exact_byte_projection() {
        assert_eq!(fold_str("ǅ"), fold_str("dž"));
        assert_eq!(fold_str("Ǆ"), fold_str("DŽ"));
        assert_eq!(fold_str("և"), fold_str("եւ"));
        assert_eq!(fold_str("ᾈ"), fold_str("ἀι"));
        assert_eq!(fold_str("ᾀ"), fold_str("Ἀι"));
        assert_eq!(fold_str("ΐ"), fold_str("ι\u{0308}\u{0301}"));
        assert_eq!(fold_str("ẖ"), fold_str("h\u{0331}"));

        let raw = "Title ǅ and Armenian և and Greek ᾈ in prose";
        let norm = NormalizedText::new(raw);
        let dz = norm.find_folded_needle(&fold_str("dž"));
        assert_eq!(dz.len(), 1);
        assert_eq!(&raw[dz[0].0..dz[0].1], "ǅ");

        let arm = norm.find_folded_needle(&fold_str("եւ"));
        assert_eq!(arm.len(), 1);
        assert_eq!(&raw[arm[0].0..arm[0].1], "և");

        let gr = norm.find_folded_needle(&fold_str("ἀι"));
        assert_eq!(gr.len(), 1);
        assert_eq!(&raw[gr[0].0..gr[0].1], "ᾈ");
    }

    #[test]
    fn rejects_partial_cluster_split_inside_sharp_s_and_combining_accent() {
        let raw = "Straße Cafe\u{0301}";
        let norm = NormalizedText::new(raw);
        let e_hits = norm.find_folded_needle(&fold_str("e"));
        assert_eq!(e_hits.len(), 1);
        assert_eq!(&raw[e_hits[0].0..e_hits[0].1], "e");

        let s_hits = norm.find_folded_needle(&fold_str("s"));
        assert_eq!(s_hits.len(), 1);
        assert_eq!(&raw[s_hits[0].0..s_hits[0].1], "S");
    }

    #[test]
    fn fullwidth_ascii_folds_to_halfwidth_and_projects_exact_byte_ranges() {
        assert_eq!(fold_str("ＡＢ"), "ab");
        assert_eq!(fold_str("ａｂ"), "ab");
        assert_eq!(fold_str("ＡＢé"), "abé");

        let raw = "讨论 ＡＩ 模型与 Ｃ＋＋ 设计";
        let norm = NormalizedText::new(raw);
        let ai_hits = norm.find_folded_needle(&fold_str("AI"));
        assert_eq!(ai_hits.len(), 1);
        assert_eq!(&raw[ai_hits[0].0..ai_hits[0].1], "ＡＩ");

        let cpp_hits = norm.find_folded_needle(&fold_str("C++"));
        assert_eq!(cpp_hits.len(), 1);
        assert_eq!(&raw[cpp_hits[0].0..cpp_hits[0].1], "Ｃ＋＋");
    }
}
