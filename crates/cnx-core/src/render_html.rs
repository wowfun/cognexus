use crate::frontmatter::parse_frontmatter;
use crate::graph_budget::{
    DisplayGraphEdge, DisplayGraphNode, DisplayGraphPayload, GraphBudgetLimits, prune_display_graph,
};
use crate::ofm::{LinkOccurrenceKind, is_span_enclosed, scan_ofm};
use crate::profile::ResolvedVaultProfile;
use crate::query::{
    ConceptCard, ConcordanceReport, load_concept_card, lookup_concept_ids_in_db,
    query_concordance_in_tx, require_unique_concept_id_in_db, with_snapshot,
};
use crate::resolver::{LinkResolution, ResolutionKind, basename_stem};
use crate::store::{SnapshotMeta, StoreError};
use crate::sync::{resolve_wikilink_in_db, sync_paths, try_sync_paths_nonblocking};
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, LinkType, Options, Parser, Tag, TagEnd};
use rusqlite::{Connection, OptionalExtension, params_from_iter};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::ops::Range;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualAutolinkSpan {
    pub target_id: String,
    pub utf8_start: usize,
    pub utf8_end: usize,
}

#[derive(Debug, Clone)]
pub struct StoredBodyLink {
    pub origin: String,
    pub raw_target: String,
    pub display_text: Option<String>,
    pub resolution_kind: String,
    pub resolved_id: Option<String>,
    pub utf8_start: usize,
    pub utf8_end: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FloatCatalogEntry {
    pub id: String,
    pub title: String,
    pub url: String,
    pub preview: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FloatCardBundle {
    pub card: ConceptCard,
    pub rendered_html: String,
    pub catalog: BTreeMap<String, FloatCatalogEntry>,
    pub local_graph: Option<DisplayGraphPayload>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FloatPreviewBundle {
    pub id: String,
    pub title: String,
    pub rendered_html: String,
    pub catalog: BTreeMap<String, FloatCatalogEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum FloatGetOutcome {
    Concept {
        bundle: Box<FloatCardBundle>,
    },
    Ambiguous {
        query: String,
        candidates: Vec<String>,
    },
    ConcordanceFallback {
        concordance: ConcordanceReport,
    },
}

#[derive(Debug, Clone)]
enum InternalLinkToken {
    Resolved {
        target_id: String,
        is_autolink: bool,
    },
    Attachment,
    Unresolved,
}

/// Returns the canonical in-app URL path (`/note/<percent-encoded-segments>`) used inside
/// restricted-CSP local readers (`cnx-float`) so `@pretty-aui/wikilink` catalog validation
/// matches `<a href="..." data-note-id="...">` without real network fetches.
pub(crate) fn note_local_url(note_id: &str) -> String {
    let mut out = String::from("/note");
    for seg in note_id.split('/') {
        if seg.is_empty() {
            continue;
        }
        out.push('/');
        percent_encode_segment(seg, &mut out);
    }
    out
}

fn percent_encode_segment(seg: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in seg.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
}

/// Test-only offline entry point converting raw Markdown + an in-memory `VaultSymbolTable`
/// into a `<div data-note-content>...</div>` HTML fragment.
#[cfg(test)]
pub(crate) fn render_note_markdown_to_html(
    source_rel_path: &str,
    raw_markdown: &str,
    symbols: &crate::resolver::VaultSymbolTable,
    virtual_mentions: &[VirtualAutolinkSpan],
) -> (String, BTreeSet<String>) {
    use crate::ofm::{LinkOccurrenceKind, scan_ofm};
    use crate::resolver::LinkResolution;

    let fm = parse_frontmatter(raw_markdown);
    let body_offset = fm.byte_end.min(raw_markdown.len());
    let scan = scan_ofm(raw_markdown, body_offset);

    let mut stored_links = Vec::with_capacity(scan.wikilinks.len());
    for wl in &scan.wikilinks {
        let origin = match wl.kind {
            LinkOccurrenceKind::Link => "body_link".to_string(),
            LinkOccurrenceKind::Embed => "body_embed".to_string(),
        };
        let res = symbols.resolve_wikilink(source_rel_path, &wl.parsed);
        let resolution_kind = res.kind().as_str().to_string();
        let resolved_id = match res {
            LinkResolution::Resolved { target_id }
            | LinkResolution::BrokenFragment { target_id, .. } => Some(target_id),
            _ => None,
        };
        stored_links.push(StoredBodyLink {
            origin,
            raw_target: wl.raw_target.clone(),
            display_text: wl.display_or_param.clone(),
            resolution_kind,
            resolved_id,
            utf8_start: wl.utf8_start,
            utf8_end: wl.utf8_end,
        });
    }

    let valid_virtual: Vec<VirtualAutolinkSpan> = virtual_mentions
        .iter()
        .filter(|vm| symbols.notes_by_rel_path.contains_key(&vm.target_id))
        .cloned()
        .collect();
    let mut stripped_spans: Vec<(usize, usize)> = scan
        .block_ids
        .iter()
        .map(|b| (b.utf8_start, b.utf8_end))
        .collect();
    stripped_spans.extend(scan.comment_spans.iter().copied());

    render_note_with_stored_links(
        source_rel_path,
        raw_markdown,
        fm.byte_end,
        &scan.protected_spans,
        &stripped_spans,
        &stored_links,
        &valid_virtual,
    )
}

fn overlaps_sorted_spans(spans: &[(usize, usize)], start: usize, end: usize) -> bool {
    let idx = spans.partition_point(|&(s, _)| s < end);
    idx > 0 && spans[idx - 1].1 > start
}

/// Renders a note's Markdown directly from pre-resolved `links` rows and `protected_spans`
/// persisted in SQLite (`O(links_in_note)` instead of `O(total_notes_in_vault)`), verifying
/// internal link tokens by exact `pulldown_cmark` byte-offset provenance and strict tag/attribute
/// allowlisting (never trusting any URL channel in user-authored Markdown).
pub(crate) fn render_note_with_stored_links(
    source_rel_path: &str,
    raw_markdown: &str,
    frontmatter_byte_end: usize,
    protected_spans: &[(usize, usize)],
    block_id_spans: &[(usize, usize)],
    stored_links: &[StoredBodyLink],
    virtual_mentions: &[VirtualAutolinkSpan],
) -> (String, BTreeSet<String>) {
    let body_offset = frontmatter_byte_end.min(raw_markdown.len());

    let mut tokens: Vec<InternalLinkToken> = Vec::new();
    let mut replacements: Vec<(usize, usize, String, Option<usize>)> = Vec::new();
    let mut stored_occupied: Vec<(usize, usize)> = Vec::with_capacity(stored_links.len());
    let mut referenced_ids: BTreeSet<String> = BTreeSet::new();
    let mut linked_targets: HashSet<String> = HashSet::new();
    linked_targets.insert(source_rel_path.to_string());

    let mut sorted_stored: Vec<&StoredBodyLink> = stored_links.iter().collect();
    sorted_stored.sort_by_key(|wl| (wl.utf8_start, wl.utf8_end));
    let mut last_stored_end = body_offset;

    for wl in sorted_stored {
        if wl.utf8_start < last_stored_end
            || wl.utf8_end <= wl.utf8_start
            || wl.utf8_end > raw_markdown.len()
            || !raw_markdown.is_char_boundary(wl.utf8_start)
            || !raw_markdown.is_char_boundary(wl.utf8_end)
        {
            continue;
        }
        let display = match (wl.origin.as_str(), wl.display_text.as_deref()) {
            ("body_link", Some(d)) if !d.is_empty() => d.to_string(),
            _ => {
                let base = wl
                    .raw_target
                    .split('#')
                    .next()
                    .unwrap_or(&wl.raw_target)
                    .trim();
                if base.is_empty() {
                    wl.raw_target.clone()
                } else {
                    basename_stem(base).to_string()
                }
            }
        };

        let token = match (
            ResolutionKind::parse(&wl.resolution_kind),
            wl.resolved_id.as_ref(),
        ) {
            (Some(ResolutionKind::Resolved | ResolutionKind::BrokenFragment), Some(target_id)) => {
                linked_targets.insert(target_id.clone());
                referenced_ids.insert(target_id.clone());
                InternalLinkToken::Resolved {
                    target_id: target_id.clone(),
                    is_autolink: false,
                }
            }
            (Some(ResolutionKind::Attachment), _) => InternalLinkToken::Attachment,
            _ => InternalLinkToken::Unresolved,
        };
        let idx = tokens.len();
        tokens.push(token);
        let md_link = format!("[{}](cnx-tok:{idx})", escape_markdown_link_label(&display));
        replacements.push((wl.utf8_start, wl.utf8_end, md_link, Some(idx)));
        stored_occupied.push((wl.utf8_start, wl.utf8_end));
        last_stored_end = wl.utf8_end;
    }

    let mut sorted_virtual: Vec<&VirtualAutolinkSpan> = virtual_mentions.iter().collect();
    sorted_virtual.sort_by_key(|m| (m.utf8_start, m.utf8_end));
    let mut virtual_occupied: Vec<(usize, usize)> = Vec::new();
    let mut last_virtual_end = body_offset;

    for vm in sorted_virtual {
        if vm.utf8_start < last_virtual_end
            || vm.utf8_end <= vm.utf8_start
            || vm.utf8_end > raw_markdown.len()
            || !raw_markdown.is_char_boundary(vm.utf8_start)
            || !raw_markdown.is_char_boundary(vm.utf8_end)
        {
            continue;
        }
        if linked_targets.contains(&vm.target_id) {
            continue;
        }
        if is_span_enclosed(protected_spans, vm.utf8_start, vm.utf8_end)
            || overlaps_sorted_spans(&stored_occupied, vm.utf8_start, vm.utf8_end)
        {
            continue;
        }
        let surface = &raw_markdown[vm.utf8_start..vm.utf8_end];
        if surface.contains('\n') || surface.contains('\r') {
            continue;
        }
        linked_targets.insert(vm.target_id.clone());
        referenced_ids.insert(vm.target_id.clone());
        let idx = tokens.len();
        tokens.push(InternalLinkToken::Resolved {
            target_id: vm.target_id.clone(),
            is_autolink: true,
        });
        let md_link = format!("[{}](cnx-tok:{idx})", escape_markdown_link_label(surface));
        replacements.push((vm.utf8_start, vm.utf8_end, md_link, Some(idx)));
        virtual_occupied.push((vm.utf8_start, vm.utf8_end));
        last_virtual_end = vm.utf8_end;
    }

    if !block_id_spans.is_empty() {
        let mut all_occupied = stored_occupied;
        all_occupied.extend(virtual_occupied);
        all_occupied.sort_unstable_by_key(|&(s, e)| (s, e));

        for &(blk_start, blk_end) in block_id_spans {
            if blk_start >= body_offset
                && blk_end > blk_start
                && blk_end <= raw_markdown.len()
                && raw_markdown.is_char_boundary(blk_start)
                && raw_markdown.is_char_boundary(blk_end)
                && !overlaps_sorted_spans(&all_occupied, blk_start, blk_end)
            {
                replacements.push((blk_start, blk_end, String::new(), None));
            }
        }
    }

    replacements.sort_by_key(|&(s, e, _, _)| (s, e));
    let mut preprocessed =
        String::with_capacity(raw_markdown.len() - body_offset + replacements.len() * 24 + 64);
    let mut authored_link_spans: HashMap<(usize, usize), usize> =
        HashMap::with_capacity(tokens.len());
    let mut cursor = body_offset;
    for (s, e, rep, opt_tok_idx) in replacements {
        if s < cursor {
            continue;
        }
        preprocessed.push_str(&raw_markdown[cursor..s]);
        let tok_start = preprocessed.len();
        preprocessed.push_str(&rep);
        let tok_end = preprocessed.len();
        if let Some(tok_idx) = opt_tok_idx {
            authored_link_spans.insert((tok_start, tok_end), tok_idx);
        }
        cursor = e;
    }
    preprocessed.push_str(&raw_markdown[cursor..]);

    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);
    opts.insert(Options::ENABLE_MATH);
    opts.insert(Options::ENABLE_FOOTNOTES);

    let html = serialize_safe_events(
        Parser::new_ext(&preprocessed, opts).into_offset_iter(),
        preprocessed.len(),
        &authored_link_spans,
        &tokens,
    );
    (html, referenced_ids)
}

fn serialize_safe_events<'a>(
    parser: impl Iterator<Item = (Event<'a>, Range<usize>)>,
    approx_input_len: usize,
    authored_link_spans: &HashMap<(usize, usize), usize>,
    tokens: &[InternalLinkToken],
) -> String {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum LinkClose {
        Anchor,
        Span,
        Plain,
    }

    let mut out = String::with_capacity(approx_input_len + 256);
    out.push_str("<div data-note-content>");
    let mut in_table_head = false;
    let mut in_table_body = false;
    let mut suppress_depth = 0usize;
    let mut image_alt_depth = 0usize;
    let mut image_alt_buf = String::new();
    let mut link_stack: Vec<LinkClose> = Vec::new();

    for (event, range) in parser {
        if suppress_depth > 0 {
            match event {
                Event::Start(_) => suppress_depth += 1,
                Event::End(_) => suppress_depth -= 1,
                _ => {}
            }
            continue;
        }

        if image_alt_depth > 0 {
            match event {
                Event::Start(_) => image_alt_depth += 1,
                Event::End(_) => {
                    image_alt_depth -= 1;
                    if image_alt_depth == 0 {
                        let alt = image_alt_buf.trim();
                        if !alt.is_empty() {
                            out.push_str("<code>[Image: ");
                            push_escaped_html(alt, &mut out);
                            out.push_str("]</code>");
                        }
                        image_alt_buf.clear();
                    }
                }
                Event::Text(t) | Event::Code(t) => image_alt_buf.push_str(&t),
                _ => {}
            }
            continue;
        }

        match event {
            Event::Start(tag) => match tag {
                Tag::HtmlBlock | Tag::MetadataBlock(_) => {
                    suppress_depth = 1;
                }
                Tag::Image { .. } => {
                    image_alt_depth = 1;
                    image_alt_buf.clear();
                }
                Tag::Paragraph => out.push_str("<p>"),
                Tag::Heading { level, .. } => {
                    out.push('<');
                    out.push_str(heading_tag(level));
                    out.push('>');
                }
                Tag::BlockQuote(_) => out.push_str("<blockquote>"),
                Tag::CodeBlock(kind) => {
                    out.push_str("<pre><code");
                    if let CodeBlockKind::Fenced(info) = kind {
                        let lang = info.split_whitespace().next().unwrap_or("");
                        if is_safe_code_lang(lang) {
                            out.push_str(" class=\"language-");
                            push_escaped_html(lang, &mut out);
                            out.push('"');
                        }
                    }
                    out.push('>');
                }
                Tag::List(Some(start)) => {
                    if start == 1 {
                        out.push_str("<ol>");
                    } else {
                        out.push_str(&format!("<ol start=\"{start}\">"));
                    }
                }
                Tag::List(None) => out.push_str("<ul>"),
                Tag::Item => out.push_str("<li>"),
                Tag::Table(_) => {
                    in_table_head = false;
                    in_table_body = false;
                    out.push_str("<table>");
                }
                Tag::TableHead => {
                    in_table_head = true;
                    out.push_str("<thead><tr>");
                }
                Tag::TableRow => {
                    if !in_table_head && !in_table_body {
                        in_table_body = true;
                        out.push_str("<tbody>");
                    }
                    out.push_str("<tr>");
                }
                Tag::TableCell => {
                    if in_table_head {
                        out.push_str("<th scope=\"col\">");
                    } else {
                        out.push_str("<td>");
                    }
                }
                Tag::Emphasis => out.push_str("<em>"),
                Tag::Strong => out.push_str("<strong>"),
                Tag::Strikethrough => out.push_str("<del>"),
                Tag::FootnoteDefinition(label) => {
                    out.push_str(
                        "<div class=\"footnote-definition\"><span class=\"footnote-label\">[",
                    );
                    push_escaped_html(&label, &mut out);
                    out.push_str("]</span> ");
                }
                Tag::Link {
                    link_type,
                    dest_url,
                    ..
                } => {
                    if link_type == LinkType::Inline
                        && let Some(&expected_idx) =
                            authored_link_spans.get(&(range.start, range.end))
                        && let Some(idx_str) = dest_url.strip_prefix("cnx-tok:")
                        && !idx_str.is_empty()
                        && idx_str.bytes().all(|b| b.is_ascii_digit())
                        && idx_str.parse::<usize>().ok() == Some(expected_idx)
                        && let Some(tok) = tokens.get(expected_idx)
                    {
                        match tok {
                            InternalLinkToken::Resolved {
                                target_id,
                                is_autolink,
                            } => {
                                let href = note_local_url(target_id);
                                out.push_str("<a class=\"website-link\" href=\"");
                                push_escaped_html(&href, &mut out);
                                out.push_str("\" data-note-id=\"");
                                push_escaped_html(target_id, &mut out);
                                out.push('"');
                                if *is_autolink {
                                    out.push_str(" data-autolink=\"true\"");
                                }
                                out.push('>');
                                link_stack.push(LinkClose::Anchor);
                            }
                            InternalLinkToken::Attachment => {
                                out.push_str(
                                    "<span class=\"website-link website-link--attachment\">",
                                );
                                link_stack.push(LinkClose::Span);
                            }
                            InternalLinkToken::Unresolved => {
                                out.push_str(
                                    "<span class=\"website-link website-link--unresolved\">",
                                );
                                link_stack.push(LinkClose::Span);
                            }
                        }
                    } else {
                        link_stack.push(LinkClose::Plain);
                    }
                }
                _ => {}
            },
            Event::End(tag_end) => match tag_end {
                TagEnd::Paragraph => out.push_str("</p>\n"),
                TagEnd::FootnoteDefinition => out.push_str("</div>\n"),
                TagEnd::Heading(level) => {
                    out.push_str("</");
                    out.push_str(heading_tag(level));
                    out.push_str(">\n");
                }
                TagEnd::BlockQuote(_) => out.push_str("</blockquote>\n"),
                TagEnd::CodeBlock => out.push_str("</code></pre>\n"),
                TagEnd::List(true) => out.push_str("</ol>\n"),
                TagEnd::List(false) => out.push_str("</ul>\n"),
                TagEnd::Item => out.push_str("</li>\n"),
                TagEnd::Table => {
                    if in_table_body {
                        out.push_str("</tbody>");
                        in_table_body = false;
                    }
                    out.push_str("</table>\n");
                }
                TagEnd::TableHead => {
                    in_table_head = false;
                    out.push_str("</tr></thead>");
                }
                TagEnd::TableRow => out.push_str("</tr>\n"),
                TagEnd::TableCell => {
                    if in_table_head {
                        out.push_str("</th>");
                    } else {
                        out.push_str("</td>");
                    }
                }
                TagEnd::Emphasis => out.push_str("</em>"),
                TagEnd::Strong => out.push_str("</strong>"),
                TagEnd::Strikethrough => out.push_str("</del>"),
                TagEnd::Link => match link_stack.pop().unwrap_or(LinkClose::Plain) {
                    LinkClose::Anchor => out.push_str("</a>"),
                    LinkClose::Span => out.push_str("</span>"),
                    LinkClose::Plain => {}
                },
                _ => {}
            },
            Event::Text(text) => push_escaped_html(&text, &mut out),
            Event::Code(code) => {
                out.push_str("<code>");
                push_escaped_html(&code, &mut out);
                out.push_str("</code>");
            }
            Event::InlineMath(math) | Event::DisplayMath(math) => {
                out.push_str("<code>");
                push_escaped_html(&math, &mut out);
                out.push_str("</code>");
            }
            Event::Html(_) | Event::InlineHtml(_) => {}
            Event::FootnoteReference(label) => {
                out.push_str("<sup class=\"footnote-ref\">[");
                push_escaped_html(&label, &mut out);
                out.push_str("]</sup>");
            }
            Event::SoftBreak => out.push('\n'),
            Event::HardBreak => out.push_str("<br>\n"),
            Event::Rule => out.push_str("<hr>\n"),
            Event::TaskListMarker(checked) => {
                out.push_str(if checked { "[x] " } else { "[ ] " });
            }
        }
    }

    out.push_str("</div>");
    out
}

fn heading_tag(level: HeadingLevel) -> &'static str {
    match level {
        HeadingLevel::H1 => "h1",
        HeadingLevel::H2 => "h2",
        HeadingLevel::H3 => "h3",
        HeadingLevel::H4 => "h4",
        HeadingLevel::H5 => "h5",
        HeadingLevel::H6 => "h6",
    }
}

fn is_safe_code_lang(lang: &str) -> bool {
    !lang.is_empty()
        && lang.len() <= 32
        && lang
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'))
}

fn escape_markdown_link_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len() + 4);
    for ch in label.chars() {
        if matches!(ch, '[' | ']' | '\\' | '`' | '<' | '>') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn push_escaped_html(s: &str, out: &mut String) {
    let bytes = s.as_bytes();
    let mut last = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        let esc = match b {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            b'\'' => "&#39;",
            _ => continue,
        };
        if last < i {
            out.push_str(&s[last..i]);
        }
        out.push_str(esc);
        last = i + 1;
    }
    if last < s.len() {
        out.push_str(&s[last..]);
    }
}

fn disk_note_signature(profile: &ResolvedVaultProfile, note_id: &str) -> Option<(i64, i64)> {
    let meta = fs::metadata(profile.vault_root.join(note_id)).ok()?;
    Some(crate::sync::note_file_signature(&meta))
}

fn is_note_stale_in_tx(
    conn: &Connection,
    profile: &ResolvedVaultProfile,
    note_id: &str,
) -> Result<bool, rusqlite::Error> {
    let mut stmt =
        conn.prepare_cached("SELECT file_size, mtime_ns FROM notes WHERE rel_path = ?1")?;
    let Some((db_size, db_mtime)) = stmt
        .query_row([note_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        })
        .optional()?
    else {
        return Ok(false);
    };
    let Some((disk_size, disk_mtime)) = disk_note_signature(profile, note_id) else {
        return Ok(true);
    };
    Ok(disk_size != db_size || disk_mtime != db_mtime)
}

fn render_note_in_tx(
    conn: &Connection,
    profile: &ResolvedVaultProfile,
    note_id: &str,
    virtual_autolinks: bool,
) -> Result<(String, BTreeSet<String>), StoreError> {
    let full_path = profile.vault_root.join(note_id);
    let raw_markdown = fs::read_to_string(&full_path).map_err(|source| StoreError::Io {
        path: full_path,
        source,
    })?;
    let fm = parse_frontmatter(&raw_markdown);
    let scan = scan_ofm(&raw_markdown, fm.byte_end);

    let mut stripped_spans: Vec<(usize, usize)> = scan
        .block_ids
        .iter()
        .map(|b| (b.utf8_start, b.utf8_end))
        .collect();
    stripped_spans.extend(scan.comment_spans.iter().copied());

    let db_row: Option<(String, String)> = conn
        .prepare_cached("SELECT file_blake3, protected_spans_json FROM notes WHERE rel_path = ?1")?
        .query_row([note_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .optional()?;
    let disk_blake3 = blake3::hash(raw_markdown.as_bytes()).to_hex().to_string();
    let hash_matches = db_row
        .as_ref()
        .is_some_and(|(db_hash, _)| db_hash == &disk_blake3);

    if hash_matches {
        let protected_spans: Vec<(usize, usize)> = match db_row {
            Some((_, ref spans_j)) => serde_json::from_str(spans_j)?,
            None => scan.protected_spans,
        };
        let stored_links = load_stored_body_links_in_tx(conn, note_id)?;
        let virtual_spans = if virtual_autolinks && profile.autolink.enabled {
            load_virtual_autolink_spans_in_tx(conn, note_id)?
        } else {
            Vec::new()
        };

        return Ok(render_note_with_stored_links(
            note_id,
            &raw_markdown,
            fm.byte_end,
            &protected_spans,
            &stripped_spans,
            &stored_links,
            &virtual_spans,
        ));
    }

    // Disk contents changed concurrently while `refresh.lock` was contended: never apply stale
    // SQLite byte offsets from an older version of the file; resolve freshly scanned wikilinks
    // against SQLite symbol tables instead.
    let mut fresh_links = Vec::with_capacity(scan.wikilinks.len());
    for wl in &scan.wikilinks {
        let origin = match wl.kind {
            LinkOccurrenceKind::Link => "body_link".to_string(),
            LinkOccurrenceKind::Embed => "body_embed".to_string(),
        };
        let res = resolve_wikilink_in_db(conn, note_id, &wl.parsed)?;
        let resolution_kind = res.kind().as_str().to_string();
        let resolved_id = match res {
            LinkResolution::Resolved { target_id }
            | LinkResolution::BrokenFragment { target_id, .. } => Some(target_id),
            _ => None,
        };
        fresh_links.push(StoredBodyLink {
            origin,
            raw_target: wl.raw_target.clone(),
            display_text: wl.display_or_param.clone(),
            resolution_kind,
            resolved_id,
            utf8_start: wl.utf8_start,
            utf8_end: wl.utf8_end,
        });
    }

    Ok(render_note_with_stored_links(
        note_id,
        &raw_markdown,
        fm.byte_end,
        &scan.protected_spans,
        &stripped_spans,
        &fresh_links,
        &[],
    ))
}

/// Resolves a concept card, sanitized HTML fragment, neighborhood preview catalog, and 1-hop
/// local graph inside a single read-only SQLite WAL snapshot transaction for `cnx-float`.
/// When `query` is blank, selects the highest-inbound-degree landing concept inside the same
/// snapshot. If the target note was modified or deleted externally on disk since the last index
/// commit, runs a targeted single-file `sync_paths` and retries once so byte offsets never drift.
pub fn query_float_card(
    profile: &ResolvedVaultProfile,
    query: &str,
    virtual_autolinks: bool,
    force_sync: bool,
    mention_limit: usize,
) -> Result<(SnapshotMeta, FloatGetOutcome), StoreError> {
    enum CardAttempt {
        Ready(FloatGetOutcome),
        RetryStale(String),
    }

    let mut initial = true;
    loop {
        let (meta, step) = with_snapshot(profile, force_sync && initial, |tx, _| {
            let effective_query: String = if query.trim().is_empty() {
                let Some(landing) = default_landing_concept_id_in_tx(tx)? else {
                    return Ok(CardAttempt::Ready(FloatGetOutcome::ConcordanceFallback {
                        concordance: ConcordanceReport {
                            query: String::new(),
                            occurrence_count: 0,
                            segment_count: 0,
                            unresolved_reference_count: 0,
                            passages: Vec::new(),
                        },
                    }));
                };
                landing
            } else {
                query.to_string()
            };

            let matches = lookup_concept_ids_in_db(tx, &effective_query)?;
            if matches.len() > 1 {
                return Ok(CardAttempt::Ready(FloatGetOutcome::Ambiguous {
                    query: effective_query,
                    candidates: matches,
                }));
            }
            let Some(note_id) = matches.first() else {
                let concordance =
                    query_concordance_in_tx(tx, &effective_query, None, mention_limit, true)?;
                return Ok(CardAttempt::Ready(FloatGetOutcome::ConcordanceFallback {
                    concordance,
                }));
            };

            if !force_sync && initial && is_note_stale_in_tx(tx, profile, note_id)? {
                return Ok(CardAttempt::RetryStale(note_id.clone()));
            }

            let card = load_concept_card(tx, profile, note_id, false, mention_limit)?;
            let (rendered_html, mut catalog_ids) =
                match render_note_in_tx(tx, profile, note_id, virtual_autolinks) {
                    Ok(pair) => pair,
                    Err(StoreError::Io { ref source, .. })
                        if source.kind() == std::io::ErrorKind::NotFound =>
                    {
                        let concordance = query_concordance_in_tx(
                            tx,
                            &effective_query,
                            None,
                            mention_limit,
                            true,
                        )?;
                        return Ok(CardAttempt::Ready(FloatGetOutcome::ConcordanceFallback {
                            concordance,
                        }));
                    }
                    Err(err) => return Err(err),
                };
            catalog_ids.insert(note_id.clone());
            for cat in &card.categories {
                if let Some(ref rid) = cat.resolved_id {
                    catalog_ids.insert(rid.clone());
                }
            }
            for member in &card.category_members {
                catalog_ids.insert(member.clone());
            }
            for m in &card.mentions {
                catalog_ids.insert(m.source_id.clone());
            }

            let local_graph = build_float_local_graph_in_tx(tx, note_id)?;
            if let Some(ref lg) = local_graph {
                for n in &lg.nodes {
                    catalog_ids.insert(n.id.clone());
                }
            }

            let catalog = load_float_catalog_entries_in_tx(tx, &catalog_ids)?;

            Ok(CardAttempt::Ready(FloatGetOutcome::Concept {
                bundle: Box::new(FloatCardBundle {
                    card,
                    rendered_html,
                    catalog,
                    local_graph,
                }),
            }))
        })?;

        match step {
            CardAttempt::Ready(outcome) => return Ok((meta, outcome)),
            CardAttempt::RetryStale(stale_id) => {
                initial = false;
                sync_paths(profile, std::slice::from_ref(&stale_id))?;
            }
        }
    }
}

/// Lightweight hovercard preview query returning only the sanitized HTML fragment and link
/// catalog without querying backlinks, implicit mentions, or local graph edges.
/// Uses non-blocking targeted sync when a note is stale so hover previews never stall up to
/// 15 seconds behind an active background `cnx sync --rebuild`.
pub fn query_float_preview(
    profile: &ResolvedVaultProfile,
    query: &str,
    virtual_autolinks: bool,
) -> Result<(SnapshotMeta, Option<FloatPreviewBundle>), StoreError> {
    enum PreviewAttempt {
        Ready(Option<FloatPreviewBundle>),
        RetryStale(String),
    }

    let mut initial = true;
    loop {
        let (meta, step) = with_snapshot(profile, false, |tx, _| {
            let Some(note_id) = require_unique_concept_id_in_db(tx, query)? else {
                return Ok(PreviewAttempt::Ready(None));
            };
            if initial && is_note_stale_in_tx(tx, profile, &note_id)? {
                return Ok(PreviewAttempt::RetryStale(note_id));
            }
            let title: String = tx
                .prepare_cached("SELECT title FROM notes WHERE rel_path = ?1")?
                .query_row([&note_id], |r| r.get(0))?;
            let (rendered_html, mut catalog_ids) =
                match render_note_in_tx(tx, profile, &note_id, virtual_autolinks) {
                    Ok(pair) => pair,
                    Err(StoreError::Io { ref source, .. })
                        if source.kind() == std::io::ErrorKind::NotFound =>
                    {
                        return Ok(PreviewAttempt::Ready(None));
                    }
                    Err(err) => return Err(err),
                };
            catalog_ids.insert(note_id.clone());
            let catalog = load_float_catalog_entries_in_tx(tx, &catalog_ids)?;

            Ok(PreviewAttempt::Ready(Some(FloatPreviewBundle {
                id: note_id,
                title,
                rendered_html,
                catalog,
            })))
        })?;

        match step {
            PreviewAttempt::Ready(bundle) => return Ok((meta, bundle)),
            PreviewAttempt::RetryStale(stale_id) => {
                initial = false;
                let _ = try_sync_paths_nonblocking(profile, std::slice::from_ref(&stale_id))?;
            }
        }
    }
}

pub(crate) fn default_landing_concept_id_in_tx(
    conn: &Connection,
) -> Result<Option<String>, rusqlite::Error> {
    let mut stmt = conn.prepare_cached(
        "SELECT rel_path
         FROM notes
         WHERE is_corpus_only = 0
         ORDER BY inbound_degree DESC, rel_path ASC
         LIMIT 1",
    )?;
    let concept_opt: Option<String> = stmt.query_row([], |r| r.get(0)).optional()?;
    if concept_opt.is_some() {
        return Ok(concept_opt);
    }
    let mut fallback =
        conn.prepare_cached("SELECT rel_path FROM notes ORDER BY rel_path LIMIT 1")?;
    fallback.query_row([], |r| r.get(0)).optional()
}

/// Returns a default landing query for `cnx-float` startup: prefers the highest-inbound-degree
/// concept note in the active vault via the indexed `(is_corpus_only, inbound_degree DESC, rel_path)`
/// covering order without scanning `links`.
pub fn default_landing_concept_id(
    profile: &ResolvedVaultProfile,
) -> Result<(SnapshotMeta, Option<String>), StoreError> {
    with_snapshot(profile, false, |tx, _| {
        Ok(default_landing_concept_id_in_tx(tx)?)
    })
}

fn load_stored_body_links_in_tx(
    conn: &Connection,
    source_id: &str,
) -> Result<Vec<StoredBodyLink>, rusqlite::Error> {
    let mut stmt = conn.prepare_cached(
        "SELECT origin, raw_target, display_text, resolution_kind, resolved_rel_path,
                utf8_start, utf8_end
         FROM links
         WHERE source_rel_path = ?1 AND origin != 'frontmatter_category'
         ORDER BY utf8_start ASC, link_id ASC",
    )?;
    let rows = stmt.query_map([source_id], |r| {
        Ok(StoredBodyLink {
            origin: r.get(0)?,
            raw_target: r.get(1)?,
            display_text: r.get(2)?,
            resolution_kind: r.get(3)?,
            resolved_id: r.get(4)?,
            utf8_start: r.get::<_, i64>(5)? as usize,
            utf8_end: r.get::<_, i64>(6)? as usize,
        })
    })?;
    rows.collect()
}

fn load_virtual_autolink_spans_in_tx(
    conn: &Connection,
    source_id: &str,
) -> Result<Vec<VirtualAutolinkSpan>, rusqlite::Error> {
    let mut stmt = conn.prepare_cached(
        "SELECT m.target_rel_path, m.utf8_start, m.utf8_end
         FROM implicit_mentions m
         JOIN notes t ON t.rel_path = m.target_rel_path
         WHERE m.source_rel_path = ?1
         ORDER BY m.utf8_start ASC",
    )?;
    let rows = stmt.query_map([source_id], |r| {
        Ok(VirtualAutolinkSpan {
            target_id: r.get(0)?,
            utf8_start: r.get::<_, i64>(1)? as usize,
            utf8_end: r.get::<_, i64>(2)? as usize,
        })
    })?;
    rows.collect()
}

fn build_float_local_graph_in_tx(
    conn: &Connection,
    focus_id: &str,
) -> Result<Option<DisplayGraphPayload>, rusqlite::Error> {
    let mut stmt = conn.prepare_cached(
        "SELECT source_rel_path, resolved_rel_path,
                CASE WHEN origin = 'body_embed' THEN 'embed' ELSE 'link' END AS edge_kind,
                COUNT(*) AS weight
         FROM links
         WHERE resolved_rel_path IS NOT NULL
           AND source_rel_path != resolved_rel_path
           AND (source_rel_path = ?1 OR resolved_rel_path = ?1)
         GROUP BY source_rel_path, resolved_rel_path, edge_kind
         ORDER BY weight DESC, source_rel_path ASC, resolved_rel_path ASC, edge_kind ASC
         LIMIT 64",
    )?;
    let rows = stmt.query_map([focus_id], |r| {
        Ok(DisplayGraphEdge {
            source: r.get(0)?,
            target: r.get(1)?,
            kind: r.get(2)?,
            count: r.get::<_, i64>(3)? as usize,
        })
    })?;

    let mut edges = Vec::new();
    let mut neighbor_ids = BTreeSet::new();
    neighbor_ids.insert(focus_id.to_string());
    for r in rows {
        let e = r?;
        neighbor_ids.insert(e.source.clone());
        neighbor_ids.insert(e.target.clone());
        edges.push(e);
    }
    if neighbor_ids.len() <= 1 {
        return Ok(None);
    }

    let id_vec: Vec<String> = neighbor_ids.into_iter().collect();
    let mut nodes = Vec::with_capacity(id_vec.len());
    for chunk in id_vec.chunks(400) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT rel_path, title FROM notes WHERE rel_path IN ({placeholders}) ORDER BY rel_path"
        );
        let mut n_stmt = conn.prepare(&sql)?;
        let chunk_rows = n_stmt.query_map(params_from_iter(chunk.iter()), |r| {
            let id: String = r.get(0)?;
            let title: String = r.get(1)?;
            let url = note_local_url(&id);
            Ok(DisplayGraphNode {
                id,
                title,
                url,
                degree: 0,
            })
        })?;
        for r in chunk_rows {
            nodes.push(r?);
        }
    }

    if nodes.len() <= 1 {
        return Ok(None);
    }

    Ok(Some(prune_display_graph(
        &nodes,
        &edges,
        GraphBudgetLimits {
            max_nodes: 32,
            max_edges: 64,
            max_bytes: 65_536,
        },
        Some(focus_id),
    )))
}

fn load_float_catalog_entries_in_tx(
    conn: &Connection,
    ids: &BTreeSet<String>,
) -> Result<BTreeMap<String, FloatCatalogEntry>, rusqlite::Error> {
    let mut out = BTreeMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let id_vec: Vec<&String> = ids.iter().collect();
    for chunk in id_vec.chunks(400) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT rel_path, title, description, definition_summary
             FROM notes WHERE rel_path IN ({placeholders})"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(chunk.iter().copied()), |r| {
            let id: String = r.get(0)?;
            let title: String = r.get(1)?;
            let description: Option<String> = r.get(2)?;
            let summary: String = r.get(3)?;
            let url = note_local_url(&id);
            Ok(FloatCatalogEntry {
                id,
                title,
                url,
                preview: summary,
                description,
            })
        })?;
        for r in rows {
            let entry = r?;
            out.insert(entry.id.clone(), entry);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::normalize::fold_str;
    use crate::resolver::{NoteSymbol, VaultSymbolTable};
    use std::collections::HashSet;

    fn sample_symbols() -> VaultSymbolTable {
        VaultSymbolTable::build(
            vec![
                NoteSymbol {
                    rel_path: "docs/Core Concept.md".to_string(),
                    title: "Core Concept".to_string(),
                    folded_title: fold_str("Core Concept"),
                    is_corpus_only: false,
                    aliases: vec![],
                    folded_aliases: vec![],
                    heading_titles_folded: HashSet::new(),
                    heading_slugs: HashSet::new(),
                    block_ids: HashSet::new(),
                },
                NoteSymbol {
                    rel_path: "docs/Auto Link.md".to_string(),
                    title: "Auto Link".to_string(),
                    folded_title: fold_str("Auto Link"),
                    is_corpus_only: false,
                    aliases: vec!["Virtual Link".to_string()],
                    folded_aliases: vec![fold_str("Virtual Link")],
                    heading_titles_folded: HashSet::new(),
                    heading_slugs: HashSet::new(),
                    block_ids: HashSet::new(),
                },
                NoteSymbol {
                    rel_path: "docs/Caller.md".to_string(),
                    title: "Caller".to_string(),
                    folded_title: fold_str("Caller"),
                    is_corpus_only: false,
                    aliases: vec![],
                    folded_aliases: vec![],
                    heading_titles_folded: HashSet::new(),
                    heading_slugs: HashSet::new(),
                    block_ids: HashSet::new(),
                },
            ],
            Vec::<String>::new(),
        )
    }

    #[test]
    fn strips_raw_html_scripts_images_dangerous_schemes_and_spoofed_internal_links() {
        let symbols = sample_symbols();
        let malicious = "---\ndescription: Hostile note\n---\n\
# Safe Heading\n\n\
<script>window.__pwned = 1;</script>\n\n\
Inline <img src=\"x\" onerror=\"alert(1)\"> and <iframe src=\"https://evil.example\"></iframe>.\n\n\
![pixel](https://evil.example/track.png) and ![secret](file:///etc/passwd)\n\n\
[xss](javascript:alert(1)) and [local](file:///C:/Windows/win.ini) and [data](data:text/html,<script>alert(1)</script>) and [spoof](cnx-internal://t1/0).\n";

        let (html, refs) = render_note_markdown_to_html("docs/Caller.md", malicious, &symbols, &[]);
        assert!(refs.is_empty());
        assert!(html.starts_with("<div data-note-content>"));
        assert!(!html.contains("<script"));
        assert!(!html.contains("window.__pwned"));
        assert!(!html.contains("<img"));
        assert!(!html.contains("onerror"));
        assert!(!html.contains("<iframe"));
        assert!(!html.contains("javascript:"));
        assert!(!html.contains("file://"));
        assert!(!html.contains("data:text/html"));
        assert!(!html.contains("cnx-internal://"));
        assert!(!html.contains("<a "));
        assert!(html.contains("[Image: pixel]"));
        assert!(html.contains("xss and local and data and spoof."));
    }

    #[test]
    fn renders_resolved_wikilinks_unresolved_spans_attachments_footnotes_and_virtual_autolinks() {
        let symbols = sample_symbols();
        let raw = "Connects [[Core Concept]], ![[diagram.png]], and [[Missing Term]][^1] while mentioning Virtual Link and Virtual Link twice.\n\n[^1]: Footnote body.\n";
        let first_pos = raw.find("Virtual Link").unwrap();
        let second_pos = raw.rfind("Virtual Link").unwrap();
        let virtual_spans = vec![
            VirtualAutolinkSpan {
                target_id: "docs/Auto Link.md".to_string(),
                utf8_start: first_pos,
                utf8_end: first_pos + "Virtual Link".len(),
            },
            VirtualAutolinkSpan {
                target_id: "docs/Auto Link.md".to_string(),
                utf8_start: second_pos,
                utf8_end: second_pos + "Virtual Link".len(),
            },
        ];

        let (html, refs) =
            render_note_markdown_to_html("docs/Caller.md", raw, &symbols, &virtual_spans);
        assert!(refs.contains("docs/Core Concept.md"));
        assert!(refs.contains("docs/Auto Link.md"));
        assert!(html.contains(
            "<a class=\"website-link\" href=\"/note/docs/Core%20Concept.md\" data-note-id=\"docs/Core Concept.md\">Core Concept</a>"
        ));
        assert!(
            html.contains(
                "<span class=\"website-link website-link--attachment\">diagram.png</span>"
            )
        );
        assert!(
            html.contains(
                "<span class=\"website-link website-link--unresolved\">Missing Term</span>"
            )
        );
        assert!(html.contains("<sup class=\"footnote-ref\">[1]</sup>"));
        assert!(html.contains("<div class=\"footnote-definition\"><span class=\"footnote-label\">[1]</span> <p>Footnote body.</p>\n</div>"));
        assert_eq!(
            html.matches("data-autolink=\"true\"").count(),
            1,
            "virtual autolink must decorate at most the first unlinked occurrence: {html}"
        );
        assert!(html.contains(
            "<a class=\"website-link\" href=\"/note/docs/Auto%20Link.md\" data-note-id=\"docs/Auto Link.md\" data-autolink=\"true\">Virtual Link</a>"
        ));
    }

    #[test]
    fn rejects_all_seven_token_spoofing_vectors_even_when_real_wikilinks_exist() {
        let symbols = sample_symbols();
        let hostile_with_real_link = "\
Legitimate [[Core Concept]] link.\n\n\
1. [backslash](cnx\\-internal://t1/0) and [bs2](cnx\\-tok:0)\n\
2. [exact](cnx-tok:0)\n\
3. [dec_colon](cnx-tok&#58;0)\n\
4. [hex_colon](cnx-tok&#x3a;0)\n\
5. [dec_dash](cnx&#45;tok:0)\n\
6. [ref_link][spoof]\n\
7. [plus_zero](cnx-tok:+0) and [lead_zero](cnx-tok:00)\n\n\
[spoof]: cnx-tok:0\n";

        let (html, refs) =
            render_note_markdown_to_html("docs/Caller.md", hostile_with_real_link, &symbols, &[]);
        assert_eq!(refs.len(), 1);
        assert!(refs.contains("docs/Core Concept.md"));
        assert_eq!(
            html.matches("<a ").count(),
            1,
            "only the genuine wikilink may emit an <a> anchor, never any user-authored Markdown link: {html}"
        );
        assert!(!html.contains("cnx-tok"));
    }
}
