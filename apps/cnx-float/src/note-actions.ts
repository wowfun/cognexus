import { isComposingKeyEvent } from "./vendor/pretty-aui/core/dom.js";
import { createFocusTrap, type FocusController } from "./vendor/pretty-aui/core/focus.js";
import { createIcon } from "./ui/icons.js";
import type { NoteChange, SwitcherNoteItem, VaultSummary } from "./types.js";

interface ActionTarget {
  note: SwitcherNoteItem;
  vault: VaultSummary;
}

const actions = [
  ["rename", "Rename", "edit"],
  ["move", "Move", "folder"],
  ["delete", "Delete", "archive"],
] as const;

export function mountNoteActions(
  panel: HTMLElement,
  lookup: (id: string) => ActionTarget | null,
  folders: (path: string) => Promise<readonly string[]>,
  apply: (target: ActionTarget, change: NoteChange) => void,
  focusSearch: () => void,
) {
  const doc = panel.ownerDocument;
  const win = doc.defaultView!;
  const controller = new AbortController();
  const { signal } = controller;
  const overlay = doc.createElement("div");
  overlay.className = "cnx-note-actions";
  const popup = doc.createElement("div");
  overlay.append(popup);
  let dialogTrap: FocusController | null = null;

  const releaseTrap = () => {
    dialogTrap?.destroy();
    dialogTrap = null;
  };

  const close = (restore = false) => {
    releaseTrap();
    if (!overlay.parentNode) return;
    overlay.remove();
    popup.replaceChildren();
    if (restore) focusSearch();
  };
  const button = (text: string) => {
    const el = doc.createElement("button");
    el.type = "button";
    el.textContent = text;
    return el;
  };

  function prompt(target: ActionTarget, kind: NoteChange["kind"], label: string) {
    releaseTrap();
    const { vault, note } = target;
    const parent = note.id.slice(0, Math.max(0, note.id.lastIndexOf("/")));
    const form = doc.createElement("form");
    popup.removeAttribute("style");
    popup.setAttribute("role", "dialog");
    popup.setAttribute("aria-label", label + " note");
    popup.setAttribute("aria-modal", "true");
    popup.replaceChildren(form);
    const title = doc.createElement("strong");
    title.textContent = label + " · " + note.id;
    title.title = note.id;
    form.append(title);
    const cancel = button("Cancel");
    cancel.addEventListener("click", () => close(true));
    const submit = button(label);
    submit.type = "submit";
    submit.dataset["action"] = kind;
    const footer = doc.createElement("footer");
    footer.append(cancel, submit);
    const message = doc.createElement("small");
    const warning = vault.visibility === "public" ? "Public vault · " + vault.vault_name : "";
    message.textContent = warning;
    let input: HTMLInputElement | HTMLSelectElement | undefined;
    if (kind === "rename") {
      const name = doc.createElement("input");
      name.setAttribute("aria-label", "New note name");
      name.value = note.id.split("/").pop()!.replace(/\.md$/i, "");
      name.autocomplete = "off";
      const original = name.value;
      name.addEventListener("input", () => {
        submit.disabled = !name.value.trim() || name.value.trim() === original;
      });
      submit.disabled = true;
      input = name;
    } else if (kind === "move") {
      const option = (text: string, path = "") => {
        const el = doc.createElement("option");
        el.textContent = text;
        el.value = path;
        return el;
      };
      const select = doc.createElement("select");
      select.setAttribute("aria-label", "Destination folder");
      select.append(option("Loading folders…"));
      select.disabled = submit.disabled = true;
      input = select;
      void folders(vault.vault_root).then((paths) => {
        if (!form.isConnected) return;
        select.replaceChildren();
        for (const path of paths) {
          if (path !== parent) select.append(option(path || "/", path));
        }
        if (!select.options.length) {
          select.append(option("No other folders available"));
          return;
        }
        select.disabled = submit.disabled = false;
        if (doc.activeElement === cancel || !popup.contains(doc.activeElement)) {
          select.focus();
        }
      }).catch(() => {
        if (form.isConnected) select.replaceChildren(option("Unable to load folders"));
      });
    } else {
      message.textContent = [warning, "Move this note to .trash?"].filter(Boolean).join(" · ");
    }
    if (input) form.append(input);
    if (message.textContent) form.append(message);
    form.append(footer);
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      if (submit.disabled || !form.isConnected) return;
      const change: NoteChange = kind === "rename" ? { kind, name: input!.value.trim() }
        : kind === "move" ? { kind, folder: input!.value } : { kind };
      close(true);
      apply(target, change);
    });
    const initialControl = input instanceof HTMLInputElement ? input : cancel;
    dialogTrap = createFocusTrap({
      container: popup,
      initialFocus: initialControl,
      restoreFocusOnDestroy: false,
    });
    if (input instanceof HTMLInputElement) {
      input.focus();
      input.select();
    } else {
      cancel.focus();
    }
  }

  function show(row: HTMLElement, x: number, y: number) {
    close();
    const target = lookup(row.dataset["itemId"]!);
    if (!target) return;
    popup.setAttribute("role", "menu");
    popup.setAttribute("aria-label", target.note.id);
    popup.removeAttribute("aria-modal");
    for (const [kind, label, icon] of actions) {
      const item = button(label);
      item.prepend(createIcon({ doc, name: icon, size: 15 }));
      item.dataset["action"] = kind;
      item.setAttribute("role", "menuitem");
      item.addEventListener("click", () => prompt(target, kind, label));
      popup.append(item);
    }
    panel.append(overlay);
    popup.style.left = Math.max(5, Math.min(x, win.innerWidth - popup.offsetWidth - 5)) + "px";
    popup.style.top = Math.max(5, Math.min(y, win.innerHeight - popup.offsetHeight - 5)) + "px";
    popup.querySelector("button")!.focus();
  }

  panel.addEventListener("contextmenu", (event) => {
    const row = (event.target as Element).closest<HTMLElement>("[data-item-id]");
    if (!row) return;
    event.preventDefault();
    show(row, event.clientX, event.clientY);
  }, { signal });
  panel.addEventListener("keydown", (event) => {
    if (event.key !== "ContextMenu" && !(event.shiftKey && event.key === "F10")) return;
    if (overlay.parentNode) return;
    const row = panel.querySelector<HTMLElement>('[data-item-id][aria-selected="true"]');
    if (!row) return;
    event.preventDefault();
    const rect = row.getBoundingClientRect();
    show(row, rect.left + 20, rect.top);
  }, { capture: true, signal });
  overlay.addEventListener("pointerdown", (event) => {
    if (event.target === overlay) {
      event.preventDefault();
      close(true);
    }
  });
  overlay.addEventListener("keydown", (event) => {
    event.stopPropagation();
    if (isComposingKeyEvent(event)) return;
    if (event.key === "Escape") {
      event.preventDefault();
      close(true);
      return;
    }
    const menu = popup.getAttribute("role") === "menu";
    const down = menu && event.key === "ArrowDown";
    const up = menu && event.key === "ArrowUp";
    if (!menu && dialogTrap) return;
    if (event.key !== "Tab" && !down && !up) return;
    event.preventDefault();
    const controls = [...popup.querySelectorAll<HTMLElement>("button:enabled, input:enabled, select:enabled")];
    const index = controls.indexOf(doc.activeElement as HTMLElement);
    controls[(index + (up || event.shiftKey ? -1 : 1) + controls.length) % controls.length]?.focus();
  });
  win.addEventListener("blur", () => close(), { signal });
  return { close, destroy() { close(); controller.abort(); } };
}
