---
description: Primary lookup unit combining a concept's canonical definition, categories, outgoing links, category members, and contextual corpus citations.
categories:
  - "[[Core Concept]]"
---
When a term resolves to one note, `cnx get` shows its Concept Neighborhood. The card starts with the note's `description` (or its first paragraph), `aliases`, and `categories`. It then shows outgoing links, concepts that use this note as a category, and example passages from [[Segment Index]] containing explicit links or plain-text mentions.

If no note matches, the same lookup returns passages containing the literal query. For example, `cnx get "dictionary example sentences"` finds the phrase in [[Synthetic Clippings]] even though it has no concept note.
