import type { SearchPanelItem } from "./vendor/pretty-aui/core/search-panel.js";
import {
  detectShortcutPlatform,
  formatShortcutHint,
  matchesShortcutEvent,
  type ShortcutCommandSpec,
  type ShortcutPlatform,
} from "./vendor/pretty-aui/core/shortcuts.js";
import {
  mountSearchPanel,
  type MountedSearchPanel,
  type SearchPanelNotice,
  type SearchPanelShortcutHint,
} from "./ui/search-panel.js";
import {
  createShortcutSettingRow,
  mountShortcutSettings,
  type MountedShortcutSettings,
  type ShortcutSettingsChange,
  type ShortcutSettingsSaveResult,
} from "./ui/shortcut-settings.js";
import { createIcon } from "./ui/icons.js";
import type { CnxFloatIpc, UnlistenFn } from "./ipc.js";
import { createFolderPicker } from "./folder-picker.js";
import { createNoteFields } from "./note-fields.js";
import { mountNoteActions } from "./note-actions.js";
import { mountNotePreview } from "./note-preview.js";
import { mountVaultPicker } from "./vault-picker.js";
import {
  mountWebSearchControl,
  mountWebSearchSettings,
  normalizeWebSearchState,
  type MountedWebSearchControl,
} from "./web-search.js";
import {
  DEFAULT_FLOAT_SHORTCUTS,
  DEFAULT_WEB_SEARCH_SELECTED_ID,
  DEFAULT_WEB_SEARCH_SOURCES,
  type FloatShortcutBindings,
  type FloatShortcutId,
  type IpcErrorPayload,
  type NoteChange,
  type SnapshotMeta,
  type SwitcherNoteItem,
  type VaultListItem,
  type VaultSummary,
  type WebSearchSource,
} from "./types.js";

export interface MountCnxFloatOptions {
  readonly root: HTMLElement;
  readonly ipc: CnxFloatIpc;
  readonly platform?: ShortcutPlatform;
  readonly refreshCooldownMs?: number;
}

export interface CnxFloatAppHandle {
  readonly ready: Promise<void>;
  refreshNotes(forceSync?: boolean): Promise<void>;
  openSettings(): void;
  openSwitcher(selectQuery?: boolean): void;
  destroy(): void;
}

interface FloatNotice extends SearchPanelNotice {
  readonly kind?: "draft" | "load-error";
}

export function extractIpcError(err: unknown): IpcErrorPayload {
  if (typeof err === "object" && err !== null) {
    const rec = err as Record<string, unknown>;
    if (typeof rec["code"] === "string" && typeof rec["message"] === "string") {
      return { code: rec["code"], message: rec["message"] };
    }
  }
  if (err instanceof Error) {
    return { code: "error", message: err.message };
  }
  return { code: "error", message: String(err) };
}

export function formatIpcError(err: unknown): string {
  const payload = extractIpcError(err);
  return payload.message;
}

function mergeShortcuts(
  raw?: FloatShortcutBindings,
): Record<FloatShortcutId, string | null> {
  const read = (id: FloatShortcutId): string | null => {
    if (raw && Object.prototype.hasOwnProperty.call(raw, id)) {
      return raw[id] ?? null;
    }
    return DEFAULT_FLOAT_SHORTCUTS[id];
  };
  return {
    toggle_window: read("toggle_window"),
    create_note: read("create_note"),
    quick_capture: read("quick_capture"),
    open_settings: read("open_settings"),
  };
}

function splitParentFolder(displayPath: string): string | undefined {
  const slashIdx = Math.max(
    displayPath.lastIndexOf("/"),
    displayPath.lastIndexOf("\\"),
  );
  if (slashIdx <= 0) return undefined;
  return displayPath.slice(0, slashIdx);
}

function toSearchPanelItems(
  notes: readonly SwitcherNoteItem[],
): SearchPanelItem[] {
  return notes.map((note) => {
    const folder = splitParentFolder(note.display_path);
    return {
      id: note.id,
      label: note.title,
      ...(folder ? { detail: folder, keywords: [note.display_path] } : {}),
      aliases: note.aliases,
      meta: note,
    };
  });
}

function buildShortcutCommands(
  bindings: Readonly<Record<FloatShortcutId, string | null>>,
): ShortcutCommandSpec[] {
  return [
    {
      id: "toggle_window",
      label: "Toggle floating window",
      group: "global",
      description: "Show or hide CogNexus Float anywhere and focus search",
      aliases: ["global", "show", "hide", "hotkey", "open"],
      binding: bindings.toggle_window,
      defaultBinding: DEFAULT_FLOAT_SHORTCUTS.toggle_window,
      requireModifier: true,
    },
    {
      id: "create_note",
      label: "Create note",
      group: "switcher",
      description: "Create a new note from the current query and open it",
      aliases: ["new", "note", "file"],
      binding: bindings.create_note,
      defaultBinding: DEFAULT_FLOAT_SHORTCUTS.create_note,
      requireModifier: true,
    },
    {
      id: "quick_capture",
      label: "Quick capture to daily note",
      group: "switcher",
      description: "Append the search text directly to today's daily note",
      aliases: ["capture", "daily", "append", "inbox"],
      binding: bindings.quick_capture,
      defaultBinding: DEFAULT_FLOAT_SHORTCUTS.quick_capture,
      requireModifier: true,
    },
    {
      id: "open_settings",
      label: "Open settings",
      group: "switcher",
      description: "Configure pinning and keyboard shortcuts",
      aliases: ["preferences", "shortcuts", "config"],
      binding: bindings.open_settings,
      defaultBinding: DEFAULT_FLOAT_SHORTCUTS.open_settings,
      allowClear: false,
      requireModifier: true,
    },
  ];
}

function buildFooterHints(
  bindings: Readonly<Record<FloatShortcutId, string | null>>,
  platform: ShortcutPlatform,
): SearchPanelShortcutHint[] {
  const hints: SearchPanelShortcutHint[] = [
    { keys: "↵", label: "to open" },
  ];
  const createHint = formatShortcutHint(bindings.create_note, platform);
  if (createHint) {
    hints.push({ keys: createHint, label: "to create" });
  }
  const captureHint = formatShortcutHint(bindings.quick_capture, platform);
  if (captureHint) {
    hints.push({ keys: captureHint, label: "to capture" });
  }
  const settingsHint = formatShortcutHint(bindings.open_settings, platform);
  if (settingsHint) {
    hints.push({ keys: settingsHint, label: "settings" });
  }
  return hints;
}

export function mountCnxFloatApp(
  options: MountCnxFloatOptions,
): CnxFloatAppHandle {
  const { root, ipc } = options;
  const doc = root.ownerDocument;
  const win = doc.defaultView ?? window;
  const platform = options.platform ?? detectShortcutPlatform(win.navigator);
  const refreshCooldownMs = options.refreshCooldownMs ?? 1500;

  let destroyed = false;
  let activeView: "switcher" | "settings" = "switcher";
  let vaultSummary: VaultSummary | null = null;
  let vaultChoices: readonly VaultListItem[] = [];
  let vaultPicker: ReturnType<typeof mountVaultPicker> | null = null;
  let webSearchControl: MountedWebSearchControl | null = null;
  let preview: ReturnType<typeof mountNotePreview> | null = null;
  let noteActions: ReturnType<typeof mountNoteActions> | null = null;
  let pinned = true;
  let shortcuts = mergeShortcuts();
  let webSearchSources: WebSearchSource[] = [...DEFAULT_WEB_SEARCH_SOURCES];
  let webSearchSelectedId = DEFAULT_WEB_SEARCH_SELECTED_ID;
  let items: SearchPanelItem[] = [];
  let savedQuery = "";
  let draftRevision = 0;
  let lastRefreshAt = 0;
  let loadNotesSeq = 0;
  let knownSnapshot: SnapshotMeta | undefined;
  let discoverySeq = 0;
  let lastDiscoveryAt = -Infinity;
  let actionInFlight = false;
  let refreshInFlight = false;
  let lastReportedHeight = -1;
  let noticeTimer: ReturnType<typeof setTimeout> | null = null;
  let currentNotice: FloatNotice | null = null;

  let searchPanel: MountedSearchPanel | null = null;
  let settingsPanel: MountedShortcutSettings | null = null;
  const unlisteners: UnlistenFn[] = [];

  const clearNoticeTimer = (): void => {
    if (noticeTimer !== null) {
      clearTimeout(noticeTimer);
      noticeTimer = null;
    }
  };

  const setNotice = (notice: FloatNotice | null): void => {
    clearNoticeTimer();
    currentNotice = notice;
    searchPanel?.setNotice(notice);
  };

  const invalidateDraftActions = (): void => {
    noteActions?.close();
    draftRevision++;
    if (currentNotice?.kind === "draft") setNotice(null);
  };

  const syncWebSearchControl = (): void => {
    const queryText = searchPanel ? searchPanel.getQuery() : savedQuery;
    webSearchControl?.update(
      webSearchSources,
      webSearchSelectedId,
      queryText.trim().length > 0,
      actionInFlight,
    );
  };

  const setActionInFlight = (busy: boolean): void => {
    actionInFlight = busy;
    if (vaultPicker) vaultPicker.select.disabled = busy;
    folderPicker.update(vaultSummary, busy);
    syncWebSearchControl();
    if (busy) preview?.close();
  };

  const updatePicker = (): void => {
    vaultPicker?.update(vaultChoices, vaultSummary);
  };

  // Notes and writes belong to the displayed snapshot even if the global default changes.
  const displayedVaultPath = (): string | null => vaultSummary?.vault_root ?? null;

  const setVaultSummary = (next: VaultSummary): void => {
    if (
      vaultSummary &&
      (vaultSummary.vault_id !== next.vault_id ||
        vaultSummary.vault_root !== next.vault_root ||
        vaultSummary.visibility !== next.visibility ||
        vaultSummary.default_note_folder !== next.default_note_folder)
    ) {
      invalidateDraftActions();
      if (vaultSummary.vault_id !== next.vault_id || vaultSummary.vault_root !== next.vault_root) {
        knownSnapshot = undefined;
        noteFields.setCandidates([], []);
      }
    }
    vaultSummary = next;
    folderPicker.update(next, actionInFlight);
    updatePicker();
  };

  const confirmPublicWrite = (
    description: string,
    actionLabel: string,
    confirm: (vaultRoot: string) => void,
  ): void => {
    const vault = vaultSummary;
    if (vault?.visibility !== "public") {
      setNotice({
        text: "Refresh the vault before confirming a public write.",
        tone: "error",
      });
      return;
    }
    const prompt: FloatNotice = {
      kind: "draft",
      text: `Public vault '${vault.vault_name}' requires confirmation before ${description}.`,
      tone: "error",
      actionLabel,
      focusAction: true,
      onAction() {
        if (currentNotice === prompt) confirm(vault.vault_root);
      },
    };
    setNotice(prompt);
  };

  const reportWindowHeight = (height: number): void => {
    if (destroyed || !Number.isFinite(height)) return;
    const rounded = Math.ceil(height);
    if (rounded === lastReportedHeight) return;
    lastReportedHeight = rounded;
    void ipc.setWindowHeight(rounded).catch(() => {});
  };

  const showTransientNotice = (
    text: string,
    tone: "info" | "error" = "info",
    durationMs = 2600,
  ): void => {
    setNotice({ text, tone });
    if (durationMs > 0) {
      noticeTimer = setTimeout(() => {
        noticeTimer = null;
        setNotice(null);
      }, durationMs);
    }
  };

  const focusSwitcherInput = (selectAll = false): void => {
    if (destroyed || activeView !== "switcher" || !searchPanel) return;
    searchPanel.focusInput(selectAll);
  };

  const clearSwitcherQuery = (): void => {
    noteFields.clear();
    if (searchPanel) searchPanel.setQuery("", { emit: true });
    else savedQuery = "";
  };

  // Registry discovery can touch remote paths. Keep it independent of note
  // reloads, including when a write finishes while discovery is in flight.
  const discoverVaults = (force = false): void => {
    if (!force && Date.now() - lastDiscoveryAt < 30_000) return;
    lastDiscoveryAt = Date.now();
    const seq = ++discoverySeq;
    void ipc.listVaults().then((choices) => {
      if (destroyed || seq !== discoverySeq) return;
      vaultChoices = choices;
      updatePicker();
    }).catch(() => {
      if (seq === discoverySeq) lastDiscoveryAt = -Infinity;
    });
  };

  const loadNotes = async (
    forceSync = false,
  ): Promise<"applied" | "failed" | "superseded"> => {
    if (destroyed) return "superseded";
    const seq = ++loadNotesSeq;
    lastRefreshAt = Date.now();
    try {
      const response = await ipc.listNotes({ sync: forceSync, known: knownSnapshot });
      if (destroyed || seq !== loadNotesSeq) return "superseded";
      setVaultSummary(response.vault);
      if (!response.unchanged) {
        preview?.close();
        noteActions?.close();
        noteFields.setCandidates(response.categories, response.notes);
        items = toSearchPanelItems(response.notes);
        searchPanel?.setItems(items);
        knownSnapshot = response.meta;
      }
      if (currentNotice?.kind === "load-error") {
        setNotice(null);
      }
      return "applied";
    } catch (err) {
      if (destroyed || seq !== loadNotesSeq) return "superseded";
      const msg = formatIpcError(err);
      if (activeView === "switcher") {
        setNotice({ text: msg, tone: "error", kind: "load-error" });
      } else {
        settingsPanel?.setMessage(msg, "error");
      }
      return "failed";
    }
  };

  const switchVault = async (candidate: string): Promise<void> => {
    if (destroyed || actionInFlight) return;
    setActionInFlight(true);
    ++loadNotesSeq;
    invalidateDraftActions();
    const switching: FloatNotice = { text: "Switching vault…", tone: "info" };
    setNotice(switching);
    try {
      const summary = await ipc.setActiveVault(candidate);
      if (destroyed) return;
      setVaultSummary(summary);
      knownSnapshot = undefined;
      discoverVaults(true);
      // Never offer rows from the previous vault while reindexing the new one.
      items = [];
      searchPanel?.setItems(items);
      await loadNotes(true);
    } catch (err) {
      if (destroyed) return;
      updatePicker();
      const message = formatIpcError(err);
      if (settingsPanel) settingsPanel.setMessage(message, "error");
      else setNotice({ text: message, tone: "error" });
    } finally {
      if (currentNotice === switching) setNotice(null);
      setActionInFlight(false);
      focusSwitcherInput();
    }
  };

  const refreshVaultIndex = async (
    onBusyChange?: (busy: boolean) => void,
  ): Promise<void> => {
    if (destroyed || refreshInFlight || actionInFlight) return;
    refreshInFlight = true;
    onBusyChange?.(true);
    discoverVaults(true);
    const startedInSettings = activeView === "settings";
    let settingsSettled = false;
    const syncing: FloatNotice = { text: "Syncing vault index…", tone: "info" };
    if (startedInSettings) {
      settingsPanel?.setMessage(syncing.text, "info");
    } else {
      setNotice(syncing);
    }
    try {
      const syncRes = await ipc.syncVault({ vaultPath: displayedVaultPath() });
      if (destroyed) return;
      if (!startedInSettings && currentNotice !== syncing) return;
      const outcome = await loadNotes();
      if (destroyed) return;
      if (outcome === "failed") {
        settingsSettled = true;
        return;
      }
      if (outcome !== "applied") return;
      if (!startedInSettings && currentNotice !== syncing) return;
      const changed =
        syncRes.added_notes + syncRes.updated_notes + syncRes.removed_notes;
      const summary =
        changed > 0
          ? `Index synced (${syncRes.added_notes} added, ${syncRes.updated_notes} updated, ${syncRes.removed_notes} removed).`
          : "Vault index is up to date.";
      if (activeView === "settings") {
        settingsPanel?.setMessage(summary, "success");
        settingsSettled = true;
      } else {
        showTransientNotice(summary, "info", 2200);
      }
    } catch (err) {
      if (destroyed) return;
      const msg = formatIpcError(err);
      if (activeView === "settings") {
        settingsPanel?.setMessage(msg, "error");
        settingsSettled = true;
      } else if (currentNotice === syncing) {
        setNotice({ text: msg, tone: "error" });
      }
    } finally {
      if (startedInSettings) {
        if (!settingsSettled && activeView === "settings") {
          settingsPanel?.setMessage(null);
        }
      } else if (currentNotice === syncing) {
        setNotice(null);
      }
      refreshInFlight = false;
      onBusyChange?.(false);
    }
  };

  const applyWebSearchState = (
    rawSources?: readonly WebSearchSource[],
    rawSelectedId?: string,
  ): void => {
    const normalized = normalizeWebSearchState(rawSources, rawSelectedId);
    webSearchSources = normalized.sources;
    webSearchSelectedId = normalized.selectedId;
    syncWebSearchControl();
  };

  const selectWebSearchSource = (sourceId: string): void => {
    webSearchSelectedId = sourceId;
    syncWebSearchControl();
    void ipc
      .selectWebSearch(sourceId)
      .then((nextState) => {
        if (destroyed) return;
        applyWebSearchState(
          nextState.web_search_sources,
          nextState.web_search_selected_id,
        );
      })
      .catch((err: unknown) => {
        if (!destroyed && activeView === "switcher") {
          showTransientNotice(formatIpcError(err), "error");
        }
      });
  };

  const triggerWebSearch = async (sourceId: string): Promise<void> => {
    if (destroyed || actionInFlight) return;
    const query = (searchPanel?.getQuery() ?? savedQuery).trim();
    if (!query) {
      focusSwitcherInput();
      showTransientNotice("Enter a search term first.", "info", 1800);
      return;
    }
    try {
      await ipc.openWebSearch({ sourceId, query });
    } catch (err) {
      if (!destroyed) {
        setNotice({ text: formatIpcError(err), tone: "error" });
      }
    }
  };

  const manageVaults = (): void => {
    focusSwitcherInput();
    // The next focus may follow newly registered vaults.
    lastDiscoveryAt = -Infinity;
    void ipc.openVaultManager().catch((err: unknown) => {
      if (!destroyed) setNotice({ text: formatIpcError(err), tone: "error" });
    });
  };

  const showOpenError = (err: unknown): void => {
    const { code, message } = extractIpcError(err);
    setNotice({
      text: message,
      tone: "error",
      ...(code === "obsidian_vault_not_registered"
        ? { kind: "draft", actionLabel: "Manage vaults", onAction: manageVaults }
        : {}),
    });
  };

  const openNoteItem = async (item: Pick<SearchPanelItem, "id" | "label">): Promise<void> => {
    if (destroyed || actionInFlight) return;
    setActionInFlight(true);
    setNotice({ text: `Opening ${item.label}…`, tone: "info" });
    try {
      const res = await ipc.openNote({ vaultPath: displayedVaultPath(), target: item.id });
      if (destroyed) return;
      if (!res.ok) {
        setNotice({ text: res.message, tone: "error" });
        return;
      }
      clearSwitcherQuery();
      setNotice(null);
      await ipc.hideWindow().catch(() => {});
    } catch (err) {
      if (destroyed) return;
      showOpenError(err);
    } finally {
      setActionInFlight(false);
    }
  };

  const changeNote = async (
    { note, vault }: { note: SwitcherNoteItem; vault: VaultSummary },
    change: NoteChange,
  ): Promise<void> => {
    if (destroyed || actionInFlight || vault.vault_root !== displayedVaultPath()) return;
    setActionInFlight(true);
    try {
      const result = await ipc.changeNote({
        vaultPath: vault.vault_root, target: note.id, expectedHash: note.file_blake3,
        change, allowPublicWrite: vault.visibility === "public",
      });
      if (destroyed) return;
      const status = await loadNotes(result.written_index_pending);
      if (status === "applied") {
        const verb = change.kind === "rename" ? "Renamed to" : "Moved to";
        showTransientNotice(verb + " " + result.rel_path);
      }
    } catch (err) {
      if (!destroyed) setNotice({ text: formatIpcError(err), tone: "error" });
    } finally {
      setActionInFlight(false);
    }
  };

  const createNote = async (
    titleOrPath: string,
    confirmedVault?: string,
  ): Promise<void> => {
    const title = titleOrPath.trim();
    if (!title || destroyed || actionInFlight) return;
    const target = folderPicker.target(title);
    setActionInFlight(true);
    const revision = draftRevision;
    setNotice({ text: `Creating ${target}…`, tone: "info", kind: "draft" });
    try {
      const created = await ipc.createNote({
        vaultPath: confirmedVault ?? displayedVaultPath(),
        titleOrPath: target,
        metadata: noteFields.read(),
        allowPublicWrite: confirmedVault !== undefined,
      });
      if (destroyed) return;
      void loadNotes(false);
      if (revision !== draftRevision) return;
      setVaultSummary(created.vault);
      clearSwitcherQuery();
      setNotice(null);
      await ipc.hideWindow().catch(() => {});
    } catch (err) {
      if (destroyed || revision !== draftRevision) return;
      const payload = extractIpcError(err);
      if (payload.code === "public_vault_write_refused" && !confirmedVault) {
        confirmPublicWrite(
          `creating '${target}'`,
          "Create anyway",
          (vaultRoot) => void createNote(target, vaultRoot),
        );
        return;
      }
      setNotice({ text: payload.message, tone: "error" });
    } finally {
      setActionInFlight(false);
    }
  };

  const quickCaptureText = async (
    rawText: string,
    confirmedVault?: string,
  ): Promise<void> => {
    const trimmed = rawText.trim();
    if (!trimmed || destroyed || actionInFlight) return;
    setActionInFlight(true);
    const revision = draftRevision;
    clearNoticeTimer();
    try {
      const res = await ipc.appendCapture({
        vaultPath: confirmedVault ?? displayedVaultPath(),
        text: trimmed,
        allowPublicWrite: confirmedVault !== undefined,
      });
      if (destroyed) return;
      if (!items.some((entry) => entry.id === res.target_rel_path)) {
        void loadNotes(false);
      }
      if (revision !== draftRevision) return;
      setVaultSummary(res.vault);
      clearSwitcherQuery();
      showTransientNotice(`Captured to ${res.target_rel_path}`, "info", 2200);
      // Removing the focused confirmation button returns focus to the body.
      if (confirmedVault && doc.activeElement === doc.body) {
        focusSwitcherInput();
      }
    } catch (err) {
      if (destroyed || revision !== draftRevision) return;
      const payload = extractIpcError(err);
      if (payload.code === "public_vault_write_refused" && !confirmedVault) {
        confirmPublicWrite(
          "capturing",
          "Capture anyway",
          (vaultRoot) => void quickCaptureText(trimmed, vaultRoot),
        );
        return;
      }
      setNotice({ text: payload.message, tone: "error" });
    } finally {
      setActionInFlight(false);
    }
  };

  const folderPicker = createFolderPicker(
    doc,
    (path) => ipc.listNoteFolders(path),
    invalidateDraftActions,
    focusSwitcherInput,
  );
  const noteFields = createNoteFields(doc, invalidateDraftActions, (event) => {
    const enter = event.key === "Enter" && !event.ctrlKey && !event.metaKey &&
      !event.altKey && !event.shiftKey;
    if (enter || matchesShortcutEvent(shortcuts.create_note, event, platform)) {
      event.preventDefault();
      const title = searchPanel?.getQuery().trim();
      if (title) void createNote(title);
      else focusSwitcherInput();
    }
  });

  const unmountViews = (): void => {
    noteActions?.destroy();
    noteActions = null;
    preview?.destroy();
    preview = null;
    folderPicker.close();
    noteFields.close();
    draftRevision++;
    clearNoticeTimer();
    currentNotice = null;
    vaultPicker = null;
    webSearchControl = null;
    if (searchPanel) {
      savedQuery = searchPanel.getQuery();
      searchPanel.destroy();
      searchPanel = null;
    }
    if (settingsPanel) {
      settingsPanel.destroy();
      settingsPanel = null;
    }
  };

  const hideSwitcher = (): void => {
    invalidateDraftActions();
    focusSwitcherInput();
    void ipc.hideWindow().catch((err: unknown) => {
      if (!destroyed && activeView === "switcher") {
        showTransientNotice(formatIpcError(err), "error");
      }
    });
  };

  const renderSwitcherView = (selectQuery = false): void => {
    if (destroyed) return;
    unmountViews();
    activeView = "switcher";
    searchPanel = mountSearchPanel({
      container: root,
      items,
      initialQuery: savedQuery,
      allowCreate: true,
      enableShiftEnterCreate: false,
      clearButtonDismisses: false,
      slots: {
        beforeInput(host) {
          const vaultHost = doc.createElement("div");
          host.append(vaultHost, folderPicker.host);
          vaultPicker = mountVaultPicker(
            vaultHost,
            (path) => void switchVault(path),
            manageVaults,
          );
          vaultPicker.select.disabled = actionInFlight;
          folderPicker.update(vaultSummary, actionInFlight);
          updatePicker();
        },
        afterInput(host) {
          webSearchControl = mountWebSearchControl(host, {
            onSelectSource: selectWebSearchSource,
            onQuery(sourceId) {
              void triggerWebSearch(sourceId);
            },
          });
          webSearchControl.update(
            webSearchSources,
            webSearchSelectedId,
            savedQuery.trim().length > 0,
            actionInFlight,
          );
        },
        belowHeader(host) {
          host.append(noteFields.row);
        },
        footerLeading(host) {
          const settingsBtn = doc.createElement("button");
          settingsBtn.type = "button";
          settingsBtn.className = "cnx-footer-settings-btn";
          settingsBtn.dataset["cnxOpenSettings"] = "true";
          settingsBtn.setAttribute("data-tauri-drag-region", "false");
          settingsBtn.setAttribute("aria-label", "Open settings");
          settingsBtn.title = "Open settings";
          settingsBtn.append(createIcon({ doc, name: "sliders", size: 13 }));
          settingsBtn.addEventListener("click", () => {
            renderSettingsView();
          });
          host.append(settingsBtn);
        },
      },
      headerActions: [
        {
          id: "hide",
          label: "Hide CogNexus Float",
          icon: "close",
          onClick: hideSwitcher,
        },
      ],
      shortcuts: buildFooterHints(shortcuts, platform),
      labels: {
        inputLabel: "Find or create a note",
        placeholder: "Find or create a note…",
        clearLabel: "Clear search",
        dismissLabel: "Hide CogNexus Float",
        listLabel: "Matching notes",
        createHint: "Press Enter to create",
        emptyText: "No notes in active vault yet. Type a name to create one.",
      },
      onQueryChange(nextQuery) {
        preview?.close();
        if (nextQuery !== savedQuery) invalidateDraftActions();
        if (!nextQuery) noteFields.clear();
        savedQuery = nextQuery;
        syncWebSearchControl();
        // A new query selects the first match, while a vault refresh keeps the selection.
        const results = root.querySelector<HTMLElement>("[data-search-panel-results]");
        if (results) results.scrollTop = 0;
      },
      onKeyDown(ev, ctx) {
        if (matchesShortcutEvent(shortcuts.open_settings, ev, platform)) {
          ev.preventDefault();
          renderSettingsView();
          return true;
        }
        if (matchesShortcutEvent(shortcuts.quick_capture, ev, platform)) {
          ev.preventDefault();
          if (ctx.query.trim().length > 0) {
            void quickCaptureText(ctx.query);
          }
          return true;
        }
        if (matchesShortcutEvent(shortcuts.create_note, ev, platform)) {
          ev.preventDefault();
          if (ctx.query.trim().length > 0) {
            void createNote(ctx.query);
          }
          return true;
        }
        return false;
      },
      onSelect(item) {
        void openNoteItem(item);
      },
      onCreate(query) {
        void createNote(query);
      },
      onDismiss: hideSwitcher,
      onHeightChange: reportWindowHeight,
      onDragStart() {
        void ipc.startDragging().catch(() => {});
      },
    });
    preview = mountNotePreview(searchPanel.element, async (id) => {
      const path = displayedVaultPath();
      return path ? ipc.previewNote(path, id) : { frontmatter: null, properties: [], excerpt: "" };
    }, (target) => void openNoteItem({ id: target, label: target }));
    noteActions = mountNoteActions(searchPanel.element, (id) => {
      preview?.close();
      const note = items.find((item) => item.id === id)?.meta as SwitcherNoteItem | undefined;
      if (!note || !vaultSummary || actionInFlight || !/\.md$/i.test(id)) return null;
      if (!vaultSummary.can_write_directly) {
        showTransientNotice("This vault is read-only on this device.", "error");
        return null;
      }
      return { note, vault: vaultSummary };
    }, (path) => ipc.listNoteFolders(path), changeNote, focusSwitcherInput);
    focusSwitcherInput(selectQuery);
  };

  const handleShortcutChange = async (
    change: ShortcutSettingsChange,
  ): Promise<ShortcutSettingsSaveResult> => {
    try {
      let nextState;
      if (change.type === "reset-all") {
        nextState = await ipc.resetShortcuts();
      } else {
        const nextMap: FloatShortcutBindings = { ...shortcuts };
        if (change.type === "reset") {
          const id = change.id as FloatShortcutId;
          nextMap[id] = DEFAULT_FLOAT_SHORTCUTS[id];
        } else {
          nextMap[change.id] = change.binding;
        }
        nextState = await ipc.updateShortcuts(nextMap);
      }
      shortcuts = mergeShortcuts(nextState.shortcuts);
      return {
        ok: true,
        commands: buildShortcutCommands(shortcuts),
      };
    } catch (err) {
      return {
        ok: false,
        message: formatIpcError(err),
      };
    }
  };

  const mountGeneralSettingsRows = (slotHost: HTMLElement): void => {
    const pinBtn = doc.createElement("button");
    pinBtn.type = "button";
    pinBtn.className = "cnx-settings-toggle";
    pinBtn.dataset["cnxPinToggle"] = "true";
    pinBtn.setAttribute("aria-label", "Always on top");
    const syncPinBtn = (): void => {
      pinBtn.setAttribute("aria-pressed", pinned ? "true" : "false");
      pinBtn.textContent = pinned ? "On" : "Off";
    };
    syncPinBtn();
    pinBtn.addEventListener("click", () => {
      const next = !pinned;
      void ipc
        .setAlwaysOnTop(next)
        .then((applied) => {
          if (destroyed) return;
          pinned = applied;
          syncPinBtn();
          settingsPanel?.setMessage(
            applied ? "Window pinned on top." : "Window unpinned.",
            "success",
          );
        })
        .catch((err) => {
          if (destroyed) return;
          settingsPanel?.setMessage(formatIpcError(err), "error");
        });
    });

    const pinRow = createShortcutSettingRow({
      doc,
      title: "Always on top",
      description: "Keep the floating switcher above other windows",
      control: pinBtn,
    });

    const refreshBtn = doc.createElement("button");
    refreshBtn.type = "button";
    refreshBtn.className = "cnx-settings-btn";
    refreshBtn.dataset["cnxRefreshIndex"] = "true";
    refreshBtn.disabled = refreshInFlight;
    const refreshLabel = doc.createElement("span");
    refreshLabel.textContent = refreshInFlight ? "Syncing…" : "Refresh";
    refreshBtn.append(
      createIcon({ doc, name: "retry", size: 12 }),
      refreshLabel,
    );
    refreshBtn.addEventListener("click", () => {
      void refreshVaultIndex((busy) => {
        if (!refreshBtn.isConnected) return;
        refreshBtn.disabled = busy;
        refreshLabel.textContent = busy ? "Syncing…" : "Refresh";
      });
    });

    const refreshRow = createShortcutSettingRow({
      doc,
      title: "Vault index",
      description: "Rescan Markdown files in the active vault",
      control: refreshBtn,
    });

    slotHost.append(pinRow, refreshRow);

    mountWebSearchSettings(slotHost, {
      getSources: () => webSearchSources,
      getSelectedId: () => webSearchSelectedId,
      async onSave(nextSources, nextSelectedId) {
        try {
          const nextState = await ipc.updateWebSearchSources({
            sources: nextSources,
            selectedId: nextSelectedId,
          });
          if (destroyed) return;
          applyWebSearchState(
            nextState.web_search_sources,
            nextState.web_search_selected_id,
          );
          settingsPanel?.setMessage("Web search sources updated.", "success");
        } catch (err) {
          if (!destroyed) {
            settingsPanel?.setMessage(formatIpcError(err), "error");
          }
          throw err;
        }
      },
      onLayoutChange() {
        settingsPanel?.measureHeight();
      },
    });
  };

  const renderSettingsView = (): void => {
    if (destroyed) return;
    unmountViews();
    activeView = "settings";
    settingsPanel = mountShortcutSettings({
      container: root,
      commands: buildShortcutCommands(shortcuts),
      platform,
      hostEnvironment: "desktop",
      showSearch: false,
      groupLabels: {
        global: "Global",
        switcher: "Quick switcher",
      },
      labels: {
        title: "Settings",
        closeLabel: "Back to quick switcher",
        resetAll: "Reset all",
      },
      slots: {
        beforeShortcuts: mountGeneralSettingsRows,
      },
      onChange: handleShortcutChange,
      onClose() {
        renderSwitcherView(false);
      },
      onHeightChange: reportWindowHeight,
      onDragStart() {
        void ipc.startDragging().catch(() => {});
      },
    });
    settingsPanel.focusSearch();
  };

  const handleWindowShown = (): void => {
    if (destroyed) return;
    lastReportedHeight = -1;
    discoverVaults();
    if (activeView !== "switcher") {
      renderSwitcherView(true);
    } else {
      invalidateDraftActions();
      focusSwitcherInput(true);
    }
    if (Date.now() - lastRefreshAt >= refreshCooldownMs) {
      void loadNotes(false);
    }
  };

  const onWindowFocus = (): void => {
    if (destroyed) return;
    discoverVaults();
    // Do not call focusInput(true) / select() on generic Alt-Tab window focus so we never
    // clobber the user's active caret or text selection; only refresh stale notes quietly.
    if (
      activeView === "switcher" &&
      Date.now() - lastRefreshAt >= refreshCooldownMs
    ) {
      void loadNotes(false);
    }
  };

  win.addEventListener("focus", onWindowFocus);

  const ready = (async () => {
    try {
      const appState = await ipc.getAppState();
      if (destroyed) return;
      pinned = appState.pinned;
      shortcuts = mergeShortcuts(appState.shortcuts);
      applyWebSearchState(
        appState.web_search_sources,
        appState.web_search_selected_id,
      );
    } catch {
      // Proceed with defaults if persisted state cannot be read.
    }
    if (destroyed) return;

    renderSwitcherView(false);

    if (ipc.onWindowShown) {
      const unlisten = await ipc.onWindowShown(handleWindowShown).catch(() => null);
      if (unlisten) {
        if (destroyed) unlisten();
        else unlisteners.push(unlisten);
      }
    }
    if (ipc.onOpenSettings) {
      const unlisten = await ipc
        .onOpenSettings(() => renderSettingsView())
        .catch(() => null);
      if (unlisten) {
        if (destroyed) unlisten();
        else unlisteners.push(unlisten);
      }
    }

    discoverVaults();
    await loadNotes(false);
    focusSwitcherInput(false);
  })();

  return {
    ready,
    async refreshNotes(forceSync) {
      await loadNotes(forceSync);
    },
    openSettings: renderSettingsView,
    openSwitcher: renderSwitcherView,
    destroy() {
      if (destroyed) return;
      destroyed = true;
      win.removeEventListener("focus", onWindowFocus);
      for (const unlisten of unlisteners.splice(0)) {
        unlisten();
      }
      unmountViews();
      root.replaceChildren();
    },
  };
}
