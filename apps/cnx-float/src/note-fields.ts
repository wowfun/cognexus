import { isComposingKeyEvent } from "./vendor/pretty-aui/core/dom.js";
import type { NewNoteMetadata, SwitcherNoteItem } from "./types.js";

const separator = /[,，、]/;

// A comma inside a complete wikilink is part of the target name.
function categoryParts(value: string): string[] {
  const parts = [""];
  for (const token of value.match(/\[\[[^\]]*\]\]|[^,，、\[]+|./gu) ?? []) {
    if (token.length === 1 && separator.test(token)) parts.push("");
    else parts[parts.length - 1] += token;
  }
  return parts.map((part) => part.trim());
}

function splitValues(value: string): string[] {
  return [...new Set(value.split(separator).map((part) => part.trim()).filter(Boolean))];
}

export function createNoteFields(
  doc: Document,
  onChange: () => void,
  onKeyDown: (event: KeyboardEvent) => void,
) {
  const row = doc.createElement("div");
  row.className = "cnx-note-fields";
  const field = (name: string, hint: string) => {
    const el = doc.createElement("input");
    el.type = "text";
    el.name = name.toLowerCase();
    el.placeholder = name;
    el.autocomplete = "off";
    el.dataset["auiFocusSuppress"] = "true";
    el.setAttribute("aria-label", name);
    el.title = hint;
    el.addEventListener("input", onChange);
    row.append(el);
    return el;
  };
  const aliases = field("Aliases", "Optional aliases, separated by commas");
  const description = field("Description", "Optional description");
  const categories = field("Categories", "Optional categories, separated by commas");
  const list = doc.createElement("div");
  list.id = "cnx-category-options";
  list.setAttribute("role", "listbox");
  list.setAttribute("aria-orientation", "vertical");
  list.setAttribute("aria-label", "Suggested categories");
  list.hidden = true;
  row.append(list);
  categories.setAttribute("role", "combobox");
  categories.setAttribute("aria-controls", list.id);
  categories.setAttribute("aria-autocomplete", "list");
  categories.setAttribute("aria-expanded", "false");

  // Key by display path so an existing category and its note share one row.
  const candidates = new Map<string, string>();
  let selected = -1;
  const close = () => {
    selected = -1;
    list.hidden = true;
    list.replaceChildren();
    categories.setAttribute("aria-expanded", "false");
    categories.removeAttribute("aria-activedescendant");
  };

  const choose = (name: string) => {
    const parts = categoryParts(categories.value);
    parts.pop();
    const target = separator.test(name) ? `[[${name}]]` : name;
    categories.value = [...parts.filter(Boolean), target, ""].join(", ");
    close();
    onChange();
  };

  const suggest = () => {
    close();
    const parts = categoryParts(categories.value.toLowerCase());
    const query = parts.pop()!.replace(/^\[\[/, "");
    const used = new Set(parts.map((part) => part.replace(/^\[\[|\]\]$/g, "")));
    for (const [path, target] of candidates) {
      const key = path.toLowerCase();
      if (used.has(key) || used.has(target.toLowerCase()) || !key.includes(query)) continue;
      const option = doc.createElement("div");
      option.id = `${list.id}-${list.childElementCount}`;
      option.setAttribute("role", "option");
      option.setAttribute("aria-selected", "false");
      option.dataset["target"] = target;
      option.title = path;
      const split = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\")) + 1;
      const title = doc.createElement("span");
      title.textContent = path.slice(split);
      option.append(title);
      if (split) {
        const folder = doc.createElement("small");
        folder.textContent = path.slice(0, split);
        option.append(folder);
      }
      option.addEventListener("pointerdown", (event) => event.preventDefault());
      option.addEventListener("click", () => choose(target));
      list.append(option);
      if (list.childElementCount === 8) break;
    }
    list.hidden = !list.childElementCount;
    list.scrollTop = 0;
    if (!list.hidden) {
      // The floating menu must fit even when the native window has only one result.
      row.closest<HTMLElement>("[data-search-panel]")?.style.setProperty(
        "--cnx-category-menu-height", `${list.offsetHeight}px`,
      );
    }
    categories.setAttribute("aria-expanded", String(!list.hidden));
  };

  categories.addEventListener("focus", suggest);
  categories.addEventListener("click", () => {
    if (list.hidden) suggest();
  });
  categories.addEventListener("input", suggest);
  categories.addEventListener("blur", close);
  row.addEventListener("keydown", (event) => {
    if (isComposingKeyEvent(event)) return;
    if (event.target === categories && !event.ctrlKey && !event.metaKey && !event.altKey) {
      if (event.key === "Escape" && !list.hidden) {
        event.preventDefault();
        close();
        return;
      }
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        if (list.hidden) suggest();
        const count = list.childElementCount;
        if (!count) return;
        event.preventDefault();
        list.children[selected]?.setAttribute("aria-selected", "false");
        selected = event.key === "ArrowDown"
          ? (selected + 1) % count
          : selected <= 0 ? count - 1 : selected - 1;
        const option = list.children[selected]!;
        option.setAttribute("aria-selected", "true");
        categories.setAttribute("aria-activedescendant", option.id);
        option.scrollIntoView?.({ block: "nearest", inline: "nearest" });
        return;
      }
      if (event.key === "Enter" && selected >= 0 && !event.shiftKey) {
        event.preventDefault();
        choose(list.children[selected]!.getAttribute("data-target")!);
        return;
      }
    }
    onKeyDown(event);
  });

  return {
    row,
    close,
    setCandidates(targets: readonly string[], notes: readonly SwitcherNoteItem[]) {
      // Existing categories come first. Other notes can become new category targets.
      const byTitle = new Map<string, string | null>();
      for (const note of notes) {
        byTitle.set(note.title, byTitle.has(note.title) ? null : note.display_path);
      }
      candidates.clear();
      for (const target of targets) {
        const path = byTitle.get(target) ?? target;
        if (!candidates.has(path)) candidates.set(path, target);
      }
      for (const note of notes) {
        if (!candidates.has(note.display_path)) {
          candidates.set(note.display_path, byTitle.get(note.title) ? note.title : note.display_path);
        }
      }
      if (doc.activeElement === categories) suggest();
    },
    read(): NewNoteMetadata {
      return {
        aliases: splitValues(aliases.value),
        description: description.value.trim() || null,
        categories: [...new Set(categoryParts(categories.value).filter(Boolean))],
      };
    },
    clear() {
      aliases.value = description.value = categories.value = "";
      close();
    },
  };
}
