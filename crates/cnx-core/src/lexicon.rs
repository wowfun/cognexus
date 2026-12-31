use crate::normalize::fold_str;
use crate::profile::AutolinkConfig;
use crate::resolver::VaultSymbolTable;
use aho_corasick::{AhoCorasick, AhoCorasickBuilder};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use unicode_normalization::UnicodeNormalization;

/// Common short English stopwords excluded from concept-lexicon autolinking,
/// kept in sorted order for O(log N) lookup and aligned with `JekyllObsidian::AutoLinker`.
pub const ASCII_STOPWORDS: &[&str] = &[
    "a", "an", "as", "at", "be", "by", "do", "for", "go", "he", "if", "in", "is", "it", "me", "my",
    "no", "of", "on", "or", "so", "the", "to", "up", "us", "we",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AmbiguousTermDiagnostic {
    pub folded_term: String,
    pub candidate_notes: Vec<String>,
}

pub(crate) struct LexiconPattern {
    pub target_id: String,
    pub check_left_word_boundary: bool,
    pub check_right_word_boundary: bool,
}

pub struct ConceptLexicon {
    pub unambiguous_map: BTreeMap<String, String>,
    pub(crate) patterns: Vec<LexiconPattern>,
    automaton: Option<AhoCorasick>,
}

impl ConceptLexicon {
    pub fn build(symbols: &VaultSymbolTable, cfg: &AutolinkConfig) -> Self {
        let ignored: HashSet<String> = cfg
            .ignore_terms
            .iter()
            .map(|t| fold_str(t.trim()))
            .collect();

        let mut term_owners: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        for sym in symbols.notes_by_rel_path.values() {
            if sym.is_corpus_only {
                continue;
            }
            for (raw_surface, folded_term) in std::iter::once((&sym.title, &sym.folded_title))
                .chain(sym.aliases.iter().zip(sym.folded_aliases.iter()))
            {
                if !is_eligible_lexicon_term(raw_surface, folded_term, cfg, &ignored) {
                    continue;
                }
                term_owners
                    .entry(folded_term.clone())
                    .or_default()
                    .insert(sym.rel_path.clone());
            }
        }

        let mut unambiguous_map = BTreeMap::new();
        for (folded, owners) in term_owners {
            if owners.len() == 1 {
                let target = owners.into_iter().next().unwrap();
                unambiguous_map.insert(folded, target);
            }
        }

        Self::from_unambiguous_map(unambiguous_map, cfg.enabled)
    }

    /// Builds a `ConceptLexicon` directly from persisted `lexicon_terms` without reloading
    /// `VaultSymbolTable`. Matches upstream `jekyll-obsidian` `AutoLinker` semantics: pure
    /// leftmost-longest lexicon matching with non-CJK word-boundary guards.
    pub fn from_unambiguous_map(unambiguous_map: BTreeMap<String, String>, enabled: bool) -> Self {
        if !enabled || unambiguous_map.is_empty() {
            return Self {
                unambiguous_map,
                patterns: Vec::new(),
                automaton: None,
            };
        }

        let mut patterns = Vec::with_capacity(unambiguous_map.len());
        let mut needle_strs = Vec::with_capacity(unambiguous_map.len());

        for (folded, target) in &unambiguous_map {
            let check_left_word_boundary = folded.chars().next().is_some_and(is_word_like_non_cjk);
            let check_right_word_boundary =
                folded.chars().next_back().is_some_and(is_word_like_non_cjk);
            needle_strs.push(folded.as_str());
            patterns.push(LexiconPattern {
                target_id: target.clone(),
                check_left_word_boundary,
                check_right_word_boundary,
            });
        }

        let automaton = Some(
            AhoCorasickBuilder::new()
                .build(&needle_strs)
                .expect("valid Aho-Corasick patterns"),
        );

        Self {
            unambiguous_map,
            patterns,
            automaton,
        }
    }

    pub fn automaton(&self) -> Option<&AhoCorasick> {
        self.automaton.as_ref()
    }
}

pub(crate) fn is_eligible_lexicon_term(
    raw_surface: &str,
    folded: &str,
    cfg: &AutolinkConfig,
    ignored: &HashSet<String>,
) -> bool {
    if folded.is_empty() || raw_surface.trim().nfc().count() < 2 {
        return false;
    }
    if !meets_min_length(folded, cfg) {
        return false;
    }
    if folded.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if folded.is_ascii() && ASCII_STOPWORDS.binary_search(&folded).is_ok() {
        return false;
    }
    !ignored.contains(folded)
}

pub(crate) fn meets_min_length(folded: &str, cfg: &AutolinkConfig) -> bool {
    let has_cjk = folded.chars().any(is_cjk_ideograph);
    let char_count = folded.chars().count();
    if has_cjk {
        char_count >= cfg.min_cjk_chars.max(2)
    } else {
        char_count >= cfg.min_ascii_chars.max(2)
    }
}

pub(crate) fn is_word_like_non_cjk(ch: char) -> bool {
    if ch.is_ascii() {
        return ch.is_ascii_alphanumeric() || ch == '_';
    }
    (ch.is_alphabetic()
        || unicode_normalization::char::is_combining_mark(ch)
        || is_unicode_decimal_number(ch))
        && !is_unspaced_script_letter(ch)
}

/// Unicode General Category `Nd` (Decimal_Number), aligned with Ruby `/\p{Nd}/u`.
pub fn is_unicode_decimal_number(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0030..=0x0039
            | 0x0660..=0x0669
            | 0x06F0..=0x06F9
            | 0x07C0..=0x07C9
            | 0x0966..=0x096F
            | 0x09E6..=0x09EF
            | 0x0A66..=0x0A6F
            | 0x0AE6..=0x0AEF
            | 0x0B66..=0x0B6F
            | 0x0BE6..=0x0BEF
            | 0x0C66..=0x0C6F
            | 0x0CE6..=0x0CEF
            | 0x0D66..=0x0D6F
            | 0x0DE6..=0x0DEF
            | 0x0E50..=0x0E59
            | 0x0ED0..=0x0ED9
            | 0x0F20..=0x0F29
            | 0x1040..=0x1049
            | 0x1090..=0x1099
            | 0x17E0..=0x17E9
            | 0x1810..=0x1819
            | 0x1946..=0x194F
            | 0x19D0..=0x19D9
            | 0x1A80..=0x1A89
            | 0x1A90..=0x1A99
            | 0x1B50..=0x1B59
            | 0x1BB0..=0x1BB9
            | 0x1C40..=0x1C49
            | 0x1C50..=0x1C59
            | 0xA620..=0xA629
            | 0xA8D0..=0xA8D9
            | 0xA900..=0xA909
            | 0xA9D0..=0xA9D9
            | 0xA9F0..=0xA9F9
            | 0xAA50..=0xAA59
            | 0xABF0..=0xABF9
            | 0xFF10..=0xFF19
            | 0x104A0..=0x104A9
            | 0x10D30..=0x10D39
            | 0x10D40..=0x10D49
            | 0x11066..=0x1106F
            | 0x110F0..=0x110F9
            | 0x11136..=0x1113F
            | 0x111D0..=0x111D9
            | 0x112F0..=0x112F9
            | 0x11450..=0x11459
            | 0x114D0..=0x114D9
            | 0x11650..=0x11659
            | 0x116C0..=0x116C9
            | 0x116D0..=0x116E3
            | 0x11730..=0x11739
            | 0x118E0..=0x118E9
            | 0x11950..=0x11959
            | 0x11BF0..=0x11BF9
            | 0x11C50..=0x11C59
            | 0x11D50..=0x11D59
            | 0x11DA0..=0x11DA9
            | 0x11DE0..=0x11DE9
            | 0x11F50..=0x11F59
            | 0x16130..=0x16139
            | 0x16A60..=0x16A69
            | 0x16AC0..=0x16AC9
            | 0x16B50..=0x16B59
            | 0x16D70..=0x16D79
            | 0x1CCF0..=0x1CCF9
            | 0x1D7CE..=0x1D7FF
            | 0x1E140..=0x1E149
            | 0x1E2F0..=0x1E2F9
            | 0x1E4F0..=0x1E4F9
            | 0x1E5F1..=0x1E5FA
            | 0x1E950..=0x1E959
            | 0x1FBF0..=0x1FBF9
    )
}

/// Letters in scripts commonly written without inter-word spaces
/// (`[\p{L}&&[\p{Han}\p{Hiragana}\p{Katakana}\p{Hangul}\p{Thai}\p{Lao}\p{Khmer}\p{Myanmar}\p{Tibetan}]]`),
/// aligned with `JekyllObsidian::AutoLinker::UNSPACED_LETTER`.
pub fn is_unspaced_script_letter(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0E01..=0x0E30
            | 0x0E32..=0x0E33
            | 0x0E40..=0x0E46
            | 0x0E81..=0x0E82
            | 0x0E84
            | 0x0E86..=0x0E8A
            | 0x0E8C..=0x0EA3
            | 0x0EA5
            | 0x0EA7..=0x0EB0
            | 0x0EB2..=0x0EB3
            | 0x0EBD
            | 0x0EC0..=0x0EC4
            | 0x0EC6
            | 0x0EDC..=0x0EDF
            | 0x0F00
            | 0x0F40..=0x0F47
            | 0x0F49..=0x0F6C
            | 0x0F88..=0x0F8C
            | 0x1000..=0x102A
            | 0x103F
            | 0x1050..=0x1055
            | 0x105A..=0x105D
            | 0x1061
            | 0x1065..=0x1066
            | 0x106E..=0x1070
            | 0x1075..=0x1081
            | 0x108E
            | 0x1100..=0x11FF
            | 0x1780..=0x17B3
            | 0x17D7
            | 0x17DC
            | 0x3005
            | 0x303B
            | 0x3041..=0x3096
            | 0x309D..=0x309F
            | 0x30A1..=0x30FA
            | 0x30FD..=0x30FF
            | 0x3131..=0x318E
            | 0x31F0..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA960..=0xA97C
            | 0xA9E0..=0xA9E4
            | 0xA9E6..=0xA9EF
            | 0xA9FA..=0xA9FE
            | 0xAA60..=0xAA76
            | 0xAA7A
            | 0xAA7E..=0xAA7F
            | 0xAC00..=0xD7A3
            | 0xD7B0..=0xD7C6
            | 0xD7CB..=0xD7FB
            | 0xF900..=0xFA6D
            | 0xFA70..=0xFAD9
            | 0xFF66..=0xFF6F
            | 0xFF71..=0xFF9D
            | 0xFFA0..=0xFFBE
            | 0xFFC2..=0xFFC7
            | 0xFFCA..=0xFFCF
            | 0xFFD2..=0xFFD7
            | 0xFFDA..=0xFFDC
            | 0x16FE3
            | 0x16FF2..=0x16FF3
            | 0x1AFF0..=0x1AFF3
            | 0x1AFF5..=0x1AFFB
            | 0x1AFFD..=0x1AFFE
            | 0x1B000..=0x1B122
            | 0x1B132
            | 0x1B150..=0x1B152
            | 0x1B155
            | 0x1B164..=0x1B167
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2B81D
            | 0x2B820..=0x2CEAD
            | 0x2CEB0..=0x2EBE0
            | 0x2EBF0..=0x2EE5D
            | 0x2F800..=0x2FA1D
            | 0x30000..=0x3134A
            | 0x31350..=0x33479
    )
}

pub fn is_cjk_ideograph(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2CEAF
            | 0x2CEB0..=0x2EBE0
            | 0x2EBF0..=0x2EE5D
            | 0x30000..=0x323AF
    )
}
