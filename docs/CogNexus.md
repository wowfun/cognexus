---
aliases:
  - cnx
description: Local-first knowledge infrastructure for concepts, cognition, and terminology across plain-text Obsidian vaults, millisecond CLI/floating lookup, and static concept graphs.
categories:
  - "[[Core Concept]]"
---
CogNexus turns a local Markdown vault into a concept dictionary and a searchable corpus. Each concept has its own note. Passages from across the vault show how people use the term, even before it has a definition.

Following [[File over App]], Markdown files are the sole source of truth. The [[Segment Index]] supplies examples for each [[Concept Neighborhood]]. [[Auto Link]] finds mentions that could become links, and the [[Unresolved Term]] list helps you decide which concepts to define next.

## Working with a vault

Use `cnx` from the terminal (see [[CLI Contract]]), the resident Tauri v2 floating window (`cnx-float`) for quick lookup, or the optional PowerToys Command Palette extension (`cnx-cmdpal`) for quick capture. The [[Obsidian CLI Bridge]] lets you open notes in Obsidian for editing.

For read-only browsing, publish the notes to GitHub Pages with the upstream `jekyll-obsidian` builder, its `kb` theme, and `pretty-aui`. See [[Architecture]] for the rules that govern indexing and writing to public vaults.

## MVP scope

CogNexus runs locally without an LLM or a vector database. The MVP leaves rich-text editing to your editor and site builds to the upstream CLI. It includes no build wrapper, MCP server, or agent skill.
