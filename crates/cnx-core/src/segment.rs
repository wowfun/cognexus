use crate::frontmatter::ParsedFrontmatter;
use crate::ofm::{
    LinkOccurrenceKind, OfmScanOutput, ScannedBlockId, ScannedHeading, is_thematic_break,
    parse_inline_wikilink, strip_wikilinks_for_plain,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentKind {
    Paragraph,
    ListItem,
    Blockquote,
}

impl SegmentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Paragraph => "paragraph",
            Self::ListItem => "list_item",
            Self::Blockquote => "blockquote",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuralSegment {
    pub ordinal: usize,
    pub kind: SegmentKind,
    pub heading_path: Vec<String>,
    pub heading_anchor: Option<String>,
    pub block_id: Option<String>,
    pub start_line: u32,
    pub end_line: u32,
    pub utf8_start: usize,
    pub utf8_end: usize,
    pub raw_text: String,
    pub plain_text: String,
}

#[derive(Debug, Clone)]
pub struct SegmentedDocument {
    pub segments: Vec<StructuralSegment>,
    pub definition_summary: String,
}

/// Holds `plain_text` alongside per-byte `[raw_start, raw_end)` mappings back into `raw_seg`,
/// allowing concordance search to match and count in `plain_text` while projecting hit spans
/// accurately back to raw file UTF-8 byte offsets.
pub struct PlainTextWithRawMap {
    pub plain: String,
    raw_starts: Vec<u32>,
    raw_ends: Vec<u32>,
}

impl PlainTextWithRawMap {
    pub fn map_plain_range(&self, p_start: usize, p_end: usize) -> Option<(usize, usize)> {
        if p_start >= p_end || p_end > self.plain.len() {
            return None;
        }
        let rs = *self.raw_starts.get(p_start)? as usize;
        let re = *self.raw_ends.get(p_end - 1)? as usize;
        (rs <= re).then_some((rs, re))
    }
}

pub fn slice_segments(
    note_title: &str,
    raw: &str,
    fm: &ParsedFrontmatter,
    ofm: &OfmScanOutput,
) -> SegmentedDocument {
    let mut segments = Vec::new();

    let headings_by_start: HashMap<u32, &ScannedHeading> =
        ofm.headings.iter().map(|h| (h.start_line, h)).collect();
    let blocks_by_line: HashMap<u32, &ScannedBlockId> =
        ofm.block_ids.iter().map(|b| (b.line, b)).collect();

    let mut heading_stack: Vec<(u8, String, String)> = Vec::new();
    let mut pos = fm.byte_end.min(raw.len());
    let mut line_num = fm.line_count;
    let mut skip_until_line = 0u32;

    struct Acc {
        kind: SegmentKind,
        heading_path: Vec<String>,
        heading_anchor: Option<String>,
        block_id: Option<String>,
        start_line: u32,
        end_line: u32,
        utf8_start: usize,
        utf8_end: usize,
    }
    let mut current: Option<Acc> = None;

    let flush = |acc: Option<Acc>, out: &mut Vec<StructuralSegment>| {
        let Some(acc) = acc else { return };
        let raw_slice = &raw[acc.utf8_start..acc.utf8_end];
        let trimmed_raw = raw_slice.trim_end_matches(['\r', '\n']);
        let plain = plain_text(trimmed_raw, acc.block_id.as_deref());
        if plain.is_empty() {
            return;
        }
        let ordinal = out.len();
        out.push(StructuralSegment {
            ordinal,
            kind: acc.kind,
            heading_path: acc.heading_path,
            heading_anchor: acc.heading_anchor,
            block_id: acc.block_id,
            start_line: acc.start_line,
            end_line: acc.end_line,
            utf8_start: acc.utf8_start,
            utf8_end: acc.utf8_start + trimmed_raw.len(),
            raw_text: trimmed_raw.to_string(),
            plain_text: plain,
        });
    };

    while pos < raw.len() {
        let rest = &raw[pos..];
        let line_len = rest.find('\n').map_or(rest.len(), |i| i + 1);
        let line = &rest[..line_len];
        let line_start = pos;
        let line_end = pos + line_len;
        line_num += 1;
        pos = line_end;

        if line_num <= skip_until_line {
            continue;
        }

        if let Some(h) = headings_by_start.get(&line_num) {
            flush(current.take(), &mut segments);
            while let Some((top_lvl, _, _)) = heading_stack.last() {
                if *top_lvl >= h.level {
                    heading_stack.pop();
                } else {
                    break;
                }
            }
            heading_stack.push((h.level, h.title.clone(), h.slug.clone()));
            skip_until_line = h.end_line;
            continue;
        }

        let line_no_eol = line
            .strip_suffix("\r\n")
            .or_else(|| line.strip_suffix('\n'))
            .unwrap_or(line);

        let trimmed = line_no_eol.trim();
        if trimmed.is_empty() || is_thematic_break(trimmed) {
            flush(current.take(), &mut segments);
            continue;
        }

        if is_whole_line_non_prose(line_start, line_no_eol, ofm) {
            flush(current.take(), &mut segments);
            continue;
        }

        let line_kind = classify_prose_line(line_no_eol);
        let starts_new_list_item =
            line_kind == SegmentKind::ListItem && is_list_item_opener(line_no_eol);
        let line_block_id = blocks_by_line.get(&line_num).map(|b| b.id.clone());

        let should_split = match &current {
            None => true,
            Some(acc) => acc.kind != line_kind || starts_new_list_item || acc.block_id.is_some(),
        };

        if should_split {
            flush(current.take(), &mut segments);
            let h_path: Vec<String> = heading_stack.iter().map(|(_, t, _)| t.clone()).collect();
            let h_anchor = heading_stack.last().map(|(_, _, slug)| slug.clone());
            current = Some(Acc {
                kind: line_kind,
                heading_path: h_path,
                heading_anchor: h_anchor,
                block_id: line_block_id,
                start_line: line_num,
                end_line: line_num,
                utf8_start: line_start,
                utf8_end: line_start + line_no_eol.len(),
            });
        } else if let Some(acc) = &mut current {
            acc.end_line = line_num;
            acc.utf8_end = line_start + line_no_eol.len();
            if line_block_id.is_some() {
                acc.block_id = line_block_id;
            }
        }
    }
    flush(current.take(), &mut segments);

    let definition_summary = if let Some(desc) = &fm.description {
        strip_wikilinks_for_plain(desc).trim().to_string()
    } else {
        segments
            .iter()
            .find(|s| s.kind == SegmentKind::Paragraph && s.plain_text != note_title)
            .or_else(|| segments.first())
            .map(|s| s.plain_text.clone())
            .unwrap_or_default()
    };

    SegmentedDocument {
        segments,
        definition_summary,
    }
}

pub fn build_plain_with_raw_map(raw_seg: &str, block_id: Option<&str>) -> PlainTextWithRawMap {
    build_plain_internal(raw_seg, block_id, true)
}

pub(crate) fn plain_text(raw: &str, block_id: Option<&str>) -> String {
    build_plain_internal(raw, block_id, false).plain
}

fn build_plain_internal(
    raw_seg: &str,
    block_id: Option<&str>,
    with_map: bool,
) -> PlainTextWithRawMap {
    let mut plain = String::with_capacity(raw_seg.len());
    let cap = if with_map { raw_seg.len() } else { 0 };
    let mut raw_starts = Vec::with_capacity(cap);
    let mut raw_ends = Vec::with_capacity(cap);
    let mut prev_line_raw_end = 0usize;
    let mut comment_end_in_seg: Option<usize> = None;

    let mut pos = 0usize;
    while pos < raw_seg.len() {
        let rest = &raw_seg[pos..];
        let line_with_eol_len = rest.find('\n').map_or(rest.len(), |i| i + 1);
        let line_with_eol = &rest[..line_with_eol_len];
        let line_no_eol = line_with_eol
            .strip_suffix("\r\n")
            .or_else(|| line_with_eol.strip_suffix('\n'))
            .unwrap_or(line_with_eol);
        let base = pos;
        pos += line_with_eol_len;

        let mut cur = leading_ws_bytes(line_no_eol);
        while line_no_eol[cur..].starts_with('>') {
            cur += 1;
            cur += leading_ws_bytes(&line_no_eol[cur..]);
        }
        let mut stripped_list_marker = false;
        for marker in ["- ", "* ", "+ "] {
            if line_no_eol[cur..].starts_with(marker) {
                cur += marker.len();
                stripped_list_marker = true;
                break;
            }
        }
        if !stripped_list_marker {
            let digits = line_no_eol[cur..]
                .bytes()
                .take_while(u8::is_ascii_digit)
                .count();
            if (1..=9).contains(&digits) {
                let after_digits = &line_no_eol[cur + digits..];
                if after_digits.starts_with(". ") || after_digits.starts_with(") ") {
                    cur += digits + 2;
                    stripped_list_marker = true;
                }
            }
        }
        if stripped_list_marker
            && (line_no_eol[cur..].starts_with("[ ] ")
                || line_no_eol[cur..].starts_with("[x] ")
                || line_no_eol[cur..].starts_with("[X] "))
        {
            cur += 4;
        }

        let mut end = line_no_eol.len() - trailing_ws_bytes(&line_no_eol[cur..]);
        if let Some(bid) = block_id {
            let suffix = format!("^{bid}");
            if end >= cur + suffix.len() && line_no_eol[cur..end].ends_with(&suffix) {
                let before_caret = end - suffix.len();
                if before_caret == cur
                    || line_no_eol[cur..before_caret]
                        .chars()
                        .next_back()
                        .is_some_and(char::is_whitespace)
                {
                    end = before_caret - trailing_ws_bytes(&line_no_eol[cur..before_caret]);
                }
            }
        }
        cur += leading_ws_bytes(&line_no_eol[cur..end]);
        if cur >= end {
            continue;
        }

        let mut pieces: Vec<(usize, usize)> = Vec::new();
        let mut lit_start = cur;
        let mut i = cur;
        let mut failed_tick_lens: u64 = 0;

        while i < end {
            if let Some(c_end) = comment_end_in_seg {
                let line_abs_end = base + end;
                if c_end <= line_abs_end {
                    i = c_end.saturating_sub(base).min(end);
                    lit_start = i;
                    comment_end_in_seg = None;
                    continue;
                } else {
                    lit_start = end;
                    break;
                }
            }

            let slice = &line_no_eol[i..end];
            let first_byte = slice.as_bytes()[0];

            // Backslash escape: keep escaped delimiter literal and do NOT parse `\[[...]]` as a wikilink.
            if first_byte == b'\\'
                && let Some(next_ch) = slice[1..].chars().next()
                && matches!(next_ch, '[' | ']' | '!' | '\\' | '|' | '%' | '`')
            {
                if lit_start < i {
                    pieces.push((base + lit_start, base + i));
                }
                let ch_start = i + 1;
                let ch_end = ch_start + next_ch.len_utf8();
                pieces.push((base + ch_start, base + ch_end));
                i = ch_end;
                lit_start = i;
                continue;
            }

            // Inline code span (`` `...` ``): preserve verbatim without stripping wikilinks or `%%` inside.
            if first_byte == b'`' {
                let tick_len = slice.bytes().take_while(|&b| b == b'`').count();
                let bit = if tick_len < 64 { 1u64 << tick_len } else { 0 };
                if bit != 0 && (failed_tick_lens & bit) != 0 {
                    i += tick_len;
                    continue;
                }
                if let Some(close_end) = find_inline_code_close(&line_no_eol[..end], i, tick_len) {
                    i = close_end;
                } else {
                    failed_tick_lens |= bit;
                    i += tick_len;
                }
                continue;
            }

            // Closed OFM `%%...%%` comment: omit from plain text (unclosed `%%` remains literal).
            if slice.starts_with("%%") {
                let abs_after_open = base + i + 2;
                if let Some(rel_close) = raw_seg[abs_after_open..].find("%%") {
                    if lit_start < i {
                        pieces.push((base + lit_start, base + i));
                    }
                    let abs_close_end = abs_after_open + rel_close + 2;
                    let line_abs_end = base + end;
                    if abs_close_end <= line_abs_end {
                        i = abs_close_end - base;
                        lit_start = i;
                    } else {
                        comment_end_in_seg = Some(abs_close_end);
                        lit_start = end;
                        break;
                    }
                    continue;
                }
                i += 2;
                continue;
            }

            if let Some(tok) = parse_inline_wikilink(slice) {
                if lit_start < i {
                    pieces.push((base + lit_start, base + i));
                }
                let (sub_start, sub_end) = match (tok.kind, tok.display, tok.display_rel_range) {
                    (LinkOccurrenceKind::Link, Some(d), Some((ds, de))) if !d.is_empty() => {
                        (i + ds, i + de)
                    }
                    _ => {
                        let (ts, _te) = tok.target_rel_range;
                        let before_hash = tok.target.split('#').next().unwrap_or(tok.target);
                        let t_trail = trailing_ws_bytes(before_hash);
                        (i + ts, i + ts + before_hash.len() - t_trail)
                    }
                };
                if sub_start < sub_end {
                    pieces.push((base + sub_start, base + sub_end));
                }
                i += tok.token_len;
                lit_start = i;
                continue;
            }
            let step = slice.chars().next().map_or(1, char::len_utf8);
            i += step;
        }
        if lit_start < end {
            pieces.push((base + lit_start, base + end));
        }

        // Trim leading/trailing whitespace across the extracted line pieces
        while let Some((ps, pe)) = pieces.first_mut() {
            let lead = leading_ws_bytes(&raw_seg[*ps..*pe]);
            *ps += lead;
            if *ps >= *pe {
                pieces.remove(0);
            } else {
                break;
            }
        }
        while let Some((ps, pe)) = pieces.last_mut() {
            let trail = trailing_ws_bytes(&raw_seg[*ps..*pe]);
            *pe -= trail;
            if *ps >= *pe {
                pieces.pop();
            } else {
                break;
            }
        }
        if pieces.is_empty() {
            continue;
        }

        if !plain.is_empty() {
            plain.push(' ');
            if with_map {
                raw_starts.push(prev_line_raw_end as u32);
                raw_ends.push(pieces[0].0 as u32);
            }
        }

        for &(rs, re) in &pieces {
            plain.push_str(&raw_seg[rs..re]);
            if with_map {
                for k in 0..(re - rs) {
                    raw_starts.push((rs + k) as u32);
                    raw_ends.push((rs + k + 1) as u32);
                }
            }
        }
        prev_line_raw_end = pieces.last().unwrap().1;
    }

    if with_map {
        debug_assert_eq!(plain.len(), raw_starts.len());
        debug_assert_eq!(plain.len(), raw_ends.len());
    }
    PlainTextWithRawMap {
        plain,
        raw_starts,
        raw_ends,
    }
}

fn find_inline_code_close(line: &str, open_idx: usize, tick_len: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut j = open_idx + tick_len;
    while j < bytes.len() {
        if bytes[j] == b'`' {
            let run_start = j;
            while j < bytes.len() && bytes[j] == b'`' {
                j += 1;
            }
            if j - run_start == tick_len {
                return Some(j);
            }
        } else {
            j += 1;
        }
    }
    None
}

fn leading_ws_bytes(s: &str) -> usize {
    s.len() - s.trim_start().len()
}

fn trailing_ws_bytes(s: &str) -> usize {
    s.len() - s.trim_end().len()
}

fn is_whole_line_non_prose(line_start: usize, line_no_eol: &str, ofm: &OfmScanOutput) -> bool {
    let trimmed = line_no_eol.trim_start();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.starts_with("```")
        || trimmed.starts_with("~~~")
        || (trimmed.starts_with("<!--") && trimmed.ends_with("-->") && trimmed.len() >= 7)
        || (trimmed.starts_with("%%") && trimmed.ends_with("%%") && trimmed.len() >= 4)
    {
        return true;
    }
    let line_end = line_start + line_no_eol.len();
    if trimmed.starts_with("[[") || trimmed.starts_with("![[") || trimmed.starts_with('[') {
        return false;
    }
    ofm.is_span_fully_enclosed(line_start, line_end)
}

fn classify_prose_line(line_no_eol: &str) -> SegmentKind {
    let trimmed = line_no_eol.trim_start();
    if trimmed.starts_with('>') {
        SegmentKind::Blockquote
    } else if is_list_item_opener(line_no_eol) {
        SegmentKind::ListItem
    } else {
        SegmentKind::Paragraph
    }
}

fn is_list_item_opener(line_no_eol: &str) -> bool {
    let trimmed = line_no_eol.trim_start_matches([' ', '\t']);
    for marker in ["- ", "* ", "+ "] {
        if trimmed.starts_with(marker) {
            return true;
        }
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=9).contains(&digits) {
        let rest = &trimmed[digits..];
        if rest.starts_with(". ") || rest.starts_with(") ") {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_with_raw_map_projects_phrase_crossing_wikilink_and_newline() {
        let raw = "- See [[Auto Link]] here\n  across lines ^blk1";
        let mapped = build_plain_with_raw_map(raw, Some("blk1"));
        assert_eq!(mapped.plain, "See Auto Link here across lines");

        let p_pos = mapped.plain.find("See Auto Link").unwrap();
        let (rs, re) = mapped
            .map_plain_range(p_pos, p_pos + "See Auto Link".len())
            .unwrap();
        assert_eq!(&raw[rs..re], "See [[Auto Link");

        let cross_pos = mapped.plain.find("here across").unwrap();
        let (crs, cre) = mapped
            .map_plain_range(cross_pos, cross_pos + "here across".len())
            .unwrap();
        assert_eq!(&raw[crs..cre], "here\n  across");
    }
}
