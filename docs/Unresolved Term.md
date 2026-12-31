---
aliases:
  - Red Link
description: Deterministically missing link target referenced in body prose or categories before a corresponding concept note exists.
categories:
  - "[[Core Concept]]"
---
You can link to a term while drafting or clipping, then create its note later. `cnx unresolved` groups missing targets and ranks them by inbound reference count, most referenced first. Repeated links from the same note each count. Once you define the term, [[Auto Link]] can find plain-text mentions in earlier notes such as [[Synthetic Clippings]].

Under the six-state link resolver defined in [[Architecture]], only confirmed `Missing` targets enter the unresolved ranking, strictly excluding `Ambiguous` basename collisions, `OutOfScope` shadow notes, `Attachment` media embeds, and `BrokenFragment` anchor errors.
