import type {
  AppendCaptureResponse,
  CreateNoteResponse,
  FloatAppState,
  FloatShortcutBindings,
  ListNotesResponse,
  NewNoteMetadata,
  NoteChange,
  OpenNoteResponse,
  SnapshotMeta,
  SwitcherNotePreview,
  SyncVaultResponse,
  VaultListItem,
  VaultSummary,
  WebSearchSource,
} from "./types.js";

export type UnlistenFn = () => void;

/**
 * Restricted domain IPC interface for `cnx-float`.
 * Exposes zero arbitrary filesystem, shell, or external URL launch commands to the WebView.
 */
export interface CnxFloatIpc {
  getAppState(): Promise<FloatAppState>;

  listVaults(): Promise<readonly VaultListItem[]>;

  setActiveVault(vaultPath: string): Promise<VaultSummary>;

  openVaultManager(): Promise<void>;

  listNotes(params?: { sync?: boolean; known?: SnapshotMeta }): Promise<ListNotesResponse>;

  listNoteFolders(vaultPath: string): Promise<readonly string[]>;

  previewNote(vaultPath: string, target: string): Promise<SwitcherNotePreview>;

  changeNote(params: {
    vaultPath: string;
    target: string;
    expectedHash: string;
    change: NoteChange;
    allowPublicWrite: boolean;
  }): Promise<{ rel_path: string; written_index_pending: boolean }>;

  openNote(params: {
    vaultPath?: string | null;
    target: string;
  }): Promise<OpenNoteResponse>;

  createNote(params: {
    vaultPath?: string | null;
    titleOrPath: string;
    metadata: NewNoteMetadata;
    allowPublicWrite?: boolean;
  }): Promise<CreateNoteResponse>;

  appendCapture(params: {
    vaultPath?: string | null;
    text: string;
    targetRelPath?: string | null;
    allowPublicWrite: boolean;
    allowForeignFsWrite?: boolean;
  }): Promise<AppendCaptureResponse>;

  syncVault(params?: {
    vaultPath?: string | null;
  }): Promise<SyncVaultResponse>;

  updateShortcuts(
    shortcuts: FloatShortcutBindings,
  ): Promise<FloatAppState>;

  resetShortcuts(): Promise<FloatAppState>;

  setAlwaysOnTop(pinned: boolean): Promise<boolean>;

  selectWebSearch(sourceId: string): Promise<FloatAppState>;

  updateWebSearchSources(params: {
    sources: readonly WebSearchSource[];
    selectedId?: string | null;
  }): Promise<FloatAppState>;

  openWebSearch(params: {
    sourceId: string;
    query: string;
  }): Promise<string>;

  setWindowHeight(height: number): Promise<void>;

  hideWindow(): Promise<void>;

  startDragging(): Promise<void>;

  onWindowShown?(handler: () => void): Promise<UnlistenFn>;

  onOpenSettings?(handler: () => void): Promise<UnlistenFn>;
}

interface TauriGlobalWindow extends Window {
  __TAURI__?: {
    core?: {
      invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T>;
    };
    event?: {
      listen<T = unknown>(
        event: string,
        handler: (payload: { payload: T }) => void,
      ): Promise<UnlistenFn>;
    };
  };
}

export function createTauriFloatIpc(win: Window = window): CnxFloatIpc {
  const invoke = <T>(
    cmd: string,
    args: Record<string, unknown> = {},
  ): Promise<T> => {
    const tauriWin = win as TauriGlobalWindow;
    const core = tauriWin.__TAURI__?.core;
    if (!core?.invoke) {
      return Promise.reject(
        new Error("Tauri IPC runtime is not available in this context."),
      );
    }
    return core.invoke<T>(cmd, args);
  };

  const listen = (eventName: string, handler: () => void): Promise<UnlistenFn> => {
    const tauriWin = win as TauriGlobalWindow;
    const eventApi = tauriWin.__TAURI__?.event;
    if (!eventApi?.listen) {
      return Promise.resolve(() => {});
    }
    return eventApi.listen(eventName, () => handler());
  };

  return {
    getAppState: () => invoke<FloatAppState>("cnx_get_app_state"),
    listVaults: () => invoke<VaultListItem[]>("cnx_list_vaults"),
    setActiveVault: (vaultPath) =>
      invoke<VaultSummary>("cnx_set_active_vault", { vaultPath }),
    openVaultManager: () => invoke<void>("cnx_open_vault_manager"),
    listNoteFolders: (vaultPath) =>
      invoke<string[]>("cnx_list_note_folders", { vaultPath }),
    previewNote: (vaultPath, target) =>
      invoke<SwitcherNotePreview>("cnx_preview_note", { vaultPath, target }),
    changeNote: (params) => invoke("cnx_change_note", params),
    listNotes: (params = {}) =>
      invoke<ListNotesResponse>("cnx_list_notes", {
        sync: params.sync ?? false,
        known: params.known ?? null,
      }),
    openNote: (params) =>
      invoke<OpenNoteResponse>("cnx_open_note", {
        vaultPath: params.vaultPath ?? null,
        target: params.target,
      }),
    createNote: (params) =>
      invoke<CreateNoteResponse>("cnx_create_note", {
        vaultPath: params.vaultPath ?? null,
        titleOrPath: params.titleOrPath,
        metadata: params.metadata,
        allowPublicWrite: params.allowPublicWrite ?? false,
      }),
    appendCapture: (params) =>
      invoke<AppendCaptureResponse>("cnx_append_capture", {
        vaultPath: params.vaultPath ?? null,
        text: params.text,
        targetRelPath: params.targetRelPath ?? null,
        allowPublicWrite: params.allowPublicWrite,
        allowForeignFsWrite: params.allowForeignFsWrite ?? false,
      }),
    syncVault: (params = {}) =>
      invoke<SyncVaultResponse>("cnx_sync_vault", {
        vaultPath: params.vaultPath ?? null,
      }),
    updateShortcuts: (shortcuts) =>
      invoke<FloatAppState>("cnx_update_shortcuts", { shortcuts }),
    resetShortcuts: () => invoke<FloatAppState>("cnx_reset_shortcuts"),
    setAlwaysOnTop: (pinned) =>
      invoke<boolean>("cnx_set_always_on_top", { pinned }),
    selectWebSearch: (sourceId) =>
      invoke<FloatAppState>("cnx_select_web_search", { sourceId }),
    updateWebSearchSources: ({ sources, selectedId }) =>
      invoke<FloatAppState>("cnx_update_web_search_sources", {
        sources,
        selectedId: selectedId ?? null,
      }),
    openWebSearch: ({ sourceId, query }) =>
      invoke<string>("cnx_open_web_search", { sourceId, query }),
    setWindowHeight: (height) =>
      invoke<void>("cnx_set_window_height", { height }),
    hideWindow: () => invoke<void>("cnx_hide_window"),
    startDragging: () => invoke<void>("cnx_start_dragging"),
    onWindowShown: (handler) => listen("cnx://window-shown", handler),
    onOpenSettings: (handler) => listen("cnx://open-settings", handler),
  };
}
