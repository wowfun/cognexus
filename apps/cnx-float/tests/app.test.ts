import { afterEach, describe, expect, it, vi } from "vitest";
import { mountCnxFloatApp } from "../src/app.js";
import type { CnxFloatIpc } from "../src/ipc.js";
import {
  normalizeWebSearchState,
  validateWebSearchTemplate,
} from "../src/web-search.js";
import {
  DEFAULT_FLOAT_SHORTCUTS,
  DEFAULT_WEB_SEARCH_SELECTED_ID,
  DEFAULT_WEB_SEARCH_SOURCES,
  type FloatAppState,
  type FloatShortcutBindings,
  type ListNotesResponse,
  type SwitcherNoteItem,
  type SwitcherNotePreview,
  type VaultSummary,
  type WebSearchSource,
} from "../src/types.js";

function sampleVault(
  visibility: "private" | "public" = "private",
): VaultSummary {
  return {
    vault_root: "/vault",
    default_note_folder: "",
    vault_name: "cognexus",
    vault_id: "vault-1",
    visibility,
    host_os: "windows",
    write_owner: "windows",
    can_write_directly: true,
  };
}

function sampleNotes(): SwitcherNoteItem[] {
  return [
    {
      id: "docs/Auto Link.md",
      display_path: "docs/Auto Link",
      title: "Auto Link",
      aliases: ["Virtual Link", "自动补链"],
      inbound_degree: 4,
      file_blake3: "note-hash", mtime_ns: 300,
    },
    {
      id: "docs/Architecture.md",
      display_path: "docs/Architecture",
      title: "Architecture",
      aliases: ["Boundary Contracts"],
      inbound_degree: 2,
      file_blake3: "note-hash", mtime_ns: 200,
    },
    {
      id: ".agents/config/cognexus/config.toml",
      display_path: ".agents/config/cognexus/config.toml",
      title: "config.toml",
      aliases: [],
      inbound_degree: 0,
      file_blake3: "note-hash", mtime_ns: 100,
    },
  ];
}

function createMockIpc(overrides?: {
  visibility?: "private" | "public";
  notes?: SwitcherNoteItem[];
  initialShortcuts?: FloatShortcutBindings;
}) {
  let notes = overrides?.notes ?? sampleNotes();
  let vault = sampleVault(overrides?.visibility ?? "private");
  let state: FloatAppState = {
    pinned: true,
    shortcuts: {
      ...DEFAULT_FLOAT_SHORTCUTS,
      ...(overrides?.initialShortcuts ?? {}),
    },
    web_search_sources: [...DEFAULT_WEB_SEARCH_SOURCES],
    web_search_selected_id: DEFAULT_WEB_SEARCH_SELECTED_ID,
  };

  let windowShownHandler: (() => void) | null = null;
  let openSettingsHandler: (() => void) | null = null;

  const ipc: CnxFloatIpc = {
    getAppState: vi.fn(async () => ({
      ...state,
      shortcuts: { ...(state.shortcuts ?? {}) },
    })),
    listVaults: vi.fn(async () => [
      { name: "cognexus", path: "/vault", active: true },
      { name: "Work", path: "/A/Work", active: false },
      { name: "Work", path: "/B/Work", active: false },
    ]),
    openVaultManager: vi.fn(async () => {}),
    listNoteFolders: vi.fn(async () => ["", "Daily", "docs", "docs/Daily"]),
    previewNote: vi.fn(async (_path: string, target: string) => ({
      frontmatter: null, properties: [], excerpt: "Preview " + target,
    })),
    setActiveVault: vi.fn(async (vaultPath: string) => {
      vault = {
        ...vault,
        vault_root: vaultPath,
        vault_name: vaultPath === "/vault" ? "cognexus" : vaultPath.split("/").pop()!,
      };
      return vault;
    }),
    listNotes: vi.fn(async (): Promise<ListNotesResponse> => ({
      unchanged: false,
      meta: {
        host_os: "windows",
        vault_id: vault.vault_id,
        index_generation: 1,
        committed_at_ms: 1000,
      },
      vault,
      notes,
      categories: ["Core Concept", "Tools", "AI"],
    })),
    openNote: vi.fn(async ({ target }) => ({
      target_rel_path: target,
      state: "succeeded",
      used_uri_fallback: false,
      ok: true,
      message: target,
    })),
    changeNote: vi.fn(async ({ target }) => ({ rel_path: target, written_index_pending: false })),
    createNote: vi.fn(async ({ titleOrPath, allowPublicWrite }) => {
      if (vault.visibility === "public" && !allowPublicWrite) {
        throw {
          code: "public_vault_write_refused",
          message: "Public vault requires confirmation",
        };
      }
      const relPath = titleOrPath.endsWith(".md")
        ? titleOrPath
        : `docs/${titleOrPath}.md`;
      notes = [
        {
          id: relPath,
          display_path: relPath.replace(/\.md$/, ""),
          title: titleOrPath,
          aliases: [],
          inbound_degree: 0,
          file_blake3: "note-hash", mtime_ns: 999,
        },
        ...notes,
      ];
      return {
        rel_path: relPath,
        vault,
        written_index_pending: false,
      };
    }),
    appendCapture: vi.fn(async ({ text, allowPublicWrite }) => {
      if (vault.visibility === "public" && !allowPublicWrite) {
        throw {
          code: "public_vault_write_refused",
          message: "Public vault requires confirmation",
        };
      }
      return {
        vault,
        target_rel_path: "Daily/2026/2026-12-20.md",
        bytes_appended: text.length + 1,
      };
    }),
    syncVault: vi.fn(async () => ({
      meta: {
        host_os: "windows",
        vault_id: vault.vault_id,
        index_generation: 2,
        committed_at_ms: 2000,
      },
      vault,
      added_notes: 0,
      updated_notes: 0,
      removed_notes: 0,
    })),
    updateShortcuts: vi.fn(async (nextShortcuts) => {
      state = { ...state, shortcuts: { ...nextShortcuts } };
      return state;
    }),
    resetShortcuts: vi.fn(async () => {
      state = { ...state, shortcuts: { ...DEFAULT_FLOAT_SHORTCUTS } };
      return state;
    }),
    setAlwaysOnTop: vi.fn(async (pinned) => {
      state = { ...state, pinned };
      return pinned;
    }),
    selectWebSearch: vi.fn(async (sourceId: string) => {
      state = { ...state, web_search_selected_id: sourceId };
      return state;
    }),
    updateWebSearchSources: vi.fn(
      async ({
        sources,
        selectedId,
      }: {
        sources: readonly WebSearchSource[];
        selectedId?: string | null;
      }) => {
        const nextSources = [...sources];
        const nextSelected =
          selectedId && nextSources.some((s) => s.id === selectedId)
            ? selectedId
            : state.web_search_selected_id &&
                nextSources.some((s) => s.id === state.web_search_selected_id)
              ? state.web_search_selected_id
              : "google";
        state = {
          ...state,
          web_search_sources: nextSources,
          web_search_selected_id: nextSelected,
        };
        return state;
      },
    ),
    openWebSearch: vi.fn(async ({ sourceId, query }) => {
      const src =
        (state.web_search_sources ?? DEFAULT_WEB_SEARCH_SOURCES).find(
          (s) => s.id === sourceId,
        ) ?? DEFAULT_WEB_SEARCH_SOURCES[0]!;
      return src.url_template.replace("%s", encodeURIComponent(query.trim()));
    }),
    setWindowHeight: vi.fn(async () => {}),
    hideWindow: vi.fn(async () => {}),
    startDragging: vi.fn(async () => {}),
    onWindowShown: vi.fn(async (handler) => {
      windowShownHandler = handler;
      return () => {
        windowShownHandler = null;
      };
    }),
    onOpenSettings: vi.fn(async (handler) => {
      openSettingsHandler = handler;
      return () => {
        openSettingsHandler = null;
      };
    }),
  };

  return {
    ipc,
    emitWindowShown: () => windowShownHandler?.(),
    emitOpenSettings: () => openSettingsHandler?.(),
  };
}

async function mountPublicSwitcher() {
  const root = document.createElement("div");
  document.body.append(root);
  const { ipc, emitWindowShown } = createMockIpc({ visibility: "public" });
  const app = mountCnxFloatApp({ root, ipc, platform: "windows" });
  await app.ready;
  const input = root.querySelector<HTMLInputElement>(
    "[data-search-panel-input]",
  )!;
  return {
    app,
    ipc,
    emitWindowShown,
    root,
    input,
    action: () =>
      root.querySelector<HTMLButtonElement>(".aui-search-panel__notice-action"),
    edit(value: string) {
      input.value = value;
      input.dispatchEvent(new Event("input", { bubbles: true }));
    },
    submit(operation: "create" | "capture") {
      input.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Enter",
          ctrlKey: operation === "capture",
          bubbles: true,
        }),
      );
    },
  };
}

describe("CogNexus Float adaptive quick switcher & settings panel", () => {
  afterEach(() => {
    document.body.replaceChildren();
  });

  it("creates with optional frontmatter, completes the last category and renews confirmation on edit", async () => {
    const { root, app, ipc, edit, input, action } = await mountPublicSwitcher();
    const fields = root.querySelectorAll<HTMLInputElement>(".cnx-note-fields input");
    expect(Array.from(fields, (f) => f.placeholder)).toEqual([
      "Aliases", "Description", "Categories",
    ]);
    expect(Array.from(fields).every((f) => f.hasAttribute("data-aui-focus-suppress"))).toBe(true);
    const aliases = fields[0]!;
    const description = fields[1]!;
    const categories = fields[2]!;
    const type = (el: HTMLInputElement, text: string) => {
      el.focus();
      el.value = text;
      el.dispatchEvent(new Event("input", { bubbles: true }));
    };
    const key = (name: string) =>
      categories.dispatchEvent(new KeyboardEvent("keydown", {
        key: name, bubbles: true, cancelable: true,
      }));
    edit("Harness");
    type(aliases, " Agent Harness，脚手架, Agent Harness ");
    type(description, "One, two");
    type(categories, "AI，co");
    const options = () => root.querySelectorAll(".cnx-note-fields [role=option]");
    expect(options()[0]?.textContent).toBe("Core Concept");
    key("ArrowDown");
    key("Enter");
    expect(categories.value).toContain("Core Concept");
    expect(ipc.createNote).not.toHaveBeenCalled();
    key("Enter");
    await vi.waitFor(() => expect(action()).not.toBeNull());
    const old = action()!;
    type(description, "Updated, text");
    expect(action()).toBeNull();
    old.click();
    expect(ipc.createNote).toHaveBeenCalledOnce();
    app.openSettings();
    app.openSwitcher();
    const search = root.querySelector<HTMLInputElement>("[data-search-panel-input]")!;
    expect(search.value).toBe(input.value);
    search.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    await vi.waitFor(() => expect(action()).not.toBeNull());
    action()!.click();
    await vi.waitFor(() => expect(ipc.hideWindow).toHaveBeenCalled());
    expect(ipc.createNote).toHaveBeenLastCalledWith({
      vaultPath: "/vault", titleOrPath: "Harness", allowPublicWrite: true,
      metadata: {
        aliases: ["Agent Harness", "脚手架"], description: "Updated, text",
        categories: ["AI", "Core Concept"],
      },
    });
    expect(Array.from(fields, (f) => f.value)).toEqual(["", "", ""]);
    app.destroy();
  });

  it("displays category folders separately and inserts the target with either keyboard or mouse", async () => {
    const { app, root, ipc, edit, submit } = await mountPublicSwitcher();
    edit("Harness");
    const response = await ipc.listNotes();
    const original = response.notes[0]!;
    vi.mocked(ipc.listNotes).mockResolvedValueOnce({
      ...response,
      categories: ["Architecture"],
      notes: [...response.notes, {
        ...original, id: "Daily/2026/Auto Link.md", display_path: "Daily/2026/Auto Link",
      }],
    });
    await app.refreshNotes();
    const categories = root.querySelector<HTMLInputElement>('input[name="categories"]')!;
    categories.focus();
    const options = () => Array.from(root.querySelectorAll<HTMLElement>("#cnx-category-options [role=option]"));
    expect(options()[0]?.querySelector("span")?.textContent).toBe("Architecture");
    expect(options()[0]?.querySelector("small")?.textContent).toBe("docs/");
    expect(options().filter((el) => el.querySelector("span")?.textContent === "Architecture")).toHaveLength(1);
    const key = (name: string) => categories.dispatchEvent(new KeyboardEvent("keydown", {
      key: name, bubbles: true, cancelable: true,
    }));
    key("ArrowDown");
    key("Enter");
    expect(categories.value).toBe("Architecture, ");
    categories.value += "Auto";
    categories.dispatchEvent(new Event("input", { bubbles: true }));
    expect(options().map((el) => el.querySelector("small")?.textContent)).toEqual(["docs/", "Daily/2026/"]);
    options()[1]!.querySelector("small")!.click();
    submit("create");
    expect(vi.mocked(ipc.createNote).mock.calls[0]?.[0].metadata.categories)
      .toEqual(["Architecture", "Daily/2026/Auto Link"]);
    app.destroy();
  });

  it("keeps category choices within their vault and preserves commas in a wikilink", async () => {
    const { app, root, ipc, edit, submit } = await mountPublicSwitcher();
    const categories = root.querySelector<HTMLInputElement>('input[name="categories"]')!;
    edit("Harness");
    categories.focus();
    expect(root.querySelector(".cnx-note-fields [role=option]")?.textContent).toBe("Core Concept");
    categories.dispatchEvent(new KeyboardEvent("keydown", {
      key: "Escape", bubbles: true, cancelable: true,
    }));
    expect(ipc.hideWindow).not.toHaveBeenCalled();
    expect(categories.getAttribute("aria-expanded")).toBe("false");
    const response = await ipc.listNotes();
    vi.mocked(ipc.listNotes).mockResolvedValueOnce({
      ...response, vault: { ...response.vault, vault_root: "/other", vault_id: "2" },
      notes: [], categories: ["Tools, tips"],
    });
    await app.refreshNotes();
    const choices = root.querySelectorAll<HTMLElement>(".cnx-note-fields [role=option]");
    expect(choices).toHaveLength(1);
    choices[0]!.click();
    submit("create");
    expect(vi.mocked(ipc.createNote).mock.calls[0]?.[0].metadata.categories)
      .toEqual(["[[Tools, tips]]"]);
    app.destroy();
  });

  it("filters fresh folders and pins a confirmed write to the chosen destination", async () => {
    const { app, root, ipc, edit, input, submit, action } = await mountPublicSwitcher();
    const button = root.querySelector<HTMLButtonElement>('button[aria-label="New note folder"]')!;
    expect(button.parentElement!.previousElementSibling?.querySelector("select")).toBeTruthy();
    expect(button.textContent).toBe("/");
    expect(ipc.listNoteFolders).not.toHaveBeenCalled();
    edit("Harness");
    button.click();
    const filter = root.querySelector<HTMLInputElement>('input[aria-label="Search folders"]')!;
    filter.value = "CS/da";
    filter.dispatchEvent(new Event("input", { bubbles: true }));
    await vi.waitFor(() => expect(root.querySelector(".cnx-folder-menu [role=option]")?.textContent).toBe("docs/Daily"));
    filter.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    expect(document.activeElement).toBe(input);
    expect(input.value).toBe("Harness");
    submit("create");
    await vi.waitFor(() => expect(action()).not.toBeNull());
    expect(ipc.createNote).toHaveBeenCalledWith(expect.objectContaining({ titleOrPath: "docs/Daily/Harness" }));
    vi.mocked(ipc.listNoteFolders).mockResolvedValueOnce(["", "Empty"]);
    button.click();
    await vi.waitFor(() => expect(root.querySelector('[data-path="Empty"]')).toBeTruthy());
    root.querySelector<HTMLElement>('[data-path="Empty"]')!.click();
    expect(action()).toBeNull();
    expect(ipc.listNoteFolders).toHaveBeenCalledTimes(2);
    submit("create");
    await vi.waitFor(() => expect(action()).not.toBeNull());
    action()!.click();
    await vi.waitFor(() => expect(ipc.hideWindow).toHaveBeenCalledOnce());
    expect(ipc.createNote).toHaveBeenLastCalledWith(expect.objectContaining({
      vaultPath: "/vault", titleOrPath: "Empty/Harness", allowPublicWrite: true,
    }));
    edit("docs/Explicit");
    submit("create");
    expect(ipc.createNote).toHaveBeenLastCalledWith(expect.objectContaining({ titleOrPath: "docs/Explicit" }));
    app.destroy();
  });

  it("keeps old folders out after switching vaults, including pending requests", async () => {
    const { app, root, ipc } = await mountPublicSwitcher();
    const button = root.querySelector<HTMLButtonElement>('.cnx-folder-picker button')!;
    button.click();
    await vi.waitFor(() => expect(root.querySelector('[data-path="Daily"]')).toBeTruthy());
    root.querySelector<HTMLElement>('[data-path="Daily"]')!.click();
    expect(button.textContent).toBe("Daily");
    let resolve!: (folders: string[]) => void;
    vi.mocked(ipc.listNoteFolders).mockImplementationOnce(() => new Promise((done) => { resolve = done; }));
    button.click();
    const picker = root.querySelector<HTMLSelectElement>('select[aria-label="Vault"]')!;
    picker.value = "/B/Work";
    picker.dispatchEvent(new Event("change"));
    await vi.waitFor(() => expect(picker.disabled).toBe(false));
    expect(button.textContent).toBe("/");
    button.click();
    expect(ipc.listNoteFolders).toHaveBeenLastCalledWith("/B/Work");
    resolve(["Stale"]);
    await vi.waitFor(() => expect(root.querySelector('[data-path="Daily"]')).toBeTruthy());
    expect(root.querySelector('[data-path="Stale"]')).toBeNull();
    app.destroy();
  });

  it.each(["rename", "move", "delete"] as const)("confirms %s on the right-clicked note and keeps the query", async (kind) => {
    const { root, app, input, ipc, edit } = await mountPublicSwitcher();
    edit("A");
    const id = "docs/Architecture.md";
    const item = root.querySelector<HTMLElement>('[data-item-id="docs/Architecture.md"]')!;
    const rightClick = new MouseEvent("contextmenu", { bubbles: true, cancelable: true });
    item.dispatchEvent(rightClick);
    expect(rightClick.defaultPrevented).toBe(true);
    expect([...root.querySelectorAll('[role="menuitem"]')].map((el) => el.textContent)).toEqual(["Rename", "Move", "Delete"]);
    root.querySelector<HTMLButtonElement>('[data-action="' + kind + '"]')!.click();
    const form = root.querySelector<HTMLFormElement>(".cnx-note-actions form")!;
    expect(form.textContent).toContain(id);
    expect(form.textContent).toContain("Public vault");
    if (kind === "rename") {
      const name = form.querySelector("input")!;
      expect(name.value).toBe("Architecture");
      name.value = "New name";
      name.dispatchEvent(new Event("input", { bubbles: true }));
    } else if (kind === "move") {
      expect(ipc.listNoteFolders).toHaveBeenCalledWith("/vault");
      const folder = form.querySelector("select")!;
      await vi.waitFor(() => expect(folder.disabled).toBe(false));
      expect([...folder.options].map((o) => o.textContent)).toEqual(["/", "Daily", "docs/Daily"]);
      folder.value = "Daily";
    } else {
      expect(form.textContent).toContain(".trash");
    }
    expect(ipc.changeNote).not.toHaveBeenCalled();
    form.querySelector<HTMLButtonElement>('[type="submit"]')!.click();
    await vi.waitFor(() => expect(ipc.listNotes).toHaveBeenCalledTimes(2));
    expect(ipc.changeNote).toHaveBeenCalledWith({
      vaultPath: "/vault", target: id, expectedHash: "note-hash", allowPublicWrite: true,
      change: kind === "rename" ? { kind, name: "New name" } : kind === "move" ? { kind, folder: "Daily" } : { kind },
    });
    expect(input.value).toBe("A");
    expect(ipc.openNote).not.toHaveBeenCalled();
    expect(root.querySelector(".cnx-note-actions")).toBeNull();
    app.destroy();
  });

  it("cancels keyboard note actions without dismissing Float or opening a note", async () => {
    const { root, app, ipc, input } = await mountPublicSwitcher();
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "F10", shiftKey: true, bubbles: true, cancelable: true }));
    root.querySelector<HTMLButtonElement>('[data-action="delete"]')!.click();
    document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
    expect(root.querySelector(".cnx-note-actions")).toBeNull();
    expect(ipc.changeNote).not.toHaveBeenCalled();
    expect(ipc.hideWindow).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(input);
    app.destroy();
  });

  it("renders read-only property rows and opens only an explicitly clicked wiki target", async () => {
    const { app, root, ipc } = await mountPublicSwitcher();
    vi.mocked(ipc.previewNote).mockResolvedValueOnce({
      frontmatter: "---\n...", excerpt: "Body.",
      properties: [
        { name: "description", list: false, values: [{ text: "<img src=x>", target: null }] },
        { name: "categories", list: true, values: [{ text: "AI", target: "Artificial Intelligence" }] },
      ],
    });
    root.querySelector("[data-item-id]")!.dispatchEvent(new PointerEvent("pointerover", { bubbles: true }));
    await vi.waitFor(() => expect(root.querySelector(".cnx-note-preview dl")).not.toBeNull());
    expect(root.querySelector(".cnx-note-preview img, .cnx-note-preview pre")).toBeNull();
    expect(root.querySelector(".cnx-note-preview dd")?.textContent).toBe("<img src=x>");
    const links = root.querySelectorAll<HTMLButtonElement>(".cnx-note-preview button");
    expect(links).toHaveLength(1);
    expect(links[0]?.textContent).toBe("AI");
    links[0]!.click();
    expect(ipc.openNote).toHaveBeenCalledWith({ vaultPath: "/vault", target: "Artificial Intelligence" });
    app.destroy();
  });

  it("previews only the hovered result, ignores late responses and displays text safely", async () => {
    const { app, root, ipc, edit } = await mountPublicSwitcher();
    vi.useFakeTimers();
    try {
      const frontmatter = "---\ncustom:\n  key: '<img src=x>' # comment\n---";
      let resolve!: (preview: SwitcherNotePreview) => void;
      vi.mocked(ipc.previewNote).mockImplementationOnce(() => new Promise((done) => { resolve = done; }))
        .mockResolvedValueOnce({ frontmatter, properties: [], excerpt: "<img src=x> as text" });
      const rows = root.querySelectorAll<HTMLElement>("[data-item-id]");
      const card = () => root.querySelector('[role="tooltip"]');
      const hover = (index: number) => rows[index]!.dispatchEvent(new PointerEvent("pointerover", { bubbles: true }));
      hover(0);
      expect(ipc.previewNote).not.toHaveBeenCalled();
      await vi.advanceTimersByTimeAsync(350);
      expect(ipc.previewNote).toHaveBeenCalledWith("/vault", rows[0]!.dataset["itemId"]);
      hover(1);
      await vi.advanceTimersByTimeAsync(350);
      resolve({ properties: [], frontmatter: "---\nold: true\n---", excerpt: "stale" });
      await vi.advanceTimersByTimeAsync(10);
      expect(card()?.querySelector("pre")?.textContent).toBe(frontmatter);
      expect(card()?.querySelector("p")?.textContent).toBe("<img src=x> as text");
      expect(card()?.querySelector("img")).toBeNull();
      card()?.querySelector("pre")?.parentElement?.dispatchEvent(new Event("scroll"));
      expect(card()).not.toBeNull();
      rows[1]!.dispatchEvent(new PointerEvent("pointerout", { bubbles: true }));
      expect(card()).toBeNull();
      hover(0);
      edit("Harness");
      await vi.advanceTimersByTimeAsync(400);
      expect(ipc.previewNote).toHaveBeenCalledTimes(2);
      expect(card()).toBeNull();
      expect(ipc.openNote).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
      app.destroy();
    }
  });

  it("keeps YAML-only previews free of placeholder text and clears YAML for plain notes", async () => {
    const { app, root, ipc } = await mountPublicSwitcher();
    vi.useFakeTimers();
    try {
      vi.mocked(ipc.previewNote).mockResolvedValueOnce({
        frontmatter: "---\naliases: [Test]\n---", excerpt: "",
        properties: [{ name: "aliases", list: true, values: [{ text: "Test", target: null }] }],
      });
      const rows = root.querySelectorAll<HTMLElement>("[data-item-id]");
      const hover = async (index: number) => {
        rows[index]!.dispatchEvent(new PointerEvent("pointerover", { bubbles: true }));
        await vi.advanceTimersByTimeAsync(350);
        return root.querySelector('[role="tooltip"]')!;
      };
      const yaml = await hover(0);
      expect(yaml.querySelector("dt")?.textContent).toBe("aliases");
      expect(yaml.querySelector("dd")?.textContent).toBe("Test");
      expect(yaml.querySelector("button, pre")).toBeNull();
      expect(yaml.querySelector("p")).toBeNull();
      const plain = await hover(1);
      expect(plain.querySelector("pre, dl")).toBeNull();
      expect(plain.querySelector("p")?.textContent).toContain("Preview ");
    } finally {
      vi.useRealTimers();
      app.destroy();
    }
  });

  it("shows the active vault before search and keeps the query when switching the global selection", async () => {
    const { app, root, input, edit, ipc, submit, action } = await mountPublicSwitcher();
    const picker = root.querySelector<HTMLSelectElement>('select[aria-label="Vault"]')!;
    expect(picker).not.toBeNull();
    expect(picker.hasAttribute("data-aui-focus-suppress")).toBe(true);
    expect(input.parentElement?.firstElementChild?.contains(picker)).toBe(true);
    expect(picker.title).toBe("/vault");
    expect(picker.parentElement?.querySelector("span")?.textContent).toBe("cognexus");
    expect(picker.value).toBe("/vault");
    expect(picker.options[1]?.textContent).toContain("/A/Work");
    expect(picker.options[2]?.textContent).toContain("/B/Work");
    picker.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
    expect(ipc.startDragging).not.toHaveBeenCalled();
    edit("Remember this");
    submit("capture");
    await vi.waitFor(() => expect(action()).not.toBeNull());
    picker.value = "/B/Work";
    picker.dispatchEvent(new Event("change"));
    await vi.waitFor(() => expect(picker.disabled).toBe(false));
    expect(action()).toBeNull();
    expect(ipc.setActiveVault).toHaveBeenCalledWith("/B/Work");
    expect(ipc.listNotes).toHaveBeenLastCalledWith({ sync: true });
    expect(input.value).toBe("Remember this");
    expect(document.activeElement).toBe(input);
    expect(picker.title).toBe("/B/Work");
    submit("capture");
    await vi.waitFor(() => expect(action()).not.toBeNull());
    expect(ipc.appendCapture).toHaveBeenLastCalledWith(
      expect.objectContaining({ vaultPath: "/B/Work", allowPublicWrite: false }),
    );
    picker.value = "/vault";
    picker.dispatchEvent(new Event("change"));
    await vi.waitFor(() => expect(picker.title).toBe("/vault"));
    expect(ipc.setActiveVault).toHaveBeenLastCalledWith("/vault");
    expect(ipc.listNotes).toHaveBeenLastCalledWith({ sync: true });
    app.destroy();
  });

  it("keeps the previous vault on rejection and removes stale results after a failed switch reload", async () => {
    const { app, root, ipc } = await mountPublicSwitcher();
    const picker = root.querySelector<HTMLSelectElement>('select[aria-label="Vault"]')!;
    vi.mocked(ipc.setActiveVault).mockRejectedValueOnce(new Error("Unavailable"));
    picker.value = "/A/Work";
    picker.dispatchEvent(new Event("change"));
    await vi.waitFor(() => expect(root.textContent).toContain("Unavailable"));
    expect(picker.value).toBe("/vault");
    expect(root.querySelector('[role="option"]')).not.toBeNull();
    vi.mocked(ipc.listNotes).mockRejectedValueOnce(new Error("Cannot read index"));
    picker.value = "/A/Work";
    picker.dispatchEvent(new Event("change"));
    await vi.waitFor(() => expect(root.textContent).toContain("Cannot read index"));
    expect(picker.title).toBe("/A/Work");
    expect(root.querySelector('[role="option"]')).toBeNull();
    app.destroy();
  });

  it("keeps the query and offers the vault manager when Obsidian does not know the vault", async () => {
    const { root, app, ipc, edit, submit, input, action } = await mountPublicSwitcher();
    vi.mocked(ipc.openNote).mockRejectedValueOnce({
      code: "obsidian_vault_not_registered",
      message: "Open this folder as a vault in Obsidian.",
    });
    edit("Auto");
    submit("create");
    await vi.waitFor(() => expect(action()?.textContent).toBe("Manage vaults"));
    expect(root.textContent).toContain("Open this folder as a vault");
    expect(ipc.hideWindow).not.toHaveBeenCalled();
    expect(input.value).toBe("Auto");
    action()!.click();
    expect(ipc.openVaultManager).toHaveBeenCalledOnce();
    window.dispatchEvent(new Event("focus"));
    expect(ipc.listVaults).toHaveBeenCalledTimes(2);
    expect(ipc.setActiveVault).not.toHaveBeenCalled();
    app.destroy();
  });

  it("discards an older result after switching and opens the same note ID only in the new vault", async () => {
    const { root, app, ipc, submit } = await mountPublicSwitcher();
    const stale = await ipc.listNotes();
    let finish!: (result: ListNotesResponse) => void;
    vi.mocked(ipc.listNotes).mockImplementationOnce(
      () => new Promise((resolve) => { finish = resolve; }),
    );
    const pending = app.refreshNotes();
    const picker = root.querySelector<HTMLSelectElement>('select[aria-label="Vault"]')!;
    picker.value = "/B/Work";
    picker.dispatchEvent(new Event("change"));
    submit("create");
    expect(ipc.openNote).not.toHaveBeenCalled();
    await vi.waitFor(() => expect(picker.disabled).toBe(false));
    finish(stale);
    await pending;
    expect(picker.value).toBe("/B/Work");
    submit("create");
    expect(ipc.openNote).toHaveBeenCalledWith({ vaultPath: "/B/Work", target: "docs/Auto Link.md" });
    app.destroy();
  });

  it("hides from the rightmost header button without clearing the query", async () => {
    const { app, root, input, edit, ipc } = await mountPublicSwitcher();
    const button = root.querySelector<HTMLButtonElement>(
      '[data-search-panel-action="hide"]',
    )!;
    expect(button?.getAttribute("aria-label")).toBe("Hide CogNexus Float");
    expect(button.nextElementSibling).toBeNull();
    expect(button.hidden).toBe(false);
    edit("Auto");
    button.focus();
    button.click();
    expect(ipc.hideWindow).toHaveBeenCalledTimes(1);
    expect(input.value).toBe("Auto");
    expect(document.activeElement).toBe(input);
    app.destroy();
  });

  it("mounts only the search panel, highlights fuzzy matches, opens selected note in Obsidian, and hides", async () => {
    const root = document.createElement("div");
    document.body.append(root);
    const { ipc } = createMockIpc();

    const app = mountCnxFloatApp({ root, ipc, platform: "windows" });
    await app.ready;

    const input = root.querySelector<HTMLInputElement>(
      "[data-search-panel-input]",
    )!;
    expect(input).not.toBeNull();
    expect(document.activeElement).toBe(input);

    // Lists all vault notes with primary title + parent folder detail, first candidate pre-selected
    const options = root.querySelectorAll('[role="option"]');
    expect(options.length).toBe(3);
    expect(options[0]?.getAttribute("aria-selected")).toBe("true");
    expect(
      options[0]?.querySelector(".aui-search-panel__option-label")?.textContent,
    ).toBe("Auto Link");
    expect(
      options[0]?.querySelector(".aui-search-panel__option-detail")?.textContent,
    ).toBe("docs");

    // Legitimate fuzzy search highlights matched subsequence characters
    input.value = "atlk";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    const filtered = root.querySelectorAll('[role="option"]');
    expect(filtered.length).toBe(1);
    const marks = Array.from(filtered[0]!.querySelectorAll("mark"))
      .map((el) => el.textContent)
      .join("");
    expect(marks.toLowerCase()).toBe("atlk");

    // Enter opens selected note and hides floating window
    input.dispatchEvent(
      new KeyboardEvent("keydown", { key: "Enter", bubbles: true }),
    );
    await vi.waitFor(() => {
      expect(ipc.openNote).toHaveBeenCalledWith({
        vaultPath: "/vault",
        target: "docs/Auto Link.md",
      });
      expect(ipc.hideWindow).toHaveBeenCalled();
    });

    // Scattered unrelated path noise ("googl") does not block creation flow
    input.value = "googl";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    expect(root.querySelector("[data-search-panel-create]")).not.toBeNull();

    app.destroy();
  });

  it("resets the results scroll position for a new search but keeps it during refresh", async () => {
    const root = document.createElement("div");
    document.body.append(root);
    const { ipc } = createMockIpc();
    const app = mountCnxFloatApp({ root, ipc, platform: "windows" });
    await app.ready;

    const input = root.querySelector<HTMLInputElement>(
      "[data-search-panel-input]",
    )!;
    const results = root.querySelector<HTMLElement>(
      "[data-search-panel-results]",
    )!;
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowUp" }));
    results.scrollTop = 80;
    await app.refreshNotes();
    expect(results.scrollTop).toBe(80);

    input.value = "a";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    expect(results.scrollTop).toBe(0);
    app.destroy();
  });

  it("creates notes on zero-match Enter, supports quick capture, and gates public vault writes", async () => {
    const root = document.createElement("div");
    document.body.append(root);
    const { ipc } = createMockIpc({ visibility: "public" });

    const app = mountCnxFloatApp({ root, ipc, platform: "windows" });
    await app.ready;

    const input = root.querySelector<HTMLInputElement>(
      "[data-search-panel-input]",
    )!;
    input.value = "google";
    input.dispatchEvent(new Event("input", { bubbles: true }));

    // Zero match renders "Press Enter to create"
    const createOption = root.querySelector("[data-search-panel-create]");
    expect(createOption).not.toBeNull();
    expect(createOption?.textContent).toContain("Press Enter to create");

    // Pressing Enter attempts create -> public vault refusal focuses confirmation button
    input.dispatchEvent(
      new KeyboardEvent("keydown", { key: "Enter", bubbles: true }),
    );
    await vi.waitFor(() => {
      const btn = root.querySelector<HTMLButtonElement>(
        ".aui-search-panel__notice-action",
      );
      expect(btn?.textContent).toBe("Create anyway");
      expect(document.activeElement).toBe(btn);
    });

    // Confirmation is for this specific vault, even if the default changes.
    root
      .querySelector<HTMLButtonElement>(".aui-search-panel__notice-action")!
      .click();
    await vi.waitFor(() => {
      expect(ipc.createNote).toHaveBeenLastCalledWith({
        vaultPath: "/vault",
        titleOrPath: "google",
        metadata: { aliases: [], description: null, categories: [] },
        allowPublicWrite: true,
      });
      expect(ipc.hideWindow).toHaveBeenCalled();
    });
    expect(ipc.openNote).not.toHaveBeenCalled();
    expect(input.value).toBe("");
    expect(root.querySelector('[data-item-id="docs/google.md"]')).not.toBeNull();

    // Quick capture via Ctrl+Enter also enforces public vault confirmation
    input.value = "Daily thought";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    input.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "Enter",
        code: "Enter",
        ctrlKey: true,
        bubbles: true,
      }),
    );
    await vi.waitFor(() => {
      expect(
        root.querySelector<HTMLButtonElement>(".aui-search-panel__notice-action")
          ?.textContent,
      ).toBe("Capture anyway");
    });

    root
      .querySelector<HTMLButtonElement>(".aui-search-panel__notice-action")!
      .click();
    await vi.waitFor(() => {
      expect(ipc.appendCapture).toHaveBeenLastCalledWith({
        vaultPath: "/vault",
        text: "Daily thought",
        allowPublicWrite: true,
      });
      expect(
        root.querySelector("[data-search-panel-notice]")?.textContent,
      ).toContain("Captured to Daily/2026/2026-12-20.md");
      expect(document.activeElement).toBe(input);
    });

    app.destroy();
  });

  it.each(["create", "capture"] as const)(
    "invalidates public %s confirmation when the draft changes",
    async (operation) => {
      const { app, ipc, input, edit, submit, action } =
        await mountPublicSwitcher();
      edit("First draft");
      submit(operation);
      await vi.waitFor(() => expect(action()).not.toBeNull());
      const originalButton = action()!;
      input.focus();
      edit("Second draft");
      expect(action()).toBeNull();

      // Even restoring the original text must require fresh confirmation.
      edit("First draft");
      originalButton.click();
      const write =
        operation === "capture" ? ipc.appendCapture : ipc.createNote;
      expect(write).toHaveBeenCalledTimes(1);
      expect(input.value).toBe("First draft");
      app.destroy();
    },
  );

  it.each(["create", "capture"] as const)(
    "ignores a delayed public %s refusal after editing or reopening the switcher",
    async (operation) => {
      const { app, input, edit, submit, action } = await mountPublicSwitcher();
      edit("First draft");
      submit(operation);
      edit("Second draft");
      await new Promise((resolve) => setTimeout(resolve, 0));
      expect(action()).toBeNull();
      expect(document.activeElement).toBe(input);

      submit(operation);
      app.openSettings();
      app.openSwitcher();
      await new Promise((resolve) => setTimeout(resolve, 0));
      expect(action()).toBeNull();
      app.destroy();
    },
  );

  it.each(["create", "capture"] as const)(
    "keeps the next draft visible when a confirmed %s finishes",
    async (operation) => {
      const { app, ipc, input, edit, submit, action } =
        await mountPublicSwitcher();
      edit("First draft");
      submit(operation);
      await vi.waitFor(() => expect(action()).not.toBeNull());
      action()!.click();
      input.focus();
      edit("Next draft");
      await new Promise((resolve) => setTimeout(resolve, 0));

      expect(input.value).toBe("Next draft");
      expect(ipc.hideWindow).not.toHaveBeenCalled();
      expect(ipc.openNote).not.toHaveBeenCalled();
      app.destroy();
    },
  );

  it.each(["dismiss", "reopen"])(
    "keeps the draft but discards the public write prompt on window %s",
    async (event) => {
      const { app, input, edit, submit, action, emitWindowShown } =
        await mountPublicSwitcher();
      edit("Daily thought");
      submit("capture");
      await vi.waitFor(() => expect(action()).not.toBeNull());
      if (event === "dismiss") {
        action()!.dispatchEvent(
          new KeyboardEvent("keydown", { key: "Escape", bubbles: true }),
        );
      } else {
        emitWindowShown();
      }
      expect(action()).toBeNull();
      expect(input.value).toBe("Daily thought");
      app.destroy();
    },
  );

  it("leaves focus on another control chosen while confirming capture", async () => {
    const { app, root, edit, submit, action } = await mountPublicSwitcher();
    edit("Daily thought");
    submit("capture");
    await vi.waitFor(() => expect(action()).not.toBeNull());
    action()!.click();
    const settings = root.querySelector<HTMLButtonElement>(
      "[data-cnx-open-settings]",
    )!;
    settings.focus();
    await vi.waitFor(() => {
      expect(
        root.querySelector("[data-search-panel-notice]")?.textContent,
      ).toContain("Captured to");
    });
    expect(document.activeElement).toBe(settings);
    app.destroy();
  });

  it("reuses unchanged note rows and avoids rediscovering vaults on every reload", async () => {
    const { app, ipc, root } = await mountPublicSwitcher();
    const initial = await vi.mocked(ipc.listNotes).mock.results[0]!.value;
    const unchanged = { ...initial, unchanged: true, notes: [], categories: [] };
    vi.mocked(ipc.listNotes).mockResolvedValueOnce(unchanged);
    await app.refreshNotes(false);
    expect(ipc.listNotes).toHaveBeenLastCalledWith({ sync: false, known: initial.meta });
    expect(ipc.listVaults).toHaveBeenCalledTimes(1);
    expect(root.textContent).toContain("Architecture");
    app.destroy();
  });

  it("drops a public write confirmation when auto-detection switches vaults", async () => {
    const { app, ipc, input, edit, submit, action, root } =
      await mountPublicSwitcher();
    edit("Private thought");
    submit("capture");
    await vi.waitFor(() => expect(action()).not.toBeNull());
    const button = action()!;

    const next = await ipc.listNotes();
    vi.mocked(ipc.listNotes).mockResolvedValueOnce({
      ...next,
      meta: { ...next.meta, vault_id: "vault-2" },
      vault: { ...next.vault, vault_root: "/other", vault_id: "vault-2", vault_name: "Other" },
    });
    await app.refreshNotes();
    expect(root.querySelector(".cnx-vault-picker span")?.textContent).toBe("Other");
    expect(action()).toBeNull();
    button.click();
    expect(ipc.appendCapture).toHaveBeenCalledTimes(1);
    expect(input.value).toBe("Private thought");
    app.destroy();
  });

  it("opens settings via shortcut or tray event, records custom shortcuts, updates hints, and refocuses search on global reopen", async () => {
    const root = document.createElement("div");
    document.body.append(root);
    const { ipc, emitWindowShown, emitOpenSettings } = createMockIpc();

    const app = mountCnxFloatApp({
      root,
      ipc,
      platform: "windows",
      refreshCooldownMs: 0,
    });
    await app.ready;

    // Press Ctrl+, inside search input -> switches to Settings panel
    const input = root.querySelector<HTMLInputElement>(
      "[data-search-panel-input]",
    )!;
    input.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: ",",
        code: "Comma",
        ctrlKey: true,
        bubbles: true,
      }),
    );

    expect(root.querySelector("[data-shortcut-settings]")).not.toBeNull();
    expect(root.querySelector("[data-shortcut-settings-search]")).toBeNull();
    expect(root.querySelector("[data-cnx-vault-input]")).toBeNull();
    expect(root.textContent).not.toContain("Vault path");
    const pinToggle = root.querySelector<HTMLButtonElement>("[data-cnx-pin-toggle]")!;
    expect(pinToggle).not.toBeNull();
    expect(pinToggle.getAttribute("aria-label")).toBe("Always on top");

    // open_settings cannot be cleared in UI (no self-lockout)
    root
      .querySelector<HTMLButtonElement>(
        '[data-shortcut-row-trigger="open_settings"]',
      )!
      .click();
    expect(root.querySelector('[data-shortcut-action="clear"]')).toBeNull();
    root
      .querySelector<HTMLButtonElement>(
        '[data-shortcut-recorder="open_settings"]',
      )!
      .dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));

    // Rebind quick_capture to Alt+Enter
    root
      .querySelector<HTMLButtonElement>(
        '[data-shortcut-row-trigger="quick_capture"]',
      )!
      .click();
    const recorder = root.querySelector<HTMLButtonElement>(
      '[data-shortcut-recorder="quick_capture"]',
    )!;
    recorder.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "Enter",
        code: "Enter",
        altKey: true,
        bubbles: true,
      }),
    );
    await vi.waitFor(() => {
      expect(ipc.updateShortcuts).toHaveBeenCalledWith({
        toggle_window: "Alt+Space",
        create_note: "Shift+Enter",
        quick_capture: "Alt+Enter",
        open_settings: "Ctrl+,",
      });
    });

    // Global reopen event switches back from Settings to Search Panel and focuses search input!
    emitWindowShown();
    const reopenedInput = root.querySelector<HTMLInputElement>(
      "[data-search-panel-input]",
    )!;
    expect(reopenedInput).not.toBeNull();
    expect(document.activeElement).toBe(reopenedInput);
    // Footer hint immediately reflects the customized Alt ↵ capture binding!
    expect(
      root.querySelector("[data-search-panel-footer]")?.textContent,
    ).toContain("Alt ↵");

    // Tray "Settings…" event opens Settings panel directly
    emitOpenSettings();
    expect(root.querySelector("[data-shortcut-settings]")).not.toBeNull();

    // Toggle always-on-top persists via IPC
    const pinBtn = root.querySelector<HTMLButtonElement>(
      "[data-cnx-pin-toggle]",
    )!;
    expect(pinBtn.getAttribute("aria-pressed")).toBe("true");
    pinBtn.click();
    await vi.waitFor(() => {
      expect(ipc.setAlwaysOnTop).toHaveBeenCalledWith(false);
      expect(pinBtn.getAttribute("aria-pressed")).toBe("false");
    });

    // Reset all restores defaults
    root
      .querySelector<HTMLButtonElement>("[data-shortcut-settings-reset-all]")!
      .click();
    await vi.waitFor(() => {
      expect(ipc.resetShortcuts).toHaveBeenCalledTimes(1);
      expect(
        root.querySelector<HTMLButtonElement>("[data-shortcut-settings-close]")
          ?.disabled,
      ).toBe(false);
      expect(
        root.querySelector<HTMLElement>("[data-shortcut-settings-modified]")
          ?.hidden,
      ).toBe(true);
    });

    // Closing settings returns to switcher and focuses search input
    root
      .querySelector<HTMLButtonElement>("[data-shortcut-settings-close]")!
      .click();
    const backInput = root.querySelector<HTMLInputElement>(
      "[data-search-panel-input]",
    )!;
    expect(document.activeElement).toBe(backInput);

    // Escape in switcher hides floating window
    backInput.dispatchEvent(
      new KeyboardEvent("keydown", { key: "Escape", bubbles: true }),
    );
    expect(ipc.hideWindow).toHaveBeenCalled();

    app.destroy();
  });

  it("uses a custom create shortcut without opening Obsidian even when a result matches", async () => {
    const root = document.createElement("div");
    document.body.append(root);
    const { ipc } = createMockIpc();
    const app = mountCnxFloatApp({ root, ipc, platform: "windows" });
    await app.ready;
    app.openSettings();

    const ctrlN = { key: "n", code: "KeyN", ctrlKey: true, bubbles: true };
    root
      .querySelector<HTMLButtonElement>(
        '[data-shortcut-row-trigger="create_note"]',
      )!
      .click();
    root
      .querySelector<HTMLButtonElement>(
        '[data-shortcut-recorder="create_note"]',
      )!
      .dispatchEvent(new KeyboardEvent("keydown", ctrlN));
    await vi.waitFor(() => {
      expect(ipc.updateShortcuts).toHaveBeenCalledWith({
        ...DEFAULT_FLOAT_SHORTCUTS,
        create_note: "Ctrl+N",
      });
    });

    app.openSwitcher();
    const input = root.querySelector<HTMLInputElement>(
      "[data-search-panel-input]",
    )!;
    input.value = "Auto";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    input.dispatchEvent(new KeyboardEvent("keydown", ctrlN));
    expect(ipc.createNote).toHaveBeenCalledWith({
      vaultPath: "/vault",
      titleOrPath: "Auto",
      metadata: { aliases: [], description: null, categories: [] },
      allowPublicWrite: false,
    });
    await vi.waitFor(() => expect(ipc.hideWindow).toHaveBeenCalledOnce());
    expect(ipc.openNote).not.toHaveBeenCalled();
    expect(input.value).toBe("");
    expect(root.querySelector('[data-item-id="docs/Auto.md"]')).not.toBeNull();
    app.destroy();
  });

  it("shows a failed note reload after syncing in Settings and recovers on the next refresh", async () => {
    const root = document.createElement("div");
    document.body.append(root);
    const { ipc } = createMockIpc();
    const app = mountCnxFloatApp({ root, ipc, platform: "windows" });
    await app.ready;
    expect(root.querySelector('[data-search-panel-action="refresh"]')).toBeNull();
    expect(root.querySelector('[data-search-panel-action="settings"]')).toBeNull();

    root.querySelector<HTMLButtonElement>("[data-cnx-open-settings]")!.click();
    const refresh = root.querySelector<HTMLButtonElement>(
      "[data-cnx-refresh-index]",
    )!;
    const feedback = root.querySelector<HTMLElement>(
      "[data-shortcut-settings-feedback]",
    )!;
    vi.mocked(ipc.listNotes).mockRejectedValueOnce({
      code: "load_failed",
      message: "Could not read the note list.",
    });

    refresh.click();
    await vi.waitFor(() => expect(feedback.dataset["tone"]).toBe("error"));
    expect(feedback.textContent).toBe("Could not read the note list.");
    refresh.click();
    await vi.waitFor(() =>
      expect(feedback.textContent).toBe("Vault index is up to date."),
    );
    app.destroy();
  });

  it("clears the syncing feedback in Settings without claiming success for a superseded reload", async () => {
    const root = document.createElement("div");
    document.body.append(root);
    const { ipc } = createMockIpc();
    const app = mountCnxFloatApp({ root, ipc, platform: "windows" });
    await app.ready;

    root.querySelector<HTMLButtonElement>("[data-cnx-open-settings]")!.click();
    const stale = await ipc.listNotes();
    let finishReload!: () => void;
    vi.mocked(ipc.listNotes).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finishReload = () => resolve(stale);
        }),
    );
    root.querySelector<HTMLButtonElement>("[data-cnx-refresh-index]")!.click();
    await vi.waitFor(() => expect(finishReload).toBeDefined());
    await app.refreshNotes();
    finishReload();
    await vi.waitFor(() => {
      expect(
        root.querySelector<HTMLElement>("[data-shortcut-settings-feedback]")
          ?.hidden,
      ).toBe(true);
    });
    app.destroy();
  });

  it("supports bottom-left Settings, Settings index refresh, rebound create_note, re-entrancy guards, and drops stale listNotes", async () => {
    const root = document.createElement("div");
    document.body.append(root);
    const { ipc } = createMockIpc({
      initialShortcuts: { create_note: null },
    });

    // Gate first appendCapture to verify double Ctrl+Enter cannot duplicate captures
    let resolveCapture!: () => void;
    (ipc.appendCapture as ReturnType<typeof vi.fn>).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveCapture = () =>
            resolve({
              vault: sampleVault("private"),
              target_rel_path: "Daily/2026/2026-12-20.md",
              bytes_appended: 10,
            });
        }),
    );

    const app = mountCnxFloatApp({
      root,
      ipc,
      platform: "windows",
      refreshCooldownMs: 0,
    });
    await app.ready;

    // Footer bottom-left settings button sits on the footer bar and does not start window drag
    const footer = root.querySelector<HTMLElement>("[data-search-panel-footer]")!;
    const footerSettingsBtn = footer.querySelector<HTMLButtonElement>(
      '[data-search-panel-slot="footer-leading"] [data-cnx-open-settings]',
    )!;
    expect(footerSettingsBtn).not.toBeNull();
    footerSettingsBtn.dispatchEvent(
      new PointerEvent("pointerdown", { button: 0, bubbles: true }),
    );
    expect(ipc.startDragging).not.toHaveBeenCalled();

    // Open settings and run vault index refresh from Settings panel
    footerSettingsBtn.click();
    const refreshBtn = root.querySelector<HTMLButtonElement>(
      "[data-cnx-refresh-index]",
    )!;
    expect(refreshBtn).not.toBeNull();
    refreshBtn.click();
    await vi.waitFor(() => {
      expect(ipc.syncVault).toHaveBeenCalledTimes(1);
      expect(
        root.querySelector("[data-shortcut-settings-feedback]")?.textContent,
      ).toContain("Vault index is up to date.");
    });

    // Return to quick switcher
    root
      .querySelector<HTMLButtonElement>("[data-shortcut-settings-close]")!
      .click();

    // Clearing create_note disables hardcoded Shift+Enter creation
    const input = root.querySelector<HTMLInputElement>(
      "[data-search-panel-input]",
    )!;
    input.value = "Auto";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    input.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "Enter",
        shiftKey: true,
        bubbles: true,
      }),
    );
    expect(ipc.createNote).not.toHaveBeenCalled();

    // Generic window focus does NOT select/clobber user caret mid-edit
    input.setSelectionRange(2, 2);
    window.dispatchEvent(new Event("focus"));
    expect(input.selectionStart).toBe(2);
    expect(input.selectionEnd).toBe(2);

    // Rapid double Ctrl+Enter triggers only a single appendCapture
    input.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "Enter",
        code: "Enter",
        ctrlKey: true,
        bubbles: true,
      }),
    );
    input.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "Enter",
        code: "Enter",
        ctrlKey: true,
        bubbles: true,
      }),
    );
    expect(ipc.appendCapture).toHaveBeenCalledTimes(1);
    resolveCapture();
    await vi.waitFor(() => {
      expect(
        root.querySelector("[data-search-panel-notice]")?.textContent,
      ).toContain("Captured to Daily/2026/2026-12-20.md");
    });

    // Out-of-order listNotes response is ignored (requestSeq guard)
    let resolveSlow!: (res: ListNotesResponse) => void;
    let resolveFast!: (res: ListNotesResponse) => void;
    (ipc.listNotes as ReturnType<typeof vi.fn>)
      .mockImplementationOnce(
        () =>
          new Promise<ListNotesResponse>((resolve) => {
            resolveSlow = resolve;
          }),
      )
      .mockImplementationOnce(
        () =>
          new Promise<ListNotesResponse>((resolve) => {
            resolveFast = resolve;
          }),
      );

    const slowPromise = app.refreshNotes(true);
    const fastPromise = app.refreshNotes(false);
    resolveFast({
      unchanged: false,
      categories: [],
      meta: {
        host_os: "windows",
        vault_id: "vault-2",
        index_generation: 2,
        committed_at_ms: 2000,
      },
      vault: sampleVault("private"),
      notes: [
        {
          id: "docs/Fresh.md",
          display_path: "docs/Fresh",
          title: "Fresh",
          aliases: [],
          inbound_degree: 0,
          file_blake3: "note-hash", mtime_ns: 999,
        },
      ],
    });
    await fastPromise;
    resolveSlow({
      unchanged: false,
      categories: [],
      meta: {
        host_os: "windows",
        vault_id: "vault-1",
        index_generation: 1,
        committed_at_ms: 1000,
      },
      vault: sampleVault("private"),
      notes: sampleNotes(),
    });
    await slowPromise;
    expect(root.querySelectorAll('[role="option"]')).toHaveLength(1);
    expect(root.querySelector('[role="option"]')?.textContent).toContain("Fresh");

    // Clickable bottom-left footer settings button opens Settings view
    root
      .querySelector<HTMLButtonElement>("[data-cnx-open-settings]")!
      .click();
    expect(root.querySelector("[data-shortcut-settings]")).not.toBeNull();

    app.destroy();
  });

  it("supports browser-style online search selector, launches browser only on query button click, and manages %s sources in Settings", async () => {
    const root = document.createElement("div");
    document.body.append(root);
    const { ipc } = createMockIpc();
    const app = mountCnxFloatApp({ root, ipc, platform: "windows" });
    await app.ready;

    const webGroup = root.querySelector<HTMLElement>(
      '[data-search-panel-slot="after-input"] [data-cnx-web-search]',
    )!;
    expect(webGroup).not.toBeNull();
    const select = webGroup.querySelector<HTMLSelectElement>(
      "[data-cnx-web-search-select]",
    )!;
    const submitBtn = webGroup.querySelector<HTMLButtonElement>(
      "[data-cnx-web-search-submit]",
    )!;

    // Built-in Google and English Wikipedia are available by default
    expect(Array.from(select.options, (o) => [o.value, o.textContent])).toEqual([
      ["google", "Google"],
      ["wikipedia", "Wikipedia"],
    ]);

    // Clicking query button with empty search box focuses search input without launching browser
    submitBtn.click();
    expect(ipc.openWebSearch).not.toHaveBeenCalled();
    const input = root.querySelector<HTMLInputElement>(
      "[data-search-panel-input]",
    )!;
    expect(document.activeElement).toBe(input);

    // Typing a query and changing the dropdown source MUST NOT launch the browser
    input.value = "Cognitive load";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    select.value = "wikipedia";
    select.dispatchEvent(new Event("change", { bubbles: true }));
    await vi.waitFor(() =>
      expect(ipc.selectWebSearch).toHaveBeenCalledWith("wikipedia"),
    );
    expect(ipc.openWebSearch).not.toHaveBeenCalled();
    expect(submitBtn.getAttribute("aria-label")).toBe(
      "Search online with Wikipedia",
    );

    // Only clicking the query button launches the local browser, preserving the typed query
    submitBtn.click();
    await vi.waitFor(() =>
      expect(ipc.openWebSearch).toHaveBeenCalledWith({
        sourceId: "wikipedia",
        query: "Cognitive load",
      }),
    );
    expect(input.value).toBe("Cognitive load");

    // Configure a custom %s source in Settings with validation
    root.querySelector<HTMLButtonElement>("[data-cnx-open-settings]")!.click();
    expect(
      root.querySelectorAll(".cnx-web-sources__item [data-cnx-remove-web-source]"),
    ).toHaveLength(0);

    root.querySelector<HTMLButtonElement>("[data-cnx-add-web-source]")!.click();
    const form = root.querySelector<HTMLFormElement>(
      "[data-cnx-web-source-form]",
    )!;
    expect(form.hidden).toBe(false);
    const nameInput = form.querySelector<HTMLInputElement>(
      "[data-cnx-web-source-name]",
    )!;
    const urlInput = form.querySelector<HTMLInputElement>(
      "[data-cnx-web-source-url]",
    )!;

    nameInput.value = "MDN";
    urlInput.value = "https://developer.mozilla.org/en-US/search";
    form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    expect(ipc.updateWebSearchSources).not.toHaveBeenCalled();
    expect(urlInput.getAttribute("aria-invalid")).toBe("true");
    expect(
      form.querySelector<HTMLElement>("[data-cnx-web-source-error]")?.textContent,
    ).toContain("%s");

    urlInput.value = "https://developer.mozilla.org/en-US/search?q=%s";
    urlInput.dispatchEvent(new Event("input", { bubbles: true }));
    expect(urlInput.getAttribute("aria-invalid")).toBe("false");

    form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await vi.waitFor(() => {
      expect(ipc.updateWebSearchSources).toHaveBeenCalledTimes(1);
      expect(form.hidden).toBe(true);
    });
    expect(
      root.querySelector('.cnx-web-sources__item[data-source-id="mdn"]'),
    ).not.toBeNull();

    // Returning to quick switcher selects the newly added MDN source and searches it on button click
    root
      .querySelector<HTMLButtonElement>("[data-shortcut-settings-close]")!
      .click();
    const updatedSelect = root.querySelector<HTMLSelectElement>(
      "[data-cnx-web-search-select]",
    )!;
    expect(updatedSelect.value).toBe("mdn");
    root
      .querySelector<HTMLButtonElement>("[data-cnx-web-search-submit]")!
      .click();
    await vi.waitFor(() =>
      expect(ipc.openWebSearch).toHaveBeenLastCalledWith({
        sourceId: "mdn",
        query: "Cognitive load",
      }),
    );

    app.destroy();
  });

  it("caps large folder menus, supports keyboard Alt+P preview, and validates URL hosts strictly", async () => {
    expect(validateWebSearchTemplate("https://example.com:abc/search?q=%s")).not.toBeNull();
    expect(validateWebSearchTemplate("https://bad..host/search?q=%s")).not.toBeNull();
    expect(validateWebSearchTemplate("https://example.com:8080/search?q=%s")).toBeNull();

    const deduped = normalizeWebSearchState([
      { id: "docs", name: "Docs A", url_template: "https://a.example/q=%s", builtin: false },
      { id: "docs", name: "Docs B", url_template: "https://b.example/q=%s", builtin: false },
    ]);
    expect(deduped.sources.map((s) => s.id)).toEqual(["google", "wikipedia", "docs", "docs-2"]);

    const { app, root, input, ipc } = await mountPublicSwitcher();
    const manyFolders = Array.from({ length: 220 }, (_, i) => `docs/topic-${i}`);
    vi.mocked(ipc.listNoteFolders).mockResolvedValueOnce(manyFolders);

    root.querySelector<HTMLButtonElement>('button[aria-label="New note folder"]')!.click();
    await vi.waitFor(() =>
      expect(root.querySelectorAll(".cnx-folder-menu [role=option]")).toHaveLength(150),
    );
    expect(root.querySelector(".cnx-folder-menu [role=status]")?.textContent).toContain(
      "Showing 150 of 220 folders",
    );
    const folderFilter = root.querySelector<HTMLInputElement>('input[aria-label="Search folders"]')!;
    folderFilter.dispatchEvent(
      new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
    );

    // Keyboard Alt+P opens preview for the active row, and Escape dismisses preview without hiding Float
    input.dispatchEvent(
      new KeyboardEvent("keydown", { key: "p", altKey: true, bubbles: true, cancelable: true }),
    );
    await vi.waitFor(() => expect(root.querySelector(".cnx-note-preview")).not.toBeNull());
    input.dispatchEvent(
      new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
    );
    expect(root.querySelector(".cnx-note-preview")).toBeNull();
    expect(ipc.hideWindow).not.toHaveBeenCalled();

    app.destroy();
  });
});
