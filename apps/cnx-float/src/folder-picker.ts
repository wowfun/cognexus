import { isComposingKeyEvent } from "./vendor/pretty-aui/core/dom.js";
import { createIcon } from "./ui/icons.js";
import type { VaultSummary } from "./types.js";

const MAX_RENDERED_FOLDERS = 150;

export function createFolderPicker(
  doc: Document,
  listFolders: (vaultPath: string) => Promise<readonly string[]>,
  onChange: () => void,
  focusSearch: () => void,
) {
  const host = doc.createElement("div");
  host.className = "cnx-folder-picker";
  const trigger = doc.createElement("button");
  trigger.type = "button";
  trigger.dataset["auiFocusSuppress"] = "true";
  trigger.setAttribute("aria-label", "New note folder");
  trigger.setAttribute("aria-haspopup", "listbox");
  trigger.setAttribute("aria-expanded", "false");
  const label = doc.createElement("span");
  trigger.append(createIcon({ doc, name: "folder", size: 16 }), label,
    createIcon({ doc, name: "chevron-down", size: 14 }));
  const reset = doc.createElement("button");
  reset.type = "button";
  reset.dataset["auiFocusSuppress"] = "true";
  reset.setAttribute("aria-label", "Reset new note folder");
  reset.append(createIcon({ doc, name: "close", size: 12 }));
  host.append(trigger, reset);

  const menu = doc.createElement("div");
  menu.className = "cnx-folder-menu";
  const search = doc.createElement("div");
  const filter = doc.createElement("input");
  filter.type = "text";
  filter.autocomplete = "off";
  filter.placeholder = "Search folders…";
  filter.dataset["auiFocusSuppress"] = "true";
  filter.setAttribute("aria-label", "Search folders");
  filter.setAttribute("role", "combobox");
  filter.setAttribute("aria-autocomplete", "list");
  filter.setAttribute("aria-expanded", "true");
  search.append(createIcon({ doc, name: "search", size: 16 }), filter);
  const list = doc.createElement("div");
  list.id = "cnx-note-folders";
  list.setAttribute("role", "listbox");
  list.setAttribute("aria-label", "Note folders");
  filter.setAttribute("aria-controls", list.id);
  const status = doc.createElement("div");
  status.setAttribute("role", "status");
  menu.append(search, list, status);

  let vault: VaultSummary | null = null;
  let selected: string | null = null;
  let folders: readonly string[] = [];
  let active = -1;
  let generation = 0;
  const destination = () => selected ?? vault?.default_note_folder ?? "";
  const updateLabel = () => {
    label.textContent = destination() || "/";
    trigger.title = "New note folder · " + label.textContent;
    reset.hidden = selected === null;
  };
  const outside = (event: Event) => {
    if (!host.contains(event.target as Node)) close();
  };
  const close = () => {
    generation++;
    doc.removeEventListener("pointerdown", outside, true);
    doc.removeEventListener("focusin", outside, true);
    trigger.setAttribute("aria-expanded", "false");
    menu.remove();
    folders = [];
    list.replaceChildren();
    filter.removeAttribute("aria-activedescendant");
  };
  const choose = (folder: string | null) => {
    close();
    selected = folder === vault?.default_note_folder ? null : folder;
    updateLabel();
    onChange();
    focusSearch();
  };
  const highlight = (index: number) => {
    list.children[active]?.setAttribute("aria-selected", "false");
    active = index;
    const el = list.children[index];
    if (!el) {
      filter.removeAttribute("aria-activedescendant");
      return;
    }
    el.setAttribute("aria-selected", "true");
    filter.setAttribute("aria-activedescendant", el.id);
    el.scrollIntoView?.({ block: "nearest" });
  };
  const render = () => {
    const query = filter.value.trim().toLowerCase().replaceAll("\\", "/");
    list.replaceChildren();
    let initial = 0;
    let totalMatched = 0;
    const activeDest = destination();
    const matched: string[] = [];
    for (const folder of folders) {
      const path = folder || "/";
      if (!path.toLowerCase().includes(query)) continue;
      totalMatched += 1;
      if (matched.length < MAX_RENDERED_FOLDERS) {
        matched.push(folder);
      } else if (!query && folder === activeDest) {
        matched[MAX_RENDERED_FOLDERS - 1] = folder;
      }
    }
    for (const folder of matched) {
      const path = folder || "/";
      if (!query && folder === activeDest) initial = list.childElementCount;
      const option = doc.createElement("div");
      option.id = list.id + "-" + list.childElementCount;
      option.dataset["path"] = folder;
      option.setAttribute("role", "option");
      option.setAttribute("aria-selected", "false");
      option.textContent = path;
      option.title = path;
      list.append(option);
    }
    if (!totalMatched) {
      status.textContent = "No matching folders";
    } else if (totalMatched > list.childElementCount) {
      status.textContent = `Showing ${list.childElementCount} of ${totalMatched} folders — type to narrow`;
    } else {
      status.textContent = "";
    }
    list.scrollTop = 0;
    highlight(initial);
  };
  const open = async () => {
    if (!vault || trigger.disabled) return;
    const request = ++generation;
    filter.value = "";
    status.textContent = "Loading folders…";
    host.append(menu);
    trigger.setAttribute("aria-expanded", "true");
    doc.addEventListener("pointerdown", outside, true);
    doc.addEventListener("focusin", outside, true);
    filter.focus();
    try {
      const next = await listFolders(vault.vault_root);
      if (request !== generation) return;
      folders = next;
      render();
    } catch {
      if (request === generation) status.textContent = "Unable to list folders. Refresh the vault.";
    }
  };
  trigger.addEventListener("click", () => {
    if (menu.parentNode) close();
    else void open();
  });
  reset.addEventListener("click", () => choose(null));
  filter.addEventListener("input", () => {
    if (folders.length) render();
  });
  list.addEventListener("pointerdown", (event) => event.preventDefault());
  list.addEventListener("click", (event) => {
    const path = (event.target as HTMLElement).dataset["path"];
    if (path !== undefined) choose(path);
  });
  filter.addEventListener("keydown", (event) => {
    if (isComposingKeyEvent(event)) return;
    const count = list.childElementCount;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      close();
      trigger.focus();
    } else if (event.key === "Enter") {
      event.preventDefault();
      const path = list.children[active]?.getAttribute("data-path");
      if (path != null) choose(path);
    } else if (count && (event.key === "ArrowUp" || event.key === "ArrowDown")) {
      event.preventDefault();
      highlight((active + (event.key === "ArrowDown" ? 1 : -1) + count) % count);
    }
  });

  return {
    host,
    close,
    update(next: VaultSummary | null, busy: boolean) {
      if (vault?.vault_root !== next?.vault_root || vault?.vault_id !== next?.vault_id ||
          vault?.default_note_folder !== next?.default_note_folder) {
        close();
        selected = null;
      }
      vault = next;
      if (busy) close();
      trigger.disabled = reset.disabled = busy || !vault;
      updateLabel();
    },
    target(title: string) {
      // A path typed into the switcher already specifies a destination.
      return selected && !/[\\/]/.test(title) ? selected + "/" + title : title;
    },
  };
}
