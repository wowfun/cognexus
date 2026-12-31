export interface IpcErrorPayload {
  readonly code: string;
  readonly message: string;
}

export type FloatShortcutId =
  | "toggle_window"
  | "create_note"
  | "quick_capture"
  | "open_settings";

export type FloatShortcutBindings = Record<string, string | null>;

export const DEFAULT_FLOAT_SHORTCUTS: Readonly<
  Record<FloatShortcutId, string>
> = {
  toggle_window: "Alt+Space",
  create_note: "Shift+Enter",
  quick_capture: "Ctrl+Enter",
  open_settings: "Ctrl+,",
};

export interface WebSearchSource {
  readonly id: string;
  readonly name: string;
  readonly url_template: string;
  readonly builtin?: boolean;
}

export const DEFAULT_WEB_SEARCH_SOURCES: readonly WebSearchSource[] = [
  {
    id: "google",
    name: "Google",
    url_template: "https://www.google.com/search?q=%s",
    builtin: true,
  },
  {
    id: "wikipedia",
    name: "Wikipedia",
    url_template: "https://en.wikipedia.org/wiki/Special:Search?search=%s",
    builtin: true,
  },
];

export const DEFAULT_WEB_SEARCH_SELECTED_ID = "google";

export interface FloatAppState {
  readonly pinned: boolean;
  readonly shortcuts?: FloatShortcutBindings;
  readonly web_search_sources?: readonly WebSearchSource[];
  readonly web_search_selected_id?: string;
}

export interface SnapshotMeta {
  readonly host_os: string;
  readonly vault_id: string;
  readonly index_generation: number;
  readonly committed_at_ms: number;
}

export interface VaultListItem {
  readonly name: string;
  readonly path: string;
  readonly active: boolean;
  readonly obsidian_id?: string;
  readonly open?: boolean;
  readonly source?: "obsidian" | "configured" | "active";
}

export interface VaultSummary {
  readonly vault_root: string;
  readonly default_note_folder: string;
  readonly vault_name: string;
  readonly vault_id: string;
  readonly visibility: "private" | "public";
  readonly host_os: string;
  readonly write_owner: string | null;
  readonly can_write_directly: boolean;
}

export interface SwitcherNoteItem {
  readonly id: string;
  readonly file_blake3: string;
  readonly display_path: string;
  readonly title: string;
  readonly aliases: readonly string[];
  readonly inbound_degree: number;
  readonly mtime_ns: number;
}

export type NoteChange =
  | { kind: "rename"; name: string }
  | { kind: "move"; folder: string }
  | { kind: "delete" };

export interface PreviewProperty {
  readonly name: string;
  readonly list: boolean;
  readonly values: readonly { readonly text: string; readonly target: string | null }[];
}

export interface SwitcherNotePreview {
  readonly properties: readonly PreviewProperty[];
  readonly frontmatter: string | null;
  readonly excerpt: string;
}

export interface ListNotesResponse {
  readonly unchanged: boolean;
  readonly meta: SnapshotMeta;
  readonly vault: VaultSummary;
  readonly notes: readonly SwitcherNoteItem[];
  readonly categories: readonly string[];
}

export interface NewNoteMetadata {
  readonly aliases: readonly string[];
  readonly description: string | null;
  readonly categories: readonly string[];
}

export interface OpenNoteResponse {
  readonly target_rel_path: string | null;
  readonly state: string;
  readonly used_uri_fallback: boolean;
  readonly ok: boolean;
  readonly message: string;
}

export interface CreateNoteResponse {
  readonly rel_path: string;
  readonly vault: VaultSummary;
  readonly written_index_pending: boolean;
}

export interface AppendCaptureResponse {
  readonly vault: VaultSummary;
  readonly target_rel_path: string;
  readonly bytes_appended: number;
}

export interface SyncVaultResponse {
  readonly meta: SnapshotMeta;
  readonly vault: VaultSummary;
  readonly added_notes: number;
  readonly updated_notes: number;
  readonly removed_notes: number;
}
