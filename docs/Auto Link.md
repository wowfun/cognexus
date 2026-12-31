---
aliases:
  - Autolink
  - 自动补链
description: Bidirectional link discovery and patch generation governed by leftmost-longest matching, token boundary alignment, and document-wide idempotency.
categories:
  - "[[Core Concept]]"
---
[[CogNexus]] retains all detected mentions in the [[Segment Index]], including overlapping matches. The renderer can display a mention as a virtual link without changing the Markdown file. Writing a link to disk requires a separate proposal for that document. ^autolink-modes

When generating writeback proposals, the engine marks protected byte spans across the entire target document (frontmatter, fenced/indented code including unclosed trailing fences, inline code, existing links, and headings) and seeds `linked_targets` with all existing explicit body link targets. Among non-self, unambiguous, token-aligned candidates outside protected spans, it selects `Leftmost-Longest` matches and proposes at most the first occurrence per unlinked target, formatting alias or path-disambiguated matches as `[[Target|Surface]]`.

Before applying a proposal, the writer checks that the generated link resolves uniquely to the intended note under the rules in [[Architecture]]. Once applied, the link counts as an existing body link, so a second pass skips that target.
