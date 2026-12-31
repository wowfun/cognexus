export type ShortcutModifier = "ctrl" | "alt" | "shift" | "meta";
export type ShortcutPlatform = "macos" | "windows" | "linux";
export interface ParsedShortcutBinding {
    readonly modifiers: readonly ShortcutModifier[];
    readonly key: string;
    readonly canonical: string;
}
export interface ShortcutCommandSpec {
    readonly id: string;
    readonly label: string;
    readonly group?: string;
    readonly description?: string;
    readonly aliases?: readonly string[];
    readonly binding: string | null;
    readonly defaultBinding: string | null;
    readonly editable?: boolean;
    readonly allowClear?: boolean;
    readonly requireModifier?: boolean;
}
export interface ShortcutCaptureOptions {
    readonly requireModifier?: boolean;
    readonly allowBareFunctionKeys?: boolean;
    /**
     * Controls browser-reserved shortcut blocking (`"web"` blocks tab/window/reload/devtools keys
     * like `Ctrl+W`, `Ctrl+T`, `Ctrl+N`, `Ctrl+R`, `F5`, `F11`, `F12`; `"desktop"` allows host
     * desktop shells to reclaim them). Defaults to `"web"`.
     */
    readonly hostEnvironment?: "web" | "desktop";
    /** Additional canonical or raw bindings to reject as `"reserved-key"`. */
    readonly reservedBindings?: readonly string[];
    /** Target platform used when resolving `Mod`/`CmdOrCtrl` in `reservedBindings`. */
    readonly platform?: ShortcutPlatform;
}
export type ShortcutCaptureResult = {
    readonly status: "captured";
    readonly binding: string;
    readonly parsed: ParsedShortcutBinding;
} | {
    readonly status: "ignore";
    readonly reason: "composing" | "modifier-only" | "alt-graph" | "dead-key" | "repeat";
} | {
    readonly status: "invalid";
    readonly reason: "unsupported-key" | "modifier-required" | "reserved-key";
};
/**
 * Detects the active desktop platform for shortcut keycap display without touching globals at import time.
 */
export declare function detectShortcutPlatform(nav?: {
    readonly platform?: string;
    readonly userAgent?: string;
} | null): ShortcutPlatform;
/**
 * Normalizes a DOM KeyboardEvent key/code pair or stored key token into a canonical key name.
 * Prefers `rawKey` for unambiguous ASCII letters, digits, punctuation, and named keys so non-US
 * Latin layouts (AZERTY/QWERTZ/Dvorak/Colemak) preserve their logical keys, falling back to
 * physical `code` for shifted symbols, macOS Option-composed glyphs, or non-Latin keyboard layouts.
 */
export declare function normalizeShortcutKey(rawKey: string, code?: string): string | null;
/**
 * Parses an accelerator string (for example `"Alt+Space"`, `"Ctrl+Shift+K"`, `"Ctrl+,"`,
 * `"Ctrl++"`) into canonical ordered modifiers and key name.
 */
export declare function parseShortcutBinding(binding: string | null | undefined, platform?: ShortcutPlatform): ParsedShortcutBinding | null;
/**
 * Normalizes a shortcut binding string to canonical form, or returns `null` if invalid/empty.
 */
export declare function normalizeShortcutBinding(binding: string | null | undefined, platform?: ShortcutPlatform): string | null;
/**
 * Formats a shortcut binding into display keycap tokens for the target platform.
 */
export declare function formatShortcutTokens(binding: string | null | undefined, platform?: ShortcutPlatform): string[];
/**
 * Formats a shortcut binding as a compact hint string (for example `"Shift ↵"` or `"Ctrl ,"`).
 */
export declare function formatShortcutHint(binding: string | null | undefined, platform?: ShortcutPlatform): string;
/**
 * Formats a shortcut binding for the HTML `aria-keyshortcuts` attribute.
 */
export declare function formatAriaKeyShortcuts(binding: string | null | undefined, platform?: ShortcutPlatform): string | undefined;
/**
 * Captures and validates a shortcut binding from a DOM `KeyboardEvent`.
 */
export declare function captureShortcutFromKeyboardEvent(event: KeyboardEvent, options?: ShortcutCaptureOptions): ShortcutCaptureResult;
/**
 * Returns `true` when a DOM `KeyboardEvent` matches a stored or pre-parsed shortcut binding.
 */
export declare function matchesShortcutEvent(binding: string | ParsedShortcutBinding | null | undefined, event: KeyboardEvent, platform?: ShortcutPlatform): boolean;
/**
 * Finds other shortcut commands that already claim `candidateBinding`.
 */
export declare function findShortcutConflicts(commands: readonly ShortcutCommandSpec[], targetId: string, candidateBinding: string | null, platform?: ShortcutPlatform): ShortcutCommandSpec[];
/**
 * Counts editable shortcut commands whose effective binding differs from their default binding.
 */
export declare function countModifiedShortcuts(commands: readonly ShortcutCommandSpec[], platform?: ShortcutPlatform): number;
/**
 * Filters shortcut commands against a free-text query matching command labels, descriptions,
 * groups, aliases, raw bindings, and formatted platform keycaps.
 */
export declare function filterShortcutCommands(commands: readonly ShortcutCommandSpec[], query: string, platform?: ShortcutPlatform): ShortcutCommandSpec[];
