use crate::ofm::{LinkOccurrenceKind, parse_inline_wikilink};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;
use yaml_rust2::{Yaml, YamlEmitter, YamlLoader};

const UTF8_BOM: char = '\u{FEFF}';

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CategoryLink {
    pub raw_target: String,
    pub display: Option<String>,
    pub line: u32,
    pub utf8_start: usize,
    pub utf8_end: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FrontmatterDiagnostic {
    pub severity: String,
    pub code: String,
    pub property: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedFrontmatter {
    pub byte_end: usize,
    pub line_count: u32,
    pub aliases: Vec<String>,
    pub description: Option<String>,
    pub corpus_only: Option<bool>,
    pub categories: Vec<CategoryLink>,
    pub plain_categories: Vec<String>,
    pub diagnostics: Vec<FrontmatterDiagnostic>,
}

pub fn parse_frontmatter(raw: &str) -> ParsedFrontmatter {
    let bom_len = if raw.starts_with(UTF8_BOM) {
        UTF8_BOM.len_utf8()
    } else {
        0
    };

    let Some((yaml_body, first_end, byte_end, line_count)) = split_frontmatter_bounds(raw, bom_len)
    else {
        return ParsedFrontmatter {
            byte_end: bom_len,
            line_count: 0,
            ..ParsedFrontmatter::default()
        };
    };

    let Some(yaml_src) = yaml_body else {
        // Unclosed frontmatter: emit error diagnostic without swallowing the rest of the document body.
        return ParsedFrontmatter {
            byte_end: bom_len,
            line_count: 0,
            diagnostics: vec![FrontmatterDiagnostic {
                severity: "error".to_string(),
                code: "unclosed_frontmatter".to_string(),
                property: None,
                message: "frontmatter is missing a closing --- or ... delimiter".to_string(),
            }],
            ..ParsedFrontmatter::default()
        };
    };

    let mut out = ParsedFrontmatter {
        byte_end,
        line_count,
        ..ParsedFrontmatter::default()
    };

    let docs = match YamlLoader::load_from_str(yaml_src) {
        Ok(docs) => docs,
        Err(err) => {
            out.diagnostics.push(FrontmatterDiagnostic {
                severity: "error".to_string(),
                code: "invalid_yaml".to_string(),
                property: None,
                message: format!("invalid YAML frontmatter: {err}"),
            });
            return out;
        }
    };

    let Some(doc) = docs.first() else {
        return out;
    };
    if doc.is_null() {
        return out;
    }
    let Some(map) = doc.as_hash() else {
        out.diagnostics.push(FrontmatterDiagnostic {
            severity: "error".to_string(),
            code: "invalid_frontmatter_root".to_string(),
            property: None,
            message: "frontmatter root must be a YAML mapping".to_string(),
        });
        return out;
    };

    for (k, v) in map {
        let Some(key) = k.as_str() else {
            continue;
        };
        match key {
            "aliases" => {
                if let Some(arr) = v.as_vec() {
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            let clean: String = s.trim().nfc().collect();
                            if !clean.is_empty() && !out.aliases.contains(&clean) {
                                out.aliases.push(clean);
                            }
                        } else {
                            out.diagnostics.push(FrontmatterDiagnostic {
                                severity: "warning".to_string(),
                                code: "invalid_aliases_entry".to_string(),
                                property: Some("aliases".to_string()),
                                message: "aliases entries must be strings".to_string(),
                            });
                        }
                    }
                } else if !v.is_null() {
                    out.diagnostics.push(FrontmatterDiagnostic {
                        severity: "error".to_string(),
                        code: "invalid_aliases".to_string(),
                        property: Some("aliases".to_string()),
                        message: "aliases must be a YAML array of strings".to_string(),
                    });
                }
            }
            "description" => {
                if let Some(s) = v.as_str() {
                    let clean: String = s.trim().nfc().collect();
                    if !clean.is_empty() {
                        out.description = Some(clean);
                    }
                } else if !v.is_null() {
                    out.diagnostics.push(FrontmatterDiagnostic {
                        severity: "error".to_string(),
                        code: "invalid_description".to_string(),
                        property: Some("description".to_string()),
                        message: "description must be a string".to_string(),
                    });
                }
            }
            "corpus_only" => {
                if let Some(b) = v.as_bool() {
                    out.corpus_only = Some(b);
                } else {
                    out.diagnostics.push(FrontmatterDiagnostic {
                        severity: "error".to_string(),
                        code: "invalid_corpus_only".to_string(),
                        property: Some("corpus_only".to_string()),
                        message: "corpus_only must be a YAML boolean".to_string(),
                    });
                }
            }
            "categories" => {
                if let Some(arr) = v.as_vec() {
                    let mut cat_search_cursor =
                        find_top_level_yaml_key_offset(yaml_src, "categories");
                    for item in arr {
                        // In YAML, unquoted `- [[A]]` parses into a nested 2D `Yaml::Array`.
                        // Both double-quoted `"- \"[[A]]\""` and single-quoted `"- '[[A]]'"` parse cleanly as `Yaml::String`.
                        if item.as_vec().is_some() {
                            out.diagnostics.push(FrontmatterDiagnostic {
                                severity: "error".to_string(),
                                code: "unquoted_wikilink".to_string(),
                                property: Some("categories".to_string()),
                                message: "categories wikilink entries must be quoted YAML strings (e.g. \"[[Target]]\"); unquoted [[Target]] parses as a nested YAML array".to_string(),
                            });
                            continue;
                        }
                        let Some(s) = item.as_str() else {
                            out.diagnostics.push(FrontmatterDiagnostic {
                                severity: "error".to_string(),
                                code: "invalid_categories_entry".to_string(),
                                property: Some("categories".to_string()),
                                message: "categories entries must be strings".to_string(),
                            });
                            continue;
                        };
                        let trimmed = s.trim();
                        let is_wikilink_candidate = s.starts_with("[[")
                            || s.ends_with("]]")
                            || trimmed.starts_with("[[")
                            || trimmed.ends_with("]]");
                        if let Some(mut cat) = parse_frontmatter_wikilink(s) {
                            let (line, u_start, u_end) = locate_category_span(
                                raw,
                                first_end,
                                yaml_src,
                                trimmed,
                                &mut cat_search_cursor,
                            );
                            cat.line = line;
                            cat.utf8_start = u_start;
                            cat.utf8_end = u_end;
                            out.categories.push(cat);
                        } else if is_wikilink_candidate {
                            out.diagnostics.push(FrontmatterDiagnostic {
                                severity: "error".to_string(),
                                code: "invalid_category_wikilink".to_string(),
                                property: Some("categories".to_string()),
                                message: format!(
                                    "categories wikilink entry '{s}' must use \"[[Target]]\" or \"[[Target|Label]]\" syntax"
                                ),
                            });
                        } else {
                            let clean: String = trimmed.nfc().collect();
                            if !clean.is_empty() && !out.plain_categories.contains(&clean) {
                                out.plain_categories.push(clean);
                            }
                        }
                    }
                } else if !v.is_null() {
                    out.diagnostics.push(FrontmatterDiagnostic {
                        severity: "error".to_string(),
                        code: "invalid_categories".to_string(),
                        property: Some("categories".to_string()),
                        message: "categories must be a YAML array of strings".to_string(),
                    });
                }
            }
            _ => {}
        }
    }

    out
}

pub fn parse_frontmatter_wikilink(value: &str) -> Option<CategoryLink> {
    let trimmed = value.trim();
    let tok = parse_inline_wikilink(trimmed)?;
    if tok.kind != LinkOccurrenceKind::Link || tok.token_len != trimmed.len() {
        return None;
    }
    if tok.target.contains(['[', ']']) {
        return None;
    }
    let target: String = tok.target.nfc().collect();
    if target.is_empty() {
        return None;
    }
    let display = match tok.display {
        Some(d) => {
            if d.contains(['[', ']']) {
                return None;
            }
            let clean: String = d.nfc().collect();
            if clean.is_empty() {
                return None;
            }
            Some(clean)
        }
        None => None,
    };
    Some(CategoryLink {
        raw_target: target,
        display,
        line: 1,
        utf8_start: 0,
        utf8_end: 0,
    })
}

fn find_top_level_yaml_key_offset(yaml_src: &str, key: &str) -> usize {
    let mut pos = 0usize;
    while pos < yaml_src.len() {
        let rest = &yaml_src[pos..];
        let line_len = rest.find('\n').map_or(rest.len(), |i| i + 1);
        let line = &rest[..line_len];
        if let Some(after_key) = line.strip_prefix(key)
            && after_key.trim_start_matches([' ', '\t']).starts_with(':')
        {
            return pos + key.len();
        }
        pos += line_len;
    }
    0
}

fn locate_category_span(
    raw: &str,
    first_end: usize,
    yaml_src: &str,
    token: &str,
    cursor: &mut usize,
) -> (u32, usize, usize) {
    let search_from = (*cursor).min(yaml_src.len());
    if let Some(rel) = yaml_src[search_from..].find(token) {
        let yaml_pos = search_from + rel;
        *cursor = yaml_pos + token.len();
        let file_start = first_end + yaml_pos;
        let file_end = file_start + token.len();
        let line = 1 + raw[..file_start].bytes().filter(|&b| b == b'\n').count() as u32;
        (line, file_start, file_end)
    } else {
        (1, 0, 0)
    }
}

#[derive(Debug, Serialize)]
pub struct PreviewProperty {
    pub name: String,
    pub list: bool,
    pub values: Vec<PreviewValue>,
}

#[derive(Debug, Serialize)]
pub struct PreviewValue {
    pub text: String,
    pub target: Option<String>,
}

fn preview_value(value: &Yaml) -> PreviewValue {
    if let Some(text) = value.as_str() {
        if let Some(link) = parse_frontmatter_wikilink(text) {
            return PreviewValue {
                text: link.display.unwrap_or_else(|| link.raw_target.clone()),
                target: Some(link.raw_target),
            };
        }
        return PreviewValue {
            text: if text.is_empty() {
                "\"\"".into()
            } else {
                text.into()
            },
            target: None,
        };
    }
    let mut yaml = String::new();
    let _ = YamlEmitter::new(&mut yaml).dump(value);
    PreviewValue {
        text: yaml.trim_start_matches("---\n").trim_end().to_owned(),
        target: None,
    }
}

/// Keep property order and literal values. Ill-formed headers fall back to their source.
pub(crate) fn preview_properties(raw: &str) -> Vec<PreviewProperty> {
    let Some((Some(body), ..)) = split_frontmatter_bounds(raw, 0) else {
        return Vec::new();
    };
    let Ok(docs) = YamlLoader::load_from_str(body) else {
        return Vec::new();
    };
    let Some(map) = docs.first().and_then(Yaml::as_hash) else {
        return Vec::new();
    };
    let mut properties = Vec::new();
    for (key, value) in map {
        let Some(name) = key.as_str() else {
            return Vec::new();
        };
        let values = match value.as_vec() {
            Some(items) if !items.is_empty() => items.iter().map(preview_value).collect(),
            _ => vec![preview_value(value)],
        };
        properties.push(PreviewProperty {
            name: name.to_owned(),
            list: value.as_vec().is_some(),
            values,
        });
    }
    properties
}

/// Preserve the source delimiters, comments and indentation without decoding arbitrary YAML.
pub(crate) fn frontmatter_source(raw: &str) -> Option<&str> {
    let raw = raw.strip_prefix(UTF8_BOM).unwrap_or(raw);
    let (Some(_), _, end, _) = split_frontmatter_bounds(raw, 0)? else {
        return None;
    };
    Some(raw[..end].trim_end_matches(['\r', '\n']))
}

fn split_frontmatter_bounds(
    raw: &str,
    bom_len: usize,
) -> Option<(Option<&str>, usize, usize, u32)> {
    let after_bom = &raw[bom_len..];
    let first_line_len = after_bom.find('\n')? + 1;
    let first_line_trimmed = after_bom[..first_line_len].trim_end_matches([' ', '\t', '\r', '\n']);
    if first_line_trimmed != "---" {
        return None;
    }
    let first_end = bom_len + first_line_len;

    let mut pos = first_end;
    let mut line_count = 1u32;

    while pos < raw.len() {
        let rest = &raw[pos..];
        let line_len = rest.find('\n').map_or(rest.len(), |idx| idx + 1);
        let line = &rest[..line_len];
        let trimmed_end = line.trim_end_matches([' ', '\t', '\r', '\n']);
        line_count += 1;
        if matches!(trimmed_end, "---" | "...") {
            return Some((
                Some(&raw[first_end..pos]),
                first_end,
                pos + line_len,
                line_count,
            ));
        }
        pos += line_len;
    }

    Some((None, first_end, raw.len(), line_count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_canonical_properties_accepts_quoted_categories_and_records_spans() {
        let good = "---\ncustom_nested:\n  inner: 42\naliases:\n  - Foo\n  - Bar\ndescription: \"Refers to [[A]] in prose.\"\ncategories:\n  - \"[[A]]\"\n  - '[[B|Label B]]'\n---   \nBody.\n";
        let parsed = parse_frontmatter(good);
        assert!(parsed.diagnostics.is_empty());
        assert_eq!(parsed.aliases, vec!["Foo", "Bar"]);
        assert_eq!(
            parsed.description.as_deref(),
            Some("Refers to [[A]] in prose.")
        );
        assert_eq!(parsed.categories.len(), 2);
        assert_eq!(parsed.categories[0].line, 9);
        assert_eq!(
            &good[parsed.categories[0].utf8_start..parsed.categories[0].utf8_end],
            "[[A]]"
        );
        assert_eq!(parsed.categories[1].line, 10);
        assert_eq!(
            &good[parsed.categories[1].utf8_start..parsed.categories[1].utf8_end],
            "[[B|Label B]]"
        );

        let mixed = "---\ncategories:\n  - \"[[ValidCat]]\"\n  - [[UnquotedCat]]\n  - '[[SingleQuotedCat]]'\n---\nBody.\n";
        let mixed_parsed = parse_frontmatter(mixed);
        assert!(
            mixed_parsed
                .diagnostics
                .iter()
                .any(|d| d.code == "unquoted_wikilink")
        );
        assert_eq!(mixed_parsed.categories.len(), 2);
        assert_eq!(mixed_parsed.categories[0].raw_target, "ValidCat");
        assert_eq!(mixed_parsed.categories[1].raw_target, "SingleQuotedCat");

        let unclosed = "---\ntitle: Oops\nBody with [[Link]].\n";
        let unc_parsed = parse_frontmatter(unclosed);
        assert_eq!(unc_parsed.byte_end, 0);
        assert!(
            unc_parsed
                .diagnostics
                .iter()
                .any(|d| d.code == "unclosed_frontmatter")
        );
    }

    #[test]
    fn parses_utf8_bom_frontmatter_and_preserves_exact_on_disk_byte_offsets() {
        let with_bom = "\u{FEFF}---\r\ndescription: BOM note\r\ncategories:\r\n  - \"[[CatA]]\"\r\n---\r\nBody.\r\n";
        let parsed = parse_frontmatter(with_bom);
        assert!(parsed.diagnostics.is_empty());
        assert_eq!(parsed.description.as_deref(), Some("BOM note"));
        assert_eq!(parsed.categories.len(), 1);
        assert_eq!(parsed.categories[0].line, 4);
        assert_eq!(
            &with_bom[parsed.categories[0].utf8_start..parsed.categories[0].utf8_end],
            "[[CatA]]"
        );
        assert_eq!(&with_bom[parsed.byte_end..], "Body.\r\n");

        let bom_without_fm = "\u{FEFF}# Heading\n\nBody.\n";
        let no_fm = parse_frontmatter(bom_without_fm);
        assert_eq!(no_fm.byte_end, 3);
        assert_eq!(no_fm.line_count, 0);
        assert_eq!(&bom_without_fm[no_fm.byte_end..], "# Heading\n\nBody.\n");
    }
}
