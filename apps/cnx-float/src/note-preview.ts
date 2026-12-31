import type { Destroyable } from "./vendor/pretty-aui/core/dom.js";
import { bindFlowFocus } from "./vendor/pretty-aui/core/focus.js";
import type { PreviewProperty, SwitcherNotePreview } from "./types.js";

function propertyList(doc: Document, fields: readonly PreviewProperty[], open: (target: string) => void) {
  const list = doc.createElement("dl");
  for (const field of fields) {
    const label = doc.createElement("dt");
    const icon = doc.createElementNS("http://www.w3.org/2000/svg", "svg");
    icon.setAttribute("aria-hidden", "true");
    icon.setAttribute("viewBox", "0 0 16 16");
    const path = doc.createElementNS(icon.namespaceURI, "path");
    path.setAttribute("d", field.name === "aliases"
      ? "M2 11v-1a3 3 0 0 1 3-3h8m-4-4 4 4-4 4"
      : field.list ? "M2 4h.2M2 8h.2M2 12h.2M5 4h9M5 8h9M5 12h9" : "M2 4h12M2 8h8M2 12h10");
    icon.append(path);
    label.append(icon, field.name);
    const values = doc.createElement("dd");
    for (const { text, target } of field.values) {
      if (target) {
        const link = doc.createElement("button");
        link.type = "button";
        link.textContent = text;
        link.title = target;
        link.addEventListener("click", () => open(target));
        values.append(link);
      } else {
        const value = doc.createElement("span");
        value.textContent = text;
        values.append(value);
      }
    }
    list.append(label, values);
  }
  return list;
}

/** A tooltip inside the Float window. It must never displace the hovered row. */
export function mountNotePreview(
  panel: HTMLElement,
  read: (id: string) => Promise<SwitcherNotePreview>,
  open: (target: string) => void,
) {
  const doc = panel.ownerDocument;
  const win = doc.defaultView!;
  const card = doc.createElement("aside");
  card.className = "cnx-note-preview";
  card.id = "cnx-note-preview";
  card.setAttribute("role", "tooltip");
  const path = doc.createElement("strong");
  const content = doc.createElement("div");
  const yaml = doc.createElement("pre");
  const excerpt = doc.createElement("p");
  card.append(path, content);

  let current: HTMLElement | null = null;
  let pointerX = 0;
  let timer: number | undefined;
  let generation = 0;
  let flowBinder: Destroyable | null = null;
  const close = () => {
    generation++;
    win.clearTimeout(timer);
    flowBinder?.destroy();
    flowBinder = null;
    current?.removeAttribute("aria-describedby");
    current = null;
    card.remove();
  };
  const positionExcerpt = (rect: DOMRect) => {
    const above = rect.top > win.innerHeight - rect.bottom;
    const available = above ? rect.top : win.innerHeight - rect.bottom;
    card.style.maxHeight = Math.max(0, available - 12) + "px";
    card.style.bottom = above ? win.innerHeight - rect.top + 5 + "px" : "auto";
    card.style.top = above ? "auto" : rect.bottom + 5 + "px";
    // Clamp to complete lines even when there is only one result in a short window.
    const line = parseFloat(win.getComputedStyle(excerpt).lineHeight) || 19;
    const padding = parseFloat(win.getComputedStyle(card).paddingBottom) || 8;
    const lines = Math.floor((available - 14 - excerpt.offsetTop - padding) / line);
    excerpt.style.webkitLineClamp = String(Math.max(1, Math.min(5, lines)));
    card.style.left = Math.max(8, Math.min(pointerX - 24, win.innerWidth - card.offsetWidth - 8)) + "px";
  };
  const positionYaml = (rect: DOMRect) => {
    // Even a single-result window has room beside the pointer for several YAML lines.
    const right = pointerX < win.innerWidth / 2;
    const room = right ? win.innerWidth - pointerX : pointerX;
    card.style.maxWidth = Math.max(0, Math.min(room - 16, win.innerWidth * 0.65)) + "px";
    card.style[right ? "right" : "left"] = "8px";
    card.style.top = Math.max(8, Math.min(rect.top, win.innerHeight - card.offsetHeight - 8)) + "px";
    card.toggleAttribute("data-scrollable", content.scrollHeight > content.clientHeight);
  };
  const show = async (row: HTMLElement, id: string, request: number) => {
    const { frontmatter, properties, excerpt: text } = await read(id).catch(() => ({
      frontmatter: null, properties: [], excerpt: "Preview unavailable.",
    }));
    if (request !== generation || !panel.contains(row) || row.dataset["itemId"] !== id) return;
    path.textContent = id;
    content.replaceChildren();
    card.removeAttribute("style");
    card.removeAttribute("data-scrollable");
    excerpt.style.removeProperty("-webkit-line-clamp");
    if (properties.length) {
      content.append(propertyList(doc, properties, open));
    } else if (frontmatter) {
      yaml.textContent = frontmatter;
      content.append(yaml);
    }
    const interactive = !!content.querySelector("button");
    card.setAttribute("role", interactive ? "note" : "tooltip");
    card.setAttribute("aria-label", id);
    if (text || !frontmatter) {
      excerpt.textContent = text || "No text to preview.";
      content.append(excerpt);
    }
    panel.append(card);
    flowBinder?.destroy();
    flowBinder = null;
    if (interactive) {
      const anchor = panel.querySelector<HTMLElement>("[data-search-panel-input]") ?? row;
      flowBinder = bindFlowFocus({
        container: card,
        anchor,
        onFlowExit: close,
      });
    }
    content.scrollTop = 0;
    const rect = row.getBoundingClientRect();
    if (frontmatter) positionYaml(rect);
    else positionExcerpt(rect);
    row.setAttribute("aria-describedby", card.id);
  };

  const controller = new AbortController();
  const signal = controller.signal;
  panel.addEventListener("pointermove", (event) => { pointerX = event.clientX; }, { signal });
  panel.addEventListener("pointerover", (event) => {
    if (event.pointerType === "touch" || card.contains(event.target as Node) || panel.querySelector(".cnx-note-actions")) return;
    pointerX = event.clientX;
    const row = (event.target as Element).closest<HTMLElement>("[data-item-id]");
    if (row === current) return;
    close();
    const id = row?.dataset["itemId"];
    if (!row || !id) return;
    current = row;
    const request = generation;
    timer = win.setTimeout(() => void show(row, id, request), 320);
  }, { signal });
  panel.addEventListener("pointerout", (event) => {
    const next = event.relatedTarget;
    if (next instanceof Node && (current?.contains(next) || card.contains(next))) return;
    close();
  }, { signal });
  for (const type of ["scroll", "pointerdown", "keydown", "input"]) {
    panel.addEventListener(type, (event) => {
      if (event instanceof KeyboardEvent) {
        if (
          event.altKey &&
          !event.ctrlKey &&
          !event.metaKey &&
          !event.shiftKey &&
          event.key.toLowerCase() === "p" &&
          !panel.querySelector(".cnx-note-actions")
        ) {
          const row = panel.querySelector<HTMLElement>('[data-item-id][aria-selected="true"]');
          const id = row?.dataset["itemId"];
          if (row && id) {
            event.preventDefault();
            event.stopPropagation();
            if (card.isConnected && current === row) {
              close();
            } else {
              close();
              current = row;
              const rect = row.getBoundingClientRect();
              pointerX = rect.left + 32;
              void show(row, id, generation);
            }
            return;
          }
        }
        if (event.key === "Escape" && card.isConnected) {
          const focusInsideCard = card.contains(event.target as Node);
          event.preventDefault();
          event.stopPropagation();
          close();
          if (focusInsideCard) {
            panel.querySelector<HTMLInputElement>("[data-search-panel-input]")?.focus();
          }
          return;
        }
        if (event.key === "Tab" && card.isConnected && flowBinder) {
          return;
        }
      }
      if (!card.contains(event.target as Node)) close();
    }, { capture: true, signal });
  }
  win.addEventListener("blur", close, { signal });
  win.addEventListener("resize", close, { signal });
  return {
    close,
    destroy() {
      close();
      controller.abort();
    },
  };
}
