use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkOccurrenceKind {
    Link,
    Embed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubpathKind {
    None,
    Heading,
    Block,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedWikilinkTarget {
    pub raw: String,
    pub target_path: String,
    pub subpath_kind: SubpathKind,
    pub subpath: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScannedWikilink {
    pub kind: LinkOccurrenceKind,
    pub raw_target: String,
    pub display_or_param: Option<String>,
    pub parsed: ParsedWikilinkTarget,
    pub line: u32,
    pub utf8_start: usize,
    pub utf8_end: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScannedHeading {
    pub level: u8,
    pub title: String,
    pub slug: String,
    pub start_line: u32,
    pub end_line: u32,
    pub utf8_start: usize,
    pub utf8_end: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScannedBlockId {
    pub id: String,
    pub line: u32,
    pub utf8_start: usize,
    pub utf8_end: usize,
}

#[derive(Debug, Clone, Default)]
pub struct OfmScanOutput {
    pub wikilinks: Vec<ScannedWikilink>,
    pub headings: Vec<ScannedHeading>,
    pub block_ids: Vec<ScannedBlockId>,
    /// Merged, sorted, non-overlapping UTF-8 byte ranges `[start, end)` excluded from prose autolinking.
    pub protected_spans: Vec<(usize, usize)>,
    /// Closed OFM `%%...%%` comment byte spans `[start, end)`.
    pub comment_spans: Vec<(usize, usize)>,
}

impl OfmScanOutput {
    /// Binary-search check returning `true` when `[start, end)` is completely covered
    /// by a single merged protected span (e.g. fenced/indented code, heading, block comment).
    pub fn is_span_fully_enclosed(&self, start: usize, end: usize) -> bool {
        is_span_enclosed(&self.protected_spans, start, end)
    }
}

pub fn is_span_overlapping(merged_spans: &[(usize, usize)], start: usize, end: usize) -> bool {
    if start >= end {
        return true;
    }
    let idx = merged_spans.partition_point(|&(s, _)| s < end);
    idx > 0 && merged_spans[idx - 1].1 > start
}

pub fn is_span_enclosed(merged_spans: &[(usize, usize)], start: usize, end: usize) -> bool {
    if start >= end {
        return true;
    }
    let idx = merged_spans.partition_point(|&(s, _)| s <= start);
    idx > 0 && merged_spans[idx - 1].1 >= end
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlineWikilinkSlice<'a> {
    pub kind: LinkOccurrenceKind,
    /// Total byte length from opening `[[` or `![[` through closing `]]`.
    pub token_len: usize,
    /// Byte range `[start, end)` of `target` relative to the start of the token.
    pub target_rel_range: (usize, usize),
    pub target: &'a str,
    /// Byte range `[start, end)` of `display` relative to the start of the token, if `|` was present.
    pub display_rel_range: Option<(usize, usize)>,
    pub display: Option<&'a str>,
}

/// Parses a single-line OFM `[[wikilink]]` or `![[embed]]` starting at byte 0 of `s`,
/// supporting Obsidian table-escaped pipes (`[[Target\|Alias]]`) and returning exact relative
/// UTF-8 byte ranges for both target and display slices.
pub fn parse_inline_wikilink(s: &str) -> Option<InlineWikilinkSlice<'_>> {
    let is_embed = s.starts_with("![[");
    let is_wiki = !is_embed && s.starts_with("[[");
    if !is_embed && !is_wiki {
        return None;
    }
    let prefix_len = if is_embed { 3 } else { 2 };
    let close_rel = find_wikilink_close(&s[prefix_len..])?;
    let inner_start = prefix_len;
    let inner_end = prefix_len + close_rel;
    let token_len = inner_end + 2;
    let inner = &s[inner_start..inner_end];

    let lead_ws = |x: &str| x.len() - x.trim_start().len();
    let trail_ws = |x: &str| x.len() - x.trim_end().len();

    let (target_rel_range, display_rel_range) = if let Some(pipe_rel) = inner.find('|') {
        let raw_t = &inner[..pipe_rel];
        let unescaped_t = raw_t.strip_suffix('\\').unwrap_or(raw_t);
        let t_lead = lead_ws(unescaped_t);
        let t_trail = trail_ws(unescaped_t);
        if t_lead + t_trail >= unescaped_t.len() {
            return None;
        }
        let t_start = inner_start + t_lead;
        let t_end = inner_start + unescaped_t.len() - t_trail;

        let raw_d = &inner[pipe_rel + 1..];
        let d_base = inner_start + pipe_rel + 1;
        let d_lead = lead_ws(raw_d);
        let d_trail = trail_ws(raw_d);
        let d_range = if d_lead + d_trail >= raw_d.len() {
            (d_base + d_lead, d_base + d_lead)
        } else {
            (d_base + d_lead, inner_end - d_trail)
        };
        ((t_start, t_end), Some(d_range))
    } else {
        let t_lead = lead_ws(inner);
        let t_trail = trail_ws(inner);
        if t_lead + t_trail >= inner.len() {
            return None;
        }
        ((inner_start + t_lead, inner_end - t_trail), None)
    };

    Some(InlineWikilinkSlice {
        kind: if is_embed {
            LinkOccurrenceKind::Embed
        } else {
            LinkOccurrenceKind::Link
        },
        token_len,
        target_rel_range,
        target: &s[target_rel_range.0..target_rel_range.1],
        display_rel_range,
        display: display_rel_range.map(|(ds, de)| &s[ds..de]),
    })
}

/// Parses an Obsidian wikilink target (`Note`, `Note#Heading`, `Note#H1#H2`, `Note#^block`, `Note#`).
pub fn parse_wikilink_target(raw_target: &str) -> ParsedWikilinkTarget {
    let trimmed = raw_target.trim();
    let Some(hash_idx) = trimmed.find('#') else {
        return ParsedWikilinkTarget {
            raw: raw_target.to_string(),
            target_path: trimmed.nfc().collect(),
            subpath_kind: SubpathKind::None,
            subpath: None,
        };
    };
    let path_part: String = trimmed[..hash_idx].trim().nfc().collect();
    let frag = trimmed[hash_idx + 1..].trim();
    if frag.is_empty() {
        // `[[Note#]]` points to the note itself without a fragment requirement.
        return ParsedWikilinkTarget {
            raw: raw_target.to_string(),
            target_path: path_part,
            subpath_kind: SubpathKind::None,
            subpath: None,
        };
    }
    if let Some(block_raw) = frag.strip_prefix('^') {
        let block: String = block_raw.trim().nfc().collect();
        ParsedWikilinkTarget {
            raw: raw_target.to_string(),
            target_path: path_part,
            subpath_kind: SubpathKind::Block,
            subpath: (!block.is_empty()).then_some(block),
        }
    } else {
        // For heading chains `[[Note#H1#H2]]`, Obsidian resolves to the leaf heading `H2`.
        let leaf_heading = frag
            .rsplit('#')
            .find(|s| !s.trim().is_empty())
            .unwrap_or(frag)
            .trim();
        let heading: String = leaf_heading.nfc().collect();
        ParsedWikilinkTarget {
            raw: raw_target.to_string(),
            target_path: path_part,
            subpath_kind: SubpathKind::Heading,
            subpath: (!heading.is_empty()).then_some(heading),
        }
    }
}

pub fn slugify_heading(title: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in title.nfc() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                slug.push(lower);
            }
            prev_dash = false;
        } else if (ch.is_whitespace() || ch == '-' || ch == '_') && !slug.is_empty() && !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    if slug.ends_with('-') {
        slug.pop();
    }
    slug
}

/// Scans an Obsidian Flavored Markdown document in linear `O(N)` time:
/// 1. Uses `pulldown-cmark`'s `OffsetIter` (`ENABLE_TABLES | ENABLE_STRIKETHROUGH | ENABLE_TASKLISTS | ENABLE_MATH | ENABLE_FOOTNOTES`)
///    as the single source of truth for CommonMark code blocks (including unclosed fences, without
///    misclassifying tab/4-space nested lists), inline code spans (unmatched backticks never swallow to EOF),
///    ATX/Setext headings, HTML blocks/tags/comments, `$math$` / `$$math$$`, Markdown links/images, and footnotes.
/// 2. Scans non-code/HTML/math spans along valid UTF-8 character boundaries for OFM `%%...%%` comments,
///    backslash escapes (`1 + next_char.len_utf8()`), `[[wikilinks]]` / `![[embeds]]`, `#tags`, bare URLs,
///    and trailing `^block-id` anchors.
pub fn scan_ofm(raw: &str, frontmatter_byte_end: usize) -> OfmScanOutput {
    let mut out = OfmScanOutput::default();
    let body_offset = frontmatter_byte_end.min(raw.len());
    if !raw.is_char_boundary(body_offset) {
        return out;
    }

    let line_starts = build_line_starts(raw);
    let mut raw_protected: Vec<(usize, usize)> = Vec::new();
    let mut raw_non_wikilink: Vec<(usize, usize)> = Vec::new();

    if body_offset > 0 {
        raw_protected.push((0, body_offset));
        raw_non_wikilink.push((0, body_offset));
    }

    let body = &raw[body_offset..];
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);
    opts.insert(Options::ENABLE_MATH);
    opts.insert(Options::ENABLE_FOOTNOTES);

    let mut active_heading: Option<(u8, usize, String)> = None;

    for (event, rel_range) in Parser::new_ext(body, opts).into_offset_iter() {
        let abs_start = body_offset + rel_range.start;
        let abs_end = body_offset + rel_range.end;

        if let Some((_, _, ref mut h_buf)) = active_heading {
            match &event {
                Event::Text(t) | Event::Code(t) | Event::InlineMath(t) | Event::DisplayMath(t) => {
                    h_buf.push_str(t);
                }
                Event::SoftBreak | Event::HardBreak => h_buf.push(' '),
                _ => {}
            }
        }

        match event {
            Event::Start(tag) => match tag {
                Tag::CodeBlock(_) | Tag::HtmlBlock | Tag::MetadataBlock(_) => {
                    raw_non_wikilink.push((abs_start, abs_end));
                    raw_protected.push((abs_start, abs_end));
                }
                Tag::Heading { level, .. } => {
                    active_heading = Some((heading_level_u8(level), abs_start, String::new()));
                    raw_protected.push((abs_start, abs_end));
                }
                Tag::Link { .. } | Tag::Image { .. } => {
                    raw_protected.push((abs_start, abs_end));
                }
                Tag::FootnoteDefinition(label) => {
                    // Protect the leading `[^label]:` marker while allowing prose in the footnote body.
                    let marker_end = (abs_start + 3 + label.len() + 1).min(abs_end);
                    raw_protected.push((abs_start, marker_end));
                }
                _ => {}
            },
            Event::End(TagEnd::Heading(_)) => {
                if let Some((lvl, h_start, raw_title)) = active_heading.take() {
                    let clean_title = strip_wikilinks_for_plain(&raw_title).trim().to_string();
                    if !clean_title.is_empty() {
                        let slug = slugify_heading(&clean_title);
                        let start_line = line_of_byte(&line_starts, h_start);
                        let last_byte = abs_end.saturating_sub(1).max(h_start);
                        let end_line = line_of_byte(&line_starts, last_byte);
                        out.headings.push(ScannedHeading {
                            level: lvl,
                            title: clean_title,
                            slug,
                            start_line,
                            end_line,
                            utf8_start: h_start,
                            utf8_end: abs_end,
                        });
                    }
                }
            }
            Event::Code(_)
            | Event::Html(_)
            | Event::InlineHtml(_)
            | Event::InlineMath(_)
            | Event::DisplayMath(_) => {
                raw_non_wikilink.push((abs_start, abs_end));
                raw_protected.push((abs_start, abs_end));
            }
            Event::FootnoteReference(_) => {
                raw_protected.push((abs_start, abs_end));
            }
            _ => {}
        }
    }

    let non_wikilink_spans = merge_spans(raw_non_wikilink);

    // Pass 2: Linear UTF-8 char-boundary-safe scan over non-code/HTML/math spans for OFM constructs.
    let mut ofm_comments: Vec<(usize, usize)> = Vec::new();
    let mut span_idx = 0usize;
    let mut cur = body_offset;

    while cur < raw.len() {
        while span_idx < non_wikilink_spans.len() && non_wikilink_spans[span_idx].1 <= cur {
            span_idx += 1;
        }
        if span_idx < non_wikilink_spans.len() && non_wikilink_spans[span_idx].0 <= cur {
            cur = non_wikilink_spans[span_idx].1;
            continue;
        }
        let next_blocked = non_wikilink_spans
            .get(span_idx)
            .map_or(raw.len(), |&(s, _)| s);

        let rest = &raw[cur..next_blocked];
        if rest.is_empty() {
            cur = next_blocked;
            continue;
        }

        let first_byte = rest.as_bytes()[0];

        // 1. Backslash escape: advance past `\` and the full UTF-8 length of the next character.
        if first_byte == b'\\' {
            if let Some(escaped_ch) = raw[cur + 1..].chars().next() {
                let step = 1 + escaped_ch.len_utf8();
                if raw[cur..].starts_with(r"\![[") {
                    raw_protected.push((cur, (cur + 4).min(raw.len())));
                    cur = (cur + 4).min(raw.len());
                } else if raw[cur..].starts_with(r"\[[") {
                    raw_protected.push((cur, (cur + 3).min(raw.len())));
                    cur = (cur + 3).min(raw.len());
                } else {
                    cur += step;
                }
            } else {
                cur += 1;
            }
            continue;
        }

        // 2. OFM `%%...%%` comment (can span multiple lines, stops outside code/HTML/math spans).
        //    An unclosed `%%` does NOT swallow the rest of the document to EOF.
        if rest.starts_with("%%") {
            if let Some(comment_end) = find_ofm_comment_close(raw, cur + 2, &non_wikilink_spans) {
                raw_protected.push((cur, comment_end));
                ofm_comments.push((cur, comment_end));
                cur = comment_end;
            } else {
                cur += 2;
            }
            continue;
        }

        // 3. OFM `![[embed]]` or `[[wikilink]]` (single-line only).
        if (rest.starts_with("[[") || rest.starts_with("![["))
            && let Some(tok) = parse_inline_wikilink(rest)
        {
            let token_start = cur;
            let token_end = cur + tok.token_len;
            out.wikilinks.push(ScannedWikilink {
                kind: tok.kind,
                raw_target: tok.target.to_string(),
                display_or_param: tok.display.map(str::to_string),
                parsed: parse_wikilink_target(tok.target),
                line: line_of_byte(&line_starts, token_start),
                utf8_start: token_start,
                utf8_end: token_end,
            });
            raw_protected.push((token_start, token_end));
            cur = token_end;
            continue;
        }

        // 4. Bare `https://` or `http://` URLs.
        if rest.starts_with("https://") || rest.starts_with("http://") {
            let url_len = rest
                .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '>' | '"' | '\''))
                .unwrap_or(rest.len());
            raw_protected.push((cur, cur + url_len));
            cur += url_len;
            continue;
        }

        // 5. Obsidian inline `#tag` (e.g. `#concept` or `#area/topic`): protect from autolink mutation.
        if first_byte == b'#'
            && is_valid_tag_boundary_before(raw, body_offset, cur)
            && let Some(tag_len) = scan_obsidian_tag_len(rest)
        {
            raw_protected.push((cur, cur + tag_len));
            cur += tag_len;
            continue;
        }

        // 6. Fallback protection for unclosed/malformed `[^footnote]` tokens that CommonMark left as plain text
        //    (e.g. an undefined `[^Sigma]` without a matching `[^Sigma]:` definition).
        if rest.starts_with("[^") {
            let line_end = rest.find(['\r', '\n']).unwrap_or(rest.len());
            if let Some(close_br) = rest[2..line_end].find(']')
                && close_br > 0
                && !rest[2..2 + close_br].chars().any(char::is_whitespace)
            {
                let fn_end = cur + 2 + close_br + 1;
                raw_protected.push((cur, fn_end));
                cur = fn_end;
                continue;
            }
        }

        let ch = rest.chars().next().unwrap();
        cur += ch.len_utf8();
    }

    // Pass 3: Extract trailing `^block-id` anchors on lines outside code/HTML/math and OFM comments.
    let mut blocked_for_blocks = non_wikilink_spans;
    out.comment_spans = merge_spans(ofm_comments);
    blocked_for_blocks.extend(out.comment_spans.iter().copied());
    let blocked_for_blocks = merge_spans(blocked_for_blocks);

    let mut line_pos = body_offset;
    while line_pos < raw.len() {
        let rest = &raw[line_pos..];
        let line_len = rest.find('\n').map_or(rest.len(), |i| i + 1);
        let line = &rest[..line_len];
        let line_no_eol = line
            .strip_suffix("\r\n")
            .or_else(|| line.strip_suffix('\n'))
            .unwrap_or(line);

        if let Some((blk_id, blk_rel_start, blk_rel_end)) = parse_trailing_block_id(line_no_eol) {
            let abs_s = line_pos + blk_rel_start;
            let abs_e = line_pos + blk_rel_end;
            if !is_span_overlapping(&blocked_for_blocks, abs_s, abs_e) {
                out.block_ids.push(ScannedBlockId {
                    id: blk_id,
                    line: line_of_byte(&line_starts, abs_s),
                    utf8_start: abs_s,
                    utf8_end: abs_e,
                });
                raw_protected.push((abs_s, abs_e));
            }
        }
        line_pos += line_len;
    }

    out.protected_spans = merge_spans(raw_protected);
    out
}

pub fn strip_wikilinks_for_plain(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cur = 0usize;
    while cur < input.len() {
        if input.as_bytes()[cur] == b'\\'
            && let Some(next_ch) = input[cur + 1..].chars().next()
            && matches!(next_ch, '[' | ']' | '!' | '\\' | '|')
        {
            out.push(next_ch);
            cur += 1 + next_ch.len_utf8();
            continue;
        }
        if let Some(tok) = parse_inline_wikilink(&input[cur..]) {
            let shown = match (tok.kind, tok.display) {
                (LinkOccurrenceKind::Link, Some(d)) if !d.is_empty() => d,
                _ => tok.target.split('#').next().unwrap_or(tok.target).trim(),
            };
            out.push_str(shown);
            cur += tok.token_len;
            continue;
        }
        let ch = input[cur..].chars().next().unwrap();
        out.push(ch);
        cur += ch.len_utf8();
    }
    out
}

pub(crate) fn is_thematic_break(trimmed: &str) -> bool {
    if trimmed.len() < 3 {
        return false;
    }
    let mut marker: Option<u8> = None;
    let mut count = 0usize;
    for &b in trimmed.as_bytes() {
        match b {
            b' ' => {}
            b'-' | b'*' | b'_' => match marker {
                None => {
                    marker = Some(b);
                    count = 1;
                }
                Some(m) if m == b => {
                    count += 1;
                }
                Some(_) => return false,
            },
            _ => return false,
        }
    }
    count >= 3
}

pub(crate) fn find_wikilink_close(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'\r' || bytes[i] == b'\n' {
            return None;
        }
        if bytes[i] == b'[' && bytes[i + 1] == b'[' {
            return None;
        }
        if bytes[i] == b']' && bytes[i + 1] == b']' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_ofm_comment_close(raw: &str, mut pos: usize, blocked: &[(usize, usize)]) -> Option<usize> {
    let mut span_idx = blocked.partition_point(|&(_, e)| e <= pos);
    while pos < raw.len() {
        while span_idx < blocked.len() && blocked[span_idx].1 <= pos {
            span_idx += 1;
        }
        if span_idx < blocked.len() && blocked[span_idx].0 <= pos {
            pos = blocked[span_idx].1;
            continue;
        }
        let limit = blocked.get(span_idx).map_or(raw.len(), |&(s, _)| s);
        let chunk = &raw[pos..limit];
        if let Some(rel) = chunk.find("%%") {
            return Some(pos + rel + 2);
        }
        pos = limit;
    }
    None
}

fn is_valid_tag_boundary_before(raw: &str, body_offset: usize, hash_pos: usize) -> bool {
    if hash_pos <= body_offset {
        return true;
    }
    match raw[body_offset..hash_pos].chars().next_back() {
        None => true,
        Some(prev) => prev.is_whitespace() || matches!(prev, '(' | '[' | '{' | '"' | '\''),
    }
}

fn scan_obsidian_tag_len(rest_from_hash: &str) -> Option<usize> {
    // `rest_from_hash` starts with `#`. Reject ATX heading markers (`# `, `## `).
    let after = &rest_from_hash[1..];
    let mut byte_len = 0usize;
    let mut has_non_digit = false;
    for ch in after.chars() {
        if ch.is_alphanumeric() || matches!(ch, '_' | '-' | '/') {
            if !ch.is_ascii_digit() {
                has_non_digit = true;
            }
            byte_len += ch.len_utf8();
        } else {
            break;
        }
    }
    if byte_len > 0 && has_non_digit {
        Some(1 + byte_len)
    } else {
        None
    }
}

fn heading_level_u8(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn build_line_starts(raw: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (i, b) in raw.bytes().enumerate() {
        if b == b'\n' && i < raw.len() {
            starts.push(i + 1);
        }
    }
    starts
}

fn line_of_byte(line_starts: &[usize], byte_offset: usize) -> u32 {
    line_starts.partition_point(|&s| s <= byte_offset).max(1) as u32
}

pub(crate) fn parse_trailing_block_id(line_no_eol: &str) -> Option<(String, usize, usize)> {
    let trimmed_end = line_no_eol.trim_end_matches([' ', '\t']);
    let caret_pos = trimmed_end.rfind('^')?;
    if caret_pos > 0 {
        let prev = trimmed_end[..caret_pos].chars().next_back()?;
        if !prev.is_whitespace() {
            return None;
        }
    }
    let id_part = &trimmed_end[caret_pos + 1..];
    if id_part.is_empty()
        || !id_part
            .chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    let nfc_id: String = id_part.nfc().collect();
    Some((nfc_id, caret_pos, trimmed_end.len()))
}

pub fn merge_spans(mut spans: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    spans.retain(|&(s, e)| s < e);
    spans.sort_unstable_by_key(|&(s, e)| (s, e));
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for (s, e) in spans {
        if let Some(last) = merged.last_mut()
            && s <= last.1
        {
            last.1 = last.1.max(e);
        } else {
            merged.push((s, e));
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emoji_cjk_wikilink_utf8_offset_and_unclosed_fence() {
        let raw = "😀汉[[Alpha]] 后文\n```rust\nlet a = \"[[Ignored]]\";\n";
        let out = scan_ofm(raw, 0);
        assert_eq!(out.wikilinks.len(), 1);
        assert_eq!(out.wikilinks[0].utf8_start, 7);
        assert_eq!(
            &raw[out.wikilinks[0].utf8_start..out.wikilinks[0].utf8_end],
            "[[Alpha]]"
        );
        let fence_pos = raw.find("let a").unwrap();
        assert!(is_span_enclosed(
            &out.protected_spans,
            fence_pos,
            fence_pos + 5
        ));
    }

    #[test]
    fn backslash_before_multibyte_cjk_never_panics_and_preserves_links() {
        let raw = "Path C:\\用户\\文档 and \\alpha\\中 and \\[[Escaped]] see [[Alpha]]\n";
        let out = scan_ofm(raw, 0);
        assert_eq!(out.wikilinks.len(), 1);
        assert_eq!(out.wikilinks[0].raw_target, "Alpha");
    }

    #[test]
    fn indexes_links_in_nested_tab_lists_headings_unmatched_backtick_and_angle_comparisons() {
        let raw = "\
- top [[Alpha]]
\t- tab nested [[Beta]]
    - space nested [[Gamma]]

## About [[Delta]]

it`s fine

later [[Epsilon]]

if a<b then [[Zeta]] > c
";
        let out = scan_ofm(raw, 0);
        let targets: Vec<&str> = out
            .wikilinks
            .iter()
            .map(|w| w.raw_target.as_str())
            .collect();
        assert_eq!(
            targets,
            vec!["Alpha", "Beta", "Gamma", "Delta", "Epsilon", "Zeta"]
        );
        // Heading text is clean and heading range remains protected from autolinking
        assert_eq!(out.headings.len(), 1);
        assert_eq!(out.headings[0].title, "About Delta");
        let h_pos = raw.find("About").unwrap();
        assert!(is_span_overlapping(&out.protected_spans, h_pos, h_pos + 5));
    }

    #[test]
    fn protects_obsidian_tags_inline_and_display_math_and_footnotes() {
        let raw = "Tagged #Alpha with $Kappa + 1$ and\n\n$$Omega$$\n\nand footnote [^Sigma].\n";
        let out = scan_ofm(raw, 0);
        for needle in ["#Alpha", "Kappa", "Omega", "[^Sigma]"] {
            let pos = raw.find(needle).unwrap();
            assert!(
                is_span_overlapping(&out.protected_spans, pos, pos + needle.len()),
                "expected '{needle}' at {pos} to be protected"
            );
        }
    }

    #[test]
    fn preserves_c_sharp_atx_heading_and_parses_setext_headings() {
        let raw = "## C#\n\n## Section ##\n\nSetext H1\n=========\n\nSetext H2\n---------\n\nBody paragraph.\n";
        let out = scan_ofm(raw, 0);
        let titles: Vec<(u8, &str)> = out
            .headings
            .iter()
            .map(|h| (h.level, h.title.as_str()))
            .collect();
        assert_eq!(
            titles,
            vec![
                (2, "C#"),
                (2, "Section"),
                (1, "Setext H1"),
                (2, "Setext H2")
            ]
        );
        let setext_pos = raw.find("Setext H1").unwrap();
        assert!(is_span_overlapping(
            &out.protected_spans,
            setext_pos,
            setext_pos + 9
        ));
    }

    #[test]
    fn linear_on_adversarial_long_bracket_and_angle_line() {
        let mut line = String::with_capacity(200_000);
        for _ in 0..50_000 {
            line.push_str("[<");
        }
        line.push_str(" [[Alpha]]\n");
        let out = scan_ofm(&line, 0);
        assert_eq!(out.wikilinks.len(), 1);
        assert_eq!(out.wikilinks[0].raw_target, "Alpha");
    }
}
