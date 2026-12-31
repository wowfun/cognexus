import type { VaultListItem, VaultSummary } from "./types.js";
import { createIcon } from "./ui/icons.js";

export function mountVaultPicker(
  host: HTMLElement,
  onSelect: (path: string) => void,
  onManage: () => void,
) {
  const doc = host.ownerDocument;
  host.className = "cnx-vault-picker";
  // The native menu can distinguish duplicate names without widening the header.
  const label = doc.createElement("span");
  label.setAttribute("aria-hidden", "true");
  const select = doc.createElement("select");
  select.dataset["auiFocusSuppress"] = "true";
  select.setAttribute("aria-label", "Vault");
  host.append(label, createIcon({ doc, name: "chevron-down", size: 14 }), select);

  const option = (value: string, text: string): HTMLOptionElement => {
    const el = doc.createElement("option");
    el.value = value;
    el.textContent = text;
    return el;
  };
  const manage = option("manage", "Manage vaults…");
  let currentPath = "";
  select.addEventListener("change", () => {
    if (select.selectedOptions[0] === manage) {
      select.value = currentPath;
      onManage();
    } else if (select.value) {
      onSelect(select.value);
    }
  });

  return {
    select,
    update(choices: readonly VaultListItem[], vault: VaultSummary | null) {
      const active = choices.find((entry) => entry.active);
      currentPath = vault?.vault_root ?? active?.path ?? "";
      const names = new Map(choices.map((entry) => [entry.path, entry.name]));
      if (vault) names.set(vault.vault_root, vault.vault_name);
      const counts = new Map<string, number>();
      for (const name of names.values()) {
        counts.set(name, (counts.get(name) ?? 0) + 1);
      }
      const display = (path: string, name: string): string =>
        counts.get(name) === 1 ? name : `${name} — ${path}`;
      const options: HTMLOptionElement[] = [];
      if (!currentPath) {
        const placeholder = option("", "Choose vault");
        placeholder.disabled = true;
        options.push(placeholder);
      }
      for (const [path, name] of names) {
        options.push(option(path, display(path, name)));
      }
      select.replaceChildren(...options, manage);
      select.value = currentPath;
      select.title = currentPath || "Choose vault";
      label.textContent = names.get(currentPath) ?? "Vault";
    },
  };
}
