---
aliases:
  - Passage Index
  - 片段分词索引
description: Structural Markdown passage slicer, fullwidth/case-folded byte mapper, and Aho-Corasick lexicon matcher.
categories:
  - "[[Core Concept]]"
---
Whole-file search dilutes relevance in long notes and daily streams while losing the exact passage where a term was used. [[Segment Index]] slices notes along heading breadcrumbs (`H1 > H2`), paragraphs, list items, blockquotes, and `^block-id` anchors while recording exact 0-based UTF-8 byte ranges.

During indexing, titles and explicit `aliases` of eligible concept entries (excluding `corpus_only` stream files, single-character surfaces, pure ASCII digit strings, common short English stopwords, and historical anchor labels) build a deterministic overlapping Aho-Corasick automaton with precomputed word-boundary guards (`[A-Za-z0-9_]` and Unicode `[\p{L}\p{M}\p{Nd}]` outside unspaced East/Southeast Asian scripts) and greedy leftmost-longest tie-breaking.

Literal search works even when a term has no dictionary entry. For queries of three or more normalized characters, SQLite FTS5 ranks candidate passages by BM25 using a trigram index. Shorter queries use substring search. The engine verifies literal matches and factors match density into the final ranking.

For each returned passage, the engine builds a byte map to trace matches back to the original UTF-8 text. This preserves exact offsets when normalization applies NFC, folds fullwidth ASCII to halfwidth, or expands case variants and digraphs such as `ß -> ss` and `Ǆ -> dž` per grapheme cluster.
