---
description: Design philosophy asserting that durable digital knowledge belongs in open plain-text files rather than proprietary application databases.
categories:
  - "[[Core Concept]]"
---
File over App treats applications as replaceable lenses over user-owned plain-text Markdown files that remain readable, auditable, and versionable across decades.

In [[CogNexus]], this principle enforces two invariants:

1. **Zero schema lock-in and zero vault pollution**: Plain Markdown files without frontmatter work out of the box, alongside first-class support for `aliases`, `description`, `corpus_only`, and plain or double-quoted `categories` wikilinks. All derived SQLite indexes live in a disposable local cache directory outside the vault (see [[CLI Contract]]), leaving the vault untouched.
2. **Portable link syntax**: Every materialized [[Auto Link]] target obeys standard Obsidian and static-compiler resolution rules without proprietary markup.
